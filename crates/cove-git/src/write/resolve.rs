//! Resolving the conflicts of a pull request in the browser or a tool (E11.35; docs/dev/pulls.md): the base
//! branch is merged into the head branch, and for each file the three-way merge could not settle the caller
//! says what the result is. Built in memory with the library's tree merge: no work tree, no index.
//!
//! [`RepoStorage::merge_conflicts`] lists the conflicted files with the three sides, [`RepoStorage::resolve_conflicts`]
//! writes the merge commit (parents: head tip, base tip) onto the head branch in one reference transaction
//! whose expected old value is the head tip the caller looked at.

use super::WriteError;
use super::commit::Identity;
use crate::code::{check_cancel, locate};
use crate::executor::Deadline;
use crate::{ObjectId, RepoKey, RepoStorage};

/// The largest side of a conflict whose text is returned, in bytes.
pub const MAX_SIDE_BYTES: usize = 256 * 1024;

/// One version of a conflicted file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSide {
    /// The blob.
    pub blob: ObjectId,
    /// The file mode (octal, as git prints it).
    pub mode: u32,
    /// The text; `None` for a binary file or one larger than [`MAX_SIDE_BYTES`].
    pub text: Option<String>,
}

/// A file the merge could not settle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictedFile {
    /// The path.
    pub path: String,
    /// The merge base's version, when it has one.
    pub base: Option<ConflictSide>,
    /// The head branch's version (`None`: the head deleted the file).
    pub head: Option<ConflictSide>,
    /// The base branch's version (`None`: the base branch deleted the file).
    pub theirs: Option<ConflictSide>,
    /// The merge's attempt, with conflict markers, when it is text.
    pub merged: Option<String>,
}

/// What [`RepoStorage::merge_conflicts`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeConflicts {
    /// The head tip the files are about.
    pub head: ObjectId,
    /// The base tip the files are about.
    pub base: ObjectId,
    /// The conflicted files (at most [`crate::pulls::MAX_CONFLICT_PATHS`], sorted).
    pub files: Vec<ConflictedFile>,
    /// How many files conflict.
    pub total: usize,
}

/// What the result of one conflicted file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The head branch's version (a file it deleted is deleted).
    Head,
    /// The base branch's version (a file it deleted is deleted).
    Base,
    /// This content, with the mode the head (else the base) had.
    Content(Vec<u8>),
}

/// A request for [`RepoStorage::resolve_conflicts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveConflicts {
    /// The base branch (short name).
    pub base_branch: String,
    /// The head branch (short name); the merge commit goes onto it.
    pub head_branch: String,
    /// The head tip the caller looked at; a branch elsewhere is [`WriteError::HeadChanged`].
    pub expected_head: Option<String>,
    /// One resolution for every conflicted file, by path.
    pub resolutions: Vec<(String, Resolution)>,
    /// The complete commit message.
    pub message: String,
    /// The author and committer.
    pub committer: Identity,
}

/// What a resolution made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The merge commit, the new head tip.
    pub commit: ObjectId,
    /// The head tip before.
    pub old_head: ObjectId,
    /// The base tip that was merged.
    pub base: ObjectId,
    /// How many files were resolved.
    pub files: usize,
}

fn tips(
    repo: &ferabido::Repository,
    base_branch: &str,
    head_branch: &str,
) -> Result<(ferabido::ObjectId, ferabido::ObjectId, ferabido::ObjectId), WriteError> {
    let read = |name: &str| match repo.find_reference(format!("refs/heads/{name}")) {
        Ok(found) => Ok(found.and_then(|r| r.id)),
        Err(ferabido::Error::InvalidRefName { .. }) => Err(WriteError::InvalidName),
        Err(e) => Err(WriteError::from(e)),
    };
    let base = read(base_branch)?.ok_or(WriteError::BranchNotFound)?;
    let head = read(head_branch)?.ok_or(WriteError::HeadNotFound)?;
    let Some(merge_base) = repo.merge_base(&base, &head)? else {
        return Err(WriteError::Unrelated);
    };
    Ok((base, head, merge_base))
}

fn side_of(
    repo: &ferabido::Repository,
    side: Option<&ferabido::ConflictSide>,
) -> Result<Option<ConflictSide>, WriteError> {
    let Some(side) = side else { return Ok(None) };
    let blob = repo.find_blob(&side.id)?;
    let text = (blob.data().len() <= MAX_SIDE_BYTES)
        .then(|| std::str::from_utf8(blob.data()).ok().map(str::to_owned))
        .flatten();
    Ok(Some(ConflictSide {
        blob: ObjectId::from_ferabido(side.id),
        mode: side.mode.bits(),
        text,
    }))
}

fn lossy(bytes: impl AsRef<[u8]>) -> String {
    String::from_utf8_lossy(bytes.as_ref()).into_owned()
}

fn list(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    base_branch: &str,
    head_branch: &str,
) -> Result<MergeConflicts, WriteError> {
    let (base, head, merge_base) = tips(repo, base_branch, head_branch)?;
    if repo.is_ancestor(&base, &head)? {
        return Err(WriteError::NothingToMerge);
    }
    let merged = repo.merge_trees(
        merge_base,
        head,
        base,
        &ferabido::MergeOptions::new().cancel(cancel.clone()),
    )?;
    let mut conflicts = merged.conflicts;
    conflicts.sort_by(|a, b| a.path.cmp(&b.path));
    let total = conflicts.len();
    conflicts.truncate(crate::pulls::MAX_CONFLICT_PATHS);
    let mut files = Vec::new();
    for c in &conflicts {
        let path = lossy(&c.path);
        // The attempt with markers is a file of the merged tree.
        let components: Vec<String> = path.split('/').map(str::to_owned).collect();
        let parts: Vec<&str> = components.iter().map(String::as_str).collect();
        let attempt = locate(repo, &merged.tree, &parts)
            .ok()
            .and_then(|found| repo.find_blob(&found.id()).ok())
            .filter(|b| b.data().len() <= MAX_SIDE_BYTES)
            .and_then(|b| std::str::from_utf8(b.data()).ok().map(str::to_owned));
        files.push(ConflictedFile {
            path,
            base: side_of(repo, c.base.as_ref())?,
            head: side_of(repo, c.ours.as_ref())?,
            theirs: side_of(repo, c.theirs.as_ref())?,
            merged: attempt,
        });
    }
    Ok(MergeConflicts {
        head: ObjectId::from_ferabido(head),
        base: ObjectId::from_ferabido(base),
        files,
        total,
    })
}

fn resolve(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &ResolveConflicts,
) -> Result<Resolved, WriteError> {
    let (base, head, merge_base) = tips(repo, &request.base_branch, &request.head_branch)?;
    if let Some(expected) = &request.expected_head {
        let want = ferabido::ObjectId::from_hex(repo.object_format(), expected.as_bytes())
            .map_err(|_| WriteError::InvalidInput)?;
        if want != head {
            return Err(WriteError::HeadChanged {
                actual: Some(ObjectId::from_ferabido(head)),
            });
        }
    }
    if repo.is_ancestor(&base, &head)? {
        return Err(WriteError::NothingToMerge);
    }
    check_cancel(cancel)?;
    let merged = repo.merge_trees(
        merge_base,
        head,
        base,
        &ferabido::MergeOptions::new().cancel(cancel.clone()),
    )?;
    let wanted = |path: &[u8]| request.resolutions.iter().find(|(p, _)| p.as_bytes() == path);
    // Every conflicted file needs a resolution; a resolution for a file that does not conflict is refused.
    let mut open: Vec<String> = merged
        .conflicts
        .iter()
        .filter(|c| wanted(&c.path).is_none())
        .map(|c| lossy(&c.path))
        .collect();
    if !open.is_empty() {
        open.sort();
        let total = open.len();
        open.truncate(crate::pulls::MAX_CONFLICT_PATHS);
        return Err(WriteError::MergeConflicts { paths: open, total });
    }
    if request
        .resolutions
        .iter()
        .any(|(p, _)| !merged.conflicts.iter().any(|c| c.path.as_slice() == p.as_bytes()))
    {
        return Err(WriteError::InvalidInput);
    }
    let mut editor = repo.tree_editor(Some(&merged.tree))?.with_cancel(cancel.clone());
    for c in &merged.conflicts {
        let Some((_, resolution)) = wanted(&c.path) else {
            continue;
        };
        let chosen = match resolution {
            Resolution::Head => c.ours.as_ref().map(|s| (s.mode, s.id)),
            Resolution::Base => c.theirs.as_ref().map(|s| (s.mode, s.id)),
            Resolution::Content(bytes) => {
                let mode = c
                    .ours
                    .as_ref()
                    .or(c.theirs.as_ref())
                    .map_or(ferabido::EntryMode::BLOB, |s| s.mode);
                Some((mode, repo.write_blob(bytes)?))
            }
        };
        match chosen {
            Some((mode, id)) => editor
                .set(&c.path, mode, id)
                .map_err(|_| WriteError::InvalidInput)?,
            None => {
                // The side deleted the file: it goes away (it may not be in the attempt at all).
                let _ = editor.remove(&c.path);
            }
        }
    }
    let tree = editor.write()?;
    let who = request.committer.to_ferabido();
    let message = super::finish_message(&request.message, None);
    let commit = repo
        .commit_tree(
            ferabido::NewCommit::new(tree, who.clone(), who, message)
                .parent(head)
                .parent(base),
        )
        .map_err(|e| match e {
            ferabido::Error::InvalidArgument { .. } => WriteError::InvalidInput,
            e => e.into(),
        })?;
    let head_full = format!("refs/heads/{}", request.head_branch);
    match repo
        .transaction()
        .message(format!(
            "pull request: resolve conflicts of {} with {}",
            request.head_branch, request.base_branch
        ))
        .update(&head_full, commit, ferabido::Expected::Value(head))
        .commit()
    {
        Ok(()) => {}
        Err(ferabido::Error::Conflict { .. } | ferabido::Error::Locked { .. }) => {
            let now = repo.find_reference(&head_full).ok().flatten().and_then(|r| r.id);
            return Err(WriteError::HeadChanged {
                actual: now.map(ObjectId::from_ferabido),
            });
        }
        Err(e) => return Err(e.into()),
    }
    Ok(Resolved {
        commit: ObjectId::from_ferabido(commit),
        old_head: ObjectId::from_ferabido(head),
        base: ObjectId::from_ferabido(base),
        files: merged.conflicts.len(),
    })
}

impl RepoStorage {
    /// Merges the base branch into the head branch in memory and lists the files that conflict, with the
    /// three sides and the merge's attempt. Changes nothing.
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`] (base), [`WriteError::HeadNotFound`], [`WriteError::NothingToMerge`]
    /// (the head contains the base), [`WriteError::Unrelated`] and [`WriteError::Git`]. A merge without
    /// conflicts is a result with no files.
    pub async fn merge_conflicts(
        &self,
        id: impl Into<RepoKey>,
        base_branch: String,
        head_branch: String,
        deadline: impl Into<Deadline>,
    ) -> Result<MergeConflicts, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "merge_conflicts",
                deadline,
                move |repo, cancel| Ok(list(repo, cancel, &base_branch, &head_branch)),
            )
            .await?
    }

    /// Merges the base branch into the head branch with the given resolution for every conflicted file and
    /// moves the head in one reference transaction whose expected old value is the tip the work was built on.
    /// Nothing is changed when an error is returned.
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`], [`WriteError::HeadNotFound`], [`WriteError::HeadChanged`],
    /// [`WriteError::NothingToMerge`], [`WriteError::Unrelated`], [`WriteError::MergeConflicts`] (files
    /// without a resolution, listed), [`WriteError::InvalidInput`] (a resolution for a file that does not
    /// conflict, a bad id or identity) and [`WriteError::Git`].
    pub async fn resolve_conflicts(
        &self,
        id: impl Into<RepoKey>,
        request: ResolveConflicts,
        deadline: impl Into<Deadline>,
    ) -> Result<Resolved, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "resolve_conflicts",
                deadline,
                move |repo, cancel| Ok(resolve(repo, cancel, &request)),
            )
            .await?
    }
}
