//! One commit from several file changes (E07.8): create, update, delete and move files on an existing
//! branch or a new one, checked against concurrent changes.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::code::{Located, locate, rev, split_path};
use crate::executor::Deadline;
use crate::write::WriteError;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// How often a commit without an expected tip starts again when the branch moves under it.
const ATTEMPTS: usize = 4;

/// Who wrote or committed, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The name.
    pub name: String,
    /// The e-mail address.
    pub email: String,
    /// The time, in seconds since the Unix epoch.
    pub seconds: i64,
    /// The offset from UTC in minutes.
    pub offset_minutes: i32,
}

impl Identity {
    pub(super) fn to_ferabido(&self) -> ferabido::Signature {
        ferabido::Signature::new(&self.name, &self.email).with_time(ferabido::Time {
            seconds: self.seconds,
            offset_minutes: self.offset_minutes,
        })
    }
}

/// The kind of a file entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileMode {
    /// A regular file (`100644`).
    Regular,
    /// An executable file (`100755`).
    Executable,
    /// A symbolic link (`120000`); the content is the target.
    Symlink,
}

impl FileMode {
    fn to_ferabido(self) -> ferabido::EntryMode {
        match self {
            FileMode::Regular => ferabido::EntryMode::BLOB,
            FileMode::Executable => ferabido::EntryMode::BLOB_EXECUTABLE,
            FileMode::Symlink => ferabido::EntryMode::LINK,
        }
    }
}

/// What a file must be for a change to go ahead (the check against concurrent changes).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Expect {
    /// Anything: no check.
    #[default]
    Any,
    /// The path must not exist yet (a create).
    Absent,
    /// The file must hold this blob (hexadecimal object id; an update, delete or move).
    Blob(String),
}

/// The content of a file, as bytes.
pub type Content = Vec<u8>;

/// One change of a commit. Every path must be named once in a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// Create or replace a file. Without `mode` an existing file keeps its mode, a new one is regular.
    Write {
        /// The path.
        path: String,
        /// The new content.
        content: Content,
        /// The kind of entry.
        mode: Option<FileMode>,
        /// What the path must be now.
        expect: Expect,
    },
    /// Delete a file.
    Delete {
        /// The path.
        path: String,
        /// What the file must be now ([`Expect::Absent`] is a conflict).
        expect: Expect,
    },
    /// Move a file, optionally with new content; `to` must not exist.
    Move {
        /// The old path.
        from: String,
        /// The new path.
        to: String,
        /// New content for the moved file (`None`: unchanged).
        content: Option<Content>,
        /// The kind of entry at the new place (`None`: unchanged).
        mode: Option<FileMode>,
        /// What the file at `from` must be now.
        expect: Expect,
    },
}

/// A new branch: where it starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewBranch {
    /// A revision (branch, tag, commit id) the branch starts from; `None` starts a branch without
    /// history (a root commit), which is what a repository's first commit is.
    pub start: Option<String>,
}

/// A request for [`RepoStorage::commit_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFiles {
    /// The short branch name.
    pub branch: String,
    /// `Some`: the branch must not exist and is created; `None`: it must exist.
    pub new_branch: Option<NewBranch>,
    /// The tip the caller based the change on (hexadecimal commit id). A branch that is elsewhere is
    /// [`WriteError::TipChanged`]. Without it the commit goes on top of whatever the tip is when it
    /// starts (and the per-file expectations protect the content).
    pub expected_tip: Option<String>,
    /// The changes.
    pub changes: Vec<FileChange>,
    /// The commit message, as the caller wrote it; cleaned up as `git commit -m` does.
    pub message: String,
    /// The author.
    pub author: Identity,
    /// The committer.
    pub committer: Identity,
    /// Append a `Signed-off-by` line for the committer.
    pub signoff: bool,
    /// Make the commit although the tree does not change.
    pub allow_empty: bool,
}

/// Why one path of a request does not fit the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictKind {
    /// The path is not valid (empty, `.`, `..`, `.git`, NUL, too long).
    InvalidPath,
    /// The request names the path twice (or names a file and a directory inside it).
    Duplicate,
    /// A create or a move to a path that exists already.
    AlreadyExists,
    /// An update, delete or move of a path that does not exist.
    NotFound,
    /// The file is not the blob the caller expected (`actual`: what it is now, `None`: missing).
    BlobChanged {
        /// The blob now.
        actual: Option<ObjectId>,
    },
    /// The path is a directory or a submodule where a file is needed.
    NotAFile,
    /// A directory on the way to the path is a file, a link or a submodule.
    ParentNotADirectory,
}

/// A path of a request that does not fit the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathConflict {
    /// The path as given.
    pub path: String,
    /// What is wrong.
    pub kind: ConflictKind,
}

/// What happened to one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// A new file.
    Added,
    /// A file with new content or mode.
    Modified,
    /// A removed file.
    Deleted,
    /// The new path of a moved file.
    Moved,
}

/// One path a commit changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// The path (the new path of a move).
    pub path: String,
    /// What happened.
    pub kind: ChangeKind,
    /// The old path of a move.
    pub from: Option<String>,
    /// The blob now at the path (`None` for a delete).
    pub blob: Option<ObjectId>,
}

/// A made commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed {
    /// The new commit.
    pub commit: ObjectId,
    /// Its tree.
    pub tree: ObjectId,
    /// Its parent (`None` for a root commit).
    pub parent: Option<ObjectId>,
    /// The tip of the branch before (`None`: the branch was created).
    pub old_tip: Option<ObjectId>,
    /// The short branch name.
    pub branch: String,
    /// Whether the branch was created by this commit.
    pub created_branch: bool,
    /// The changed paths, in request order.
    pub files: Vec<ChangedFile>,
}

/// Cleans a commit message as `git commit -m` does (`--cleanup=whitespace`): trailing blanks of every
/// line and leading and trailing empty lines go, runs of empty lines become one, and the message ends
/// with one line feed. With `signoff` a `Signed-off-by` line of the identity is added, in the last
/// paragraph when that holds trailers already, else after an empty line; a message that ends with that line
/// is left alone. An empty result (no text) is empty.
#[must_use]
pub fn finish_message(message: &str, signoff: Option<&Identity>) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in message.lines() {
        let line = line.trim_end();
        if line.is_empty() && lines.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return String::new();
    }
    let mut text = lines.join("\n");
    if let Some(who) = signoff {
        let line = format!("Signed-off-by: {} <{}>", who.name, who.email);
        if lines.last() != Some(&line.as_str()) {
            let last_paragraph: Vec<&str> = lines
                .iter()
                .rev()
                .take_while(|l| !l.is_empty())
                .copied()
                .collect();
            let paragraphs = lines.iter().filter(|l| l.is_empty()).count() + 1;
            if paragraphs >= 2 && last_paragraph.iter().all(|l| is_trailer(l)) {
                text.push('\n');
            } else {
                text.push_str("\n\n");
            }
            text.push_str(&line);
        }
    }
    text.push('\n');
    text
}

/// `Token: value` where the token has no blank.
fn is_trailer(line: &str) -> bool {
    line.split_once(':').is_some_and(|(token, value)| {
        !token.is_empty() && !token.contains(char::is_whitespace) && value.starts_with(' ')
    })
}

impl RepoStorage {
    /// Commits `request.changes` to a branch of repository `id` in one commit and moves the branch to it
    /// with an expected old value (see [`CommitFiles`]).
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`], [`WriteError::BranchExists`], [`WriteError::StartNotFound`],
    /// [`WriteError::TipChanged`], [`WriteError::Conflicts`], [`WriteError::NothingToCommit`],
    /// [`WriteError::InvalidInput`], [`WriteError::InvalidName`] and [`WriteError::Git`].
    pub async fn commit_files(
        &self,
        id: impl Into<RepoKey>,
        request: CommitFiles,
        deadline: impl Into<Deadline>,
    ) -> Result<Committed, WriteError> {
        let key = id.into();
        let path: PathBuf = self.path(key);
        let signer = self.signer.clone();
        self.executor()
            .with_repo(key, path, "commit_files", deadline, move |repo, cancel| {
                Ok(commit(repo, cancel, &request, signer.as_ref()))
            })
            .await?
    }
}

/// A change checked against the base tree: what to do to the editor.
enum Edit {
    Set {
        path: String,
        mode: ferabido::EntryMode,
        content: Vec<u8>,
        kind: ChangeKind,
    },
    Remove {
        path: String,
    },
    Move {
        from: String,
        to: String,
        content: Option<(ferabido::EntryMode, Vec<u8>)>,
    },
}

/// Where and how a commit goes onto a branch: the part every writing operation shares.
pub(super) struct Target<'a> {
    pub branch: &'a str,
    pub new_branch: &'a Option<NewBranch>,
    pub expected_tip: Option<&'a str>,
    /// The cleaned message, with its line feed.
    pub message: &'a str,
    pub author: &'a Identity,
    pub committer: &'a Identity,
    pub allow_empty: bool,
    /// Signs the new commit (E20.6).
    pub signer: Option<&'a crate::signature::SignFn>,
}

/// The commit a [`Target`] got.
pub(super) struct Made {
    pub commit: ferabido::ObjectId,
    pub tree: ferabido::ObjectId,
    pub parent: Option<ferabido::ObjectId>,
    pub old_tip: Option<ferabido::ObjectId>,
}

/// Builds a tree on the branch's tip with `make_tree` (given the tip's tree, `None` for a branch without
/// history; it returns the new tree and whatever the operation wants to report), writes the commit and
/// moves the branch with the tip as expected old value. Without an expected tip a lost race starts again.
pub(super) fn commit_onto<T>(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    target: &Target<'_>,
    mut make_tree: impl FnMut(Option<&ferabido::ObjectId>) -> Result<(ferabido::ObjectId, T), WriteError>,
) -> Result<(Made, T), WriteError> {
    let format = repo.object_format();
    let expected_tip = target
        .expected_tip
        .map(|hex| ferabido::ObjectId::from_hex(format, hex.as_bytes()).map_err(|_| WriteError::InvalidInput))
        .transpose()?;
    let full = format!("refs/heads/{}", target.branch);
    for attempt in 0..ATTEMPTS {
        crate::code::check_cancel(cancel)?;
        let tip = match repo.find_reference(&full) {
            Ok(found) => found.and_then(|r| r.id),
            Err(ferabido::Error::InvalidRefName { .. }) => return Err(WriteError::InvalidName),
            Err(e) => return Err(e.into()),
        };
        if let Some(expected) = expected_tip
            && tip != Some(expected)
        {
            return Err(WriteError::TipChanged {
                actual: tip.map(ObjectId::from_ferabido),
            });
        }
        let base_commit = match (&tip, target.new_branch) {
            (Some(_), Some(_)) => return Err(WriteError::BranchExists),
            (Some(tip), None) => Some(*tip),
            (None, None) => return Err(WriteError::BranchNotFound),
            (None, Some(new)) => match &new.start {
                None => None,
                Some(start) => Some(
                    rev::resolve(repo, start)
                        .map_err(|e| match e {
                            GitError::RevisionNotFound | GitError::AmbiguousRevision => {
                                WriteError::StartNotFound
                            }
                            e => WriteError::Git(e),
                        })?
                        .commit
                        .0,
                ),
            },
        };
        let base_tree = match &base_commit {
            Some(c) => Some(repo.find_commit(c)?.tree),
            None => None,
        };

        let (tree, extra) = make_tree(base_tree.as_ref())?;
        if Some(tree) == base_tree && !target.allow_empty && base_commit.is_some() {
            return Err(WriteError::NothingToCommit);
        }
        let mut new = ferabido::NewCommit::new(
            tree,
            target.author.to_ferabido(),
            target.committer.to_ferabido(),
            target.message,
        );
        if let Some(parent) = base_commit {
            new = new.parent(parent);
        }
        let new = crate::signature::sign_new(new, target.signer);
        let new_id = repo.commit_tree(new).map_err(|e| match e {
            ferabido::Error::InvalidArgument { .. } => WriteError::InvalidInput,
            e => e.into(),
        })?;
        let expected = match tip {
            Some(tip) => ferabido::Expected::Value(tip),
            None => ferabido::Expected::Absent,
        };
        let moved = repo
            .transaction()
            .update(&full, new_id, expected)
            .message(format!("commit: {}", target.message.lines().next().unwrap_or("")))
            .commit();
        match moved {
            Ok(()) => {
                return Ok((
                    Made {
                        commit: new_id,
                        tree,
                        parent: base_commit,
                        old_tip: tip,
                    },
                    extra,
                ));
            }
            // The branch moved (or appeared) between reading it and updating it.
            Err(ferabido::Error::Conflict { .. } | ferabido::Error::Locked { .. }) => {
                if target.expected_tip.is_some() || attempt + 1 == ATTEMPTS {
                    let actual = repo.find_reference(&full)?.and_then(|r| r.id);
                    return Err(WriteError::TipChanged {
                        actual: actual.map(ObjectId::from_ferabido),
                    });
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(WriteError::TipChanged { actual: None })
}

fn commit(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &CommitFiles,
    signer: Option<&crate::signature::SignFn>,
) -> Result<Committed, WriteError> {
    let message = finish_message(&request.message, request.signoff.then_some(&request.committer));
    if message.is_empty() {
        return Err(WriteError::InvalidInput);
    }
    let target = Target {
        branch: &request.branch,
        new_branch: &request.new_branch,
        expected_tip: request.expected_tip.as_deref(),
        message: &message,
        author: &request.author,
        committer: &request.committer,
        allow_empty: request.allow_empty,
        signer,
    };
    let (made, files) = commit_onto(repo, cancel, &target, |base_tree| {
        let edits = plan(repo, base_tree, request, cancel)?;
        let mut editor = repo.tree_editor(base_tree)?.with_cancel(cancel.clone());
        let files = apply(repo, &mut editor, edits)?;
        Ok((editor.write()?, files))
    })?;
    Ok(Committed {
        commit: ObjectId::from_ferabido(made.commit),
        tree: ObjectId::from_ferabido(made.tree),
        parent: made.parent.map(ObjectId::from_ferabido),
        old_tip: made.old_tip.map(ObjectId::from_ferabido),
        branch: request.branch.clone(),
        created_branch: made.old_tip.is_none(),
        files,
    })
}

/// Checks every change against the base tree and collects the edits, or all conflicts.
fn plan(
    repo: &ferabido::Repository,
    base: Option<&ferabido::ObjectId>,
    request: &CommitFiles,
    cancel: &ferabido::Cancel,
) -> Result<Vec<Edit>, WriteError> {
    let format = repo.object_format();
    let mut conflicts: Vec<PathConflict> = Vec::new();
    let mut edits = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // What the base tree holds at a path.
    let lookup = |path: &str| -> Result<Option<(ferabido::EntryMode, ferabido::ObjectId)>, GitError> {
        let Some(base) = base else {
            return Ok(None);
        };
        let parts = split_path(path)?;
        match locate(repo, base, &parts) {
            Ok(Located::Entry { mode, id }) => Ok(Some((mode, id))),
            Ok(Located::Root(_)) | Err(GitError::PathNotFound) => Ok(None),
            Err(e) => Err(e),
        }
    };
    // Normalised path, registered so a path is used once.
    let mut take = |path: &str, conflicts: &mut Vec<PathConflict>| -> Option<String> {
        match split_path(path) {
            Ok(parts) if !parts.is_empty() && !parts.iter().any(|p| p.eq_ignore_ascii_case(".git")) => {
                let normal = parts.join("/");
                if !seen.insert(normal.clone()) {
                    conflicts.push(PathConflict {
                        path: path.to_owned(),
                        kind: ConflictKind::Duplicate,
                    });
                    return None;
                }
                Some(normal)
            }
            _ => {
                conflicts.push(PathConflict {
                    path: path.to_owned(),
                    kind: ConflictKind::InvalidPath,
                });
                None
            }
        }
    };
    // The expectation against what is there. `Ok(())` when it holds.
    let check = |expect: &Expect,
                 existing: &Option<(ferabido::EntryMode, ferabido::ObjectId)>|
     -> Result<(), ConflictKind> {
        match expect {
            Expect::Any => Ok(()),
            Expect::Absent => match existing {
                None => Ok(()),
                Some(_) => Err(ConflictKind::AlreadyExists),
            },
            Expect::Blob(hex) => {
                let wanted = ferabido::ObjectId::from_hex(format, hex.as_bytes())
                    .map_err(|_| ConflictKind::BlobChanged { actual: None })?;
                match existing {
                    Some((mode, id)) if !mode.is_tree() && *id == wanted => Ok(()),
                    other => Err(ConflictKind::BlobChanged {
                        actual: other.as_ref().map(|(_, id)| ObjectId::from_ferabido(*id)),
                    }),
                }
            }
        }
    };

    for change in &request.changes {
        crate::code::check_cancel(cancel)?;
        match change {
            FileChange::Write {
                path,
                content,
                mode,
                expect,
            } => {
                let Some(normal) = take(path, &mut conflicts) else {
                    continue;
                };
                let existing = lookup(&normal)?;
                if let Some((m, _)) = &existing
                    && (m.is_tree() || *m == ferabido::EntryMode::COMMIT)
                {
                    conflicts.push(PathConflict {
                        path: path.clone(),
                        kind: ConflictKind::NotAFile,
                    });
                    continue;
                }
                if let Err(kind) = check(expect, &existing) {
                    conflicts.push(PathConflict {
                        path: path.clone(),
                        kind,
                    });
                    continue;
                }
                let entry_mode = mode
                    .map(FileMode::to_ferabido)
                    .or(existing.map(|(m, _)| m))
                    .unwrap_or(ferabido::EntryMode::BLOB);
                edits.push(Edit::Set {
                    path: normal,
                    mode: entry_mode,
                    content: content.clone(),
                    kind: if existing.is_some() {
                        ChangeKind::Modified
                    } else {
                        ChangeKind::Added
                    },
                });
            }
            FileChange::Delete { path, expect } => {
                let Some(normal) = take(path, &mut conflicts) else {
                    continue;
                };
                let existing = lookup(&normal)?;
                let kind = match &existing {
                    None => Some(ConflictKind::NotFound),
                    Some((m, _)) if m.is_tree() || *m == ferabido::EntryMode::COMMIT => {
                        Some(ConflictKind::NotAFile)
                    }
                    Some(_) => match expect {
                        Expect::Absent => Some(ConflictKind::AlreadyExists),
                        other => check(other, &existing).err(),
                    },
                };
                match kind {
                    Some(kind) => conflicts.push(PathConflict {
                        path: path.clone(),
                        kind,
                    }),
                    None => edits.push(Edit::Remove { path: normal }),
                }
            }
            FileChange::Move {
                from,
                to,
                content,
                mode,
                expect,
            } => {
                let source = take(from, &mut conflicts);
                let target = take(to, &mut conflicts);
                let (Some(source), Some(target)) = (source, target) else {
                    continue;
                };
                let existing = lookup(&source)?;
                let kind = match &existing {
                    None => Some(ConflictKind::NotFound),
                    Some((m, _)) if m.is_tree() || *m == ferabido::EntryMode::COMMIT => {
                        Some(ConflictKind::NotAFile)
                    }
                    Some(_) => match expect {
                        Expect::Absent => Some(ConflictKind::AlreadyExists),
                        other => check(other, &existing).err(),
                    },
                };
                if let Some(kind) = kind {
                    conflicts.push(PathConflict {
                        path: from.clone(),
                        kind,
                    });
                    continue;
                }
                if lookup(&target)?.is_some() {
                    conflicts.push(PathConflict {
                        path: to.clone(),
                        kind: ConflictKind::AlreadyExists,
                    });
                    continue;
                }
                let source_mode = existing.map_or(ferabido::EntryMode::BLOB, |(m, _)| m);
                let new = if content.is_some() || mode.is_some() {
                    let entry_mode = mode.map_or(source_mode, FileMode::to_ferabido);
                    // A new mode without new content keeps the content: read it only then.
                    let bytes = match content {
                        Some(bytes) => bytes.clone(),
                        None => read_blob(repo, lookup(&source)?.map(|(_, id)| id))?,
                    };
                    Some((entry_mode, bytes))
                } else {
                    None
                };
                edits.push(Edit::Move {
                    from: source,
                    to: target,
                    content: new,
                });
            }
        }
    }
    if conflicts.is_empty() {
        Ok(edits)
    } else {
        Err(WriteError::Conflicts(conflicts))
    }
}

fn read_blob(repo: &ferabido::Repository, id: Option<ferabido::ObjectId>) -> Result<Vec<u8>, GitError> {
    use std::io::Read;
    let Some(id) = id else {
        return Ok(Vec::new());
    };
    let mut data = Vec::new();
    repo.blob_reader(&id)?.read_to_end(&mut data)?;
    Ok(data)
}

/// Runs the edits on the editor and reports the changed paths. An edit the tree refuses (a file where a
/// directory is needed) becomes a conflict.
fn apply(
    repo: &ferabido::Repository,
    editor: &mut ferabido::TreeEditor<'_>,
    edits: Vec<Edit>,
) -> Result<Vec<ChangedFile>, WriteError> {
    let mut files = Vec::new();
    for edit in edits {
        match edit {
            Edit::Set {
                path,
                mode,
                content,
                kind,
            } => {
                let blob = repo.write_blob(&content)?;
                editor
                    .set(&path, mode, blob)
                    .map_err(|e| tree_conflict(e, &path))?;
                files.push(ChangedFile {
                    path,
                    kind,
                    from: None,
                    blob: Some(ObjectId::from_ferabido(blob)),
                });
            }
            Edit::Remove { path } => {
                editor.remove(&path).map_err(|e| tree_conflict(e, &path))?;
                files.push(ChangedFile {
                    path,
                    kind: ChangeKind::Deleted,
                    from: None,
                    blob: None,
                });
            }
            Edit::Move { from, to, content } => {
                editor.rename(&from, &to).map_err(|e| tree_conflict(e, &to))?;
                let blob = match content {
                    Some((mode, bytes)) => {
                        let blob = repo.write_blob(&bytes)?;
                        editor.set(&to, mode, blob).map_err(|e| tree_conflict(e, &to))?;
                        Some(blob)
                    }
                    None => None,
                };
                files.push(ChangedFile {
                    path: to,
                    kind: ChangeKind::Moved,
                    from: Some(from),
                    blob: blob.map(ObjectId::from_ferabido),
                });
            }
        }
    }
    Ok(files)
}

fn tree_conflict(error: ferabido::Error, path: &str) -> WriteError {
    match error {
        ferabido::Error::TreeEditConflict { conflict, .. } => WriteError::Conflicts(vec![PathConflict {
            path: path.to_owned(),
            kind: match conflict {
                ferabido::TreeConflict::AlreadyExists => ConflictKind::AlreadyExists,
                ferabido::TreeConflict::NotFound => ConflictKind::NotFound,
                _ => ConflictKind::ParentNotADirectory,
            },
        }]),
        ferabido::Error::InvalidTreePath { .. } => WriteError::Conflicts(vec![PathConflict {
            path: path.to_owned(),
            kind: ConflictKind::InvalidPath,
        }]),
        e => e.into(),
    }
}
