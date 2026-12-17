//! The commit service (E07.8): create, update, delete and move files in one commit.

use base64ct::{Base64, Encoding};
use cove_git::ObjectId;
use cove_git::receive::RefUpdate;
use cove_git::write::{self as git, Expect, FileChange, NewBranch, WriteError};
use serde::{Deserialize, Serialize};

use super::{GIT_TIMEOUT, RefChange, authorize_write, commit_identity, protect, record_push, write_error};
use crate::actor::Actor;
use crate::code::path_of;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, FieldError, codes};
use crate::repos::RepoRef;

/// The most paths one commit may change.
pub const MAX_COMMIT_FILES: usize = 1000;
/// The largest content of one file, in bytes (decoded).
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
/// The largest total content of one commit, in bytes (decoded).
pub const MAX_COMMIT_BYTES: usize = 64 * 1024 * 1024;
/// The longest commit message, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// The kind of a file entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileMode {
    /// A regular file.
    Regular,
    /// An executable file.
    Executable,
    /// A symbolic link; the content is the target.
    Symlink,
}

impl From<FileMode> for git::FileMode {
    fn from(mode: FileMode) -> Self {
        match mode {
            FileMode::Regular => git::FileMode::Regular,
            FileMode::Executable => git::FileMode::Executable,
            FileMode::Symlink => git::FileMode::Symlink,
        }
    }
}

/// What a file must be for a change to go ahead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ExpectedFile {
    /// Anything.
    #[default]
    Any,
    /// The path does not exist yet.
    Absent,
    /// The file is this blob (hexadecimal object id), as the caller read it.
    Blob(String),
}

/// The content of a file as the caller sends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileData {
    /// Text, stored as UTF-8 bytes exactly as given.
    Text(String),
    /// Bytes, base64 encoded (standard alphabet, with padding).
    Base64(String),
    /// Raw bytes, for an interface that has them already (the web upload).
    Bytes(Vec<u8>),
}

impl FileData {
    fn decode(&self) -> Result<Vec<u8>, &'static str> {
        match self {
            FileData::Text(text) => Ok(text.as_bytes().to_vec()),
            FileData::Bytes(bytes) => Ok(bytes.clone()),
            FileData::Base64(encoded) => {
                let compact: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
                Base64::decode_vec(&compact).map_err(|_| codes::INVALID)
            }
        }
    }

    fn len_hint(&self) -> usize {
        match self {
            FileData::Text(text) => text.len(),
            FileData::Bytes(bytes) => bytes.len(),
            FileData::Base64(encoded) => encoded.len() / 4 * 3,
        }
    }
}

/// One change of a commit. A path appears once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOp {
    /// Create or replace a file.
    Write {
        /// The path.
        path: String,
        /// The new content.
        content: FileData,
        /// The kind of entry; an existing file keeps its kind, a new one is regular.
        mode: Option<FileMode>,
        /// What the path must be now (create: [`ExpectedFile::Absent`]; update: the blob read).
        expect: ExpectedFile,
    },
    /// Delete a file.
    Delete {
        /// The path.
        path: String,
        /// What the file must be now.
        expect: ExpectedFile,
    },
    /// Move a file, optionally with new content. The new path must not exist.
    Move {
        /// The old path.
        from: String,
        /// The new path.
        to: String,
        /// New content (`None`: the content stays).
        content: Option<FileData>,
        /// The kind of entry at the new place (`None`: unchanged).
        mode: Option<FileMode>,
        /// What the file at `from` must be now.
        expect: ExpectedFile,
    },
}

/// A commit of several file changes.
#[derive(Clone, Debug)]
pub struct CommitFiles {
    /// The repository.
    pub repo: RepoRef,
    /// The short branch name.
    pub branch: String,
    /// Create the branch (it must not exist). In a repository without commits the branch is created
    /// whether this is set or not.
    pub create_branch: bool,
    /// For a new branch: the revision it starts from (branch, tag, commit id). Default: the default branch,
    /// or no history at all in a repository without commits.
    pub start: Option<String>,
    /// The tip the change is based on (hexadecimal commit id); a branch elsewhere is `Conflict`
    /// [`codes::BRANCH_CHANGED`](super::codes::BRANCH_CHANGED).
    pub expected_tip: Option<String>,
    /// The changes.
    pub files: Vec<FileOp>,
    /// The commit message.
    pub message: String,
    /// Add a `Signed-off-by` line of the author.
    pub signoff: bool,
    /// Commit although the tree does not change.
    pub allow_empty: bool,
}

/// Why a path of the request does not fit the repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictReason {
    /// The path is not valid.
    InvalidPath,
    /// The request names the path twice.
    Duplicate,
    /// The path exists (a create or a move onto it).
    AlreadyExists,
    /// The path does not exist (an update, delete or move).
    NotFound,
    /// The file is not the blob the caller expected: it changed since it was read (`actual_blob`).
    Changed,
    /// The path is a directory or a submodule where a file is needed.
    NotAFile,
    /// A directory on the way to the path is a file, a link or a submodule.
    ParentNotADirectory,
}

/// A path that does not fit; nothing was committed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PathConflict {
    /// The path as given.
    pub path: String,
    /// What is wrong.
    pub reason: ConflictReason,
    /// For [`ConflictReason::Changed`]: the blob the path holds now (`None`: it is gone).
    pub actual_blob: Option<String>,
}

impl From<git::PathConflict> for PathConflict {
    fn from(c: git::PathConflict) -> Self {
        use git::ConflictKind as K;
        let (reason, actual_blob) = match c.kind {
            K::InvalidPath => (ConflictReason::InvalidPath, None),
            K::Duplicate => (ConflictReason::Duplicate, None),
            K::AlreadyExists => (ConflictReason::AlreadyExists, None),
            K::NotFound => (ConflictReason::NotFound, None),
            K::BlobChanged { actual } => (ConflictReason::Changed, actual.map(|id| id.to_hex())),
            K::NotAFile => (ConflictReason::NotAFile, None),
            K::ParentNotADirectory => (ConflictReason::ParentNotADirectory, None),
        };
        PathConflict {
            path: c.path,
            reason,
            actual_blob,
        }
    }
}

/// What happened to a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// A new file.
    Added,
    /// A changed file.
    Modified,
    /// A removed file.
    Deleted,
    /// The new path of a moved file.
    Moved,
}

/// One path a commit changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    /// The path (the new path of a move).
    pub path: String,
    /// What happened.
    pub change: ChangeKind,
    /// The old path of a move.
    pub from: Option<String>,
    /// The blob now at the path (absent for a delete, and for a move that kept the content).
    pub blob: Option<String>,
}

/// A made commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CommitResult {
    /// The new commit (hexadecimal).
    pub commit: String,
    /// Its tree.
    pub tree: String,
    /// Its parent; absent for a root commit.
    pub parent: Option<String>,
    /// The short branch name.
    pub branch: String,
    /// The full reference name (`refs/heads/main`).
    pub reference: String,
    /// The tip before; absent when the branch was created.
    pub old_tip: Option<String>,
    /// Whether the branch was created.
    pub created_branch: bool,
    /// The changed paths in request order.
    pub files: Vec<ChangedFile>,
}

/// The outcome of [`commit_files`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The commit was made and the branch moved.
    Committed(CommitResult),
    /// Some paths do not fit the tree: nothing was committed. All of them are listed.
    Conflicts(Vec<PathConflict>),
}

/// Commits `input.files` to a branch in one commit, authored by the actor.
///
/// A path conflict (a file that exists, changed or is missing, a duplicate or invalid path) is the
/// [`CommitOutcome::Conflicts`] outcome. Publishes [`Event::RepositoryPushed`](crate::events::Event).
///
/// Errors: `NotFound`, `Forbidden`, `Unauthenticated` (the access check; archived repositories are
/// `Conflict` `repository_archived`); `Invalid` on `branch` (`required`, `too_long`, `invalid`, `unknown`
/// for a missing branch), `start` (`unknown`), `expected_tip` (`invalid`), `message` (`required`,
/// `too_long`), `files` (`required` when empty, `out_of_range` over [`MAX_COMMIT_FILES`], `too_large` over
/// [`MAX_COMMIT_BYTES`]) and `files[<n>]...` fields (`path`, `content`: `invalid`, `too_large`);
/// `Conflict` [`codes::BRANCH_CHANGED`](super::codes::BRANCH_CHANGED),
/// [`BRANCH_EXISTS`](super::codes::BRANCH_EXISTS),
/// [`NOTHING_TO_COMMIT`](super::codes::NOTHING_TO_COMMIT); whatever the protection hook returns.
pub async fn commit_files(ctx: &Ctx, actor: &Actor, input: CommitFiles) -> Result<CommitOutcome, Error> {
    let (repository, _user) = match authorize_write(ctx, actor, input.repo.clone()).await {
        Ok(granted) => granted,
        // A maintainer of a pull request from this fork may change the pull request's head branch (E11.32).
        Err(Error::Forbidden) if !input.create_branch => {
            let repository = crate::repos::repository_for_git(ctx, actor, input.repo.clone(), false).await?;
            if !crate::pulls::may_edit_branch(ctx, actor, repository.id, &input.branch).await {
                return Err(Error::Forbidden);
            }
            (repository, actor.user_id())
        }
        Err(error) => return Err(error),
    };
    let repo_id = repository.id;

    let changes = validate(&input)?;
    let identity = commit_identity(ctx, actor).await?;

    let reference = format!("refs/heads/{}", input.branch);
    let paths: Vec<String> = input.files.iter().flat_map(op_paths).collect();
    let change = if input.create_branch {
        RefChange::Create
    } else {
        RefChange::Update
    };
    protect(ctx, actor, repo_id, &reference, change, None, &paths).await?;

    let new_branch = input.create_branch.then(|| NewBranch {
        start: input
            .start
            .clone()
            .or_else(|| (!repository.empty).then(|| repository.default_branch.clone())),
    });
    let mut request = git::CommitFiles {
        branch: input.branch.clone(),
        new_branch,
        expected_tip: input.expected_tip.clone(),
        changes,
        message: input.message.clone(),
        author: identity.clone(),
        committer: identity,
        signoff: input.signoff,
        allow_empty: input.allow_empty,
    };
    let storage = crate::signing::signing_storage(ctx, actor).await;
    let mut result = storage
        .commit_files(repo_id.get(), request.clone(), library_deadline(GIT_TIMEOUT))
        .await;
    // A repository without commits takes its first commit on whatever branch is named.
    if matches!(result, Err(WriteError::BranchNotFound)) && request.new_branch.is_none() {
        let facts = ctx
            .repos()
            .facts(repo_id.get(), library_deadline(GIT_TIMEOUT))
            .await
            .map_err(|e| write_error(repo_id, "commit_files", e.into()))?;
        if facts.empty {
            request.new_branch = Some(NewBranch { start: None });
            result = storage
                .commit_files(repo_id.get(), request, library_deadline(GIT_TIMEOUT))
                .await;
        }
    }
    let done = match result {
        Ok(done) => done,
        Err(WriteError::Conflicts(conflicts)) => {
            return Ok(CommitOutcome::Conflicts(
                conflicts.into_iter().map(Into::into).collect(),
            ));
        }
        Err(e) => return Err(write_error(repo_id, "commit_files", e)),
    };

    record_push(
        ctx,
        actor,
        repo_id,
        vec![RefUpdate {
            name: reference.clone(),
            old: done.old_tip,
            new: Some(done.commit),
        }],
    )
    .await;
    Ok(CommitOutcome::Committed(commit_result(done, reference)))
}

/// The service's view of what the git layer committed.
pub(super) fn commit_result(done: git::Committed, reference: String) -> CommitResult {
    CommitResult {
        commit: done.commit.to_hex(),
        tree: done.tree.to_hex(),
        parent: done.parent.map(|id: ObjectId| id.to_hex()),
        branch: done.branch,
        reference,
        old_tip: done.old_tip.map(|id| id.to_hex()),
        created_branch: done.created_branch,
        files: done
            .files
            .into_iter()
            .map(|f| ChangedFile {
                path: f.path,
                change: match f.kind {
                    git::ChangeKind::Added => ChangeKind::Added,
                    git::ChangeKind::Modified => ChangeKind::Modified,
                    git::ChangeKind::Deleted => ChangeKind::Deleted,
                    git::ChangeKind::Moved => ChangeKind::Moved,
                },
                from: f.from,
                blob: f.blob.map(|id| id.to_hex()),
            })
            .collect(),
    }
}

fn op_paths(op: &FileOp) -> Vec<String> {
    match op {
        FileOp::Write { path, .. } | FileOp::Delete { path, .. } => vec![path.clone()],
        FileOp::Move { from, to, .. } => vec![from.clone(), to.clone()],
    }
}

fn expect(expected: &ExpectedFile) -> Expect {
    match expected {
        ExpectedFile::Any => Expect::Any,
        ExpectedFile::Absent => Expect::Absent,
        ExpectedFile::Blob(id) => Expect::Blob(id.clone()),
    }
}

/// Checks the whole input, collecting every field error, and turns the operations into the git layer's.
fn validate(input: &CommitFiles) -> Result<Vec<FileChange>, Error> {
    let mut fields: Vec<FieldError> = Vec::new();
    if let Err(code) = crate::repos::rules::check_branch(&input.branch) {
        fields.push(FieldError::new("branch", code));
    }
    if let Some(start) = &input.start
        && (start.is_empty() || start.len() > 1024 || start.contains('\0'))
    {
        fields.push(FieldError::new("start", codes::INVALID));
    }
    if let Some(tip) = &input.expected_tip
        && !is_object_id(tip)
    {
        fields.push(FieldError::new("expected_tip", codes::INVALID));
    }
    if input.message.trim().is_empty() {
        fields.push(FieldError::new("message", codes::REQUIRED));
    } else if input.message.len() > MAX_MESSAGE_BYTES {
        fields.push(FieldError::new("message", codes::TOO_LONG));
    }
    if input.files.is_empty() && !input.allow_empty {
        fields.push(FieldError::new("files", codes::REQUIRED));
    }
    if input.files.len() > MAX_COMMIT_FILES {
        fields.push(FieldError::new("files", codes::OUT_OF_RANGE));
    }

    let mut changes = Vec::with_capacity(input.files.len());
    let mut total = 0usize;
    for (n, op) in input.files.iter().enumerate() {
        let mut check_path = |name: &str, path: &str| {
            if path_of(path).is_err() || path.trim_matches('/').is_empty() {
                fields.push(FieldError::new(format!("files[{n}].{name}"), codes::INVALID));
            }
        };
        let mut data = |content: &FileData, fields: &mut Vec<FieldError>| -> Vec<u8> {
            total = total.saturating_add(content.len_hint());
            if content.len_hint() > MAX_FILE_BYTES {
                fields.push(FieldError::new(
                    format!("files[{n}].content"),
                    crate::code::codes::TOO_LARGE,
                ));
                return Vec::new();
            }
            match content.decode() {
                Ok(bytes) => bytes,
                Err(code) => {
                    fields.push(FieldError::new(format!("files[{n}].content"), code));
                    Vec::new()
                }
            }
        };
        let blob_ok = |expected: &ExpectedFile, fields: &mut Vec<FieldError>| {
            if let ExpectedFile::Blob(id) = expected
                && !is_object_id(id)
            {
                fields.push(FieldError::new(
                    format!("files[{n}].expected_blob"),
                    codes::INVALID,
                ));
            }
        };
        match op {
            FileOp::Write {
                path,
                content,
                mode,
                expect: wanted,
            } => {
                check_path("path", path);
                blob_ok(wanted, &mut fields);
                changes.push(FileChange::Write {
                    path: path.clone(),
                    content: data(content, &mut fields),
                    mode: mode.map(Into::into),
                    expect: expect(wanted),
                });
            }
            FileOp::Delete { path, expect: wanted } => {
                check_path("path", path);
                blob_ok(wanted, &mut fields);
                changes.push(FileChange::Delete {
                    path: path.clone(),
                    expect: expect(wanted),
                });
            }
            FileOp::Move {
                from,
                to,
                content,
                mode,
                expect: wanted,
            } => {
                check_path("from", from);
                check_path("to", to);
                blob_ok(wanted, &mut fields);
                changes.push(FileChange::Move {
                    from: from.clone(),
                    to: to.clone(),
                    content: content.as_ref().map(|c| data(c, &mut fields)),
                    mode: mode.map(Into::into),
                    expect: expect(wanted),
                });
            }
        }
    }
    if total > MAX_COMMIT_BYTES {
        fields.push(FieldError::new("files", crate::code::codes::TOO_LARGE));
    }
    if fields.is_empty() {
        Ok(changes)
    } else {
        Err(Error::Invalid { fields })
    }
}

/// A full object id: 40 or 64 hexadecimal digits.
pub(crate) fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The text of a file edited in a browser, given the line endings the file had before.
///
/// A browser submits the content of a text area with `\r\n` line breaks whatever the file used. A file
/// that held no carriage return at all (LF endings) gets `\n` back; a file with `\r\n` endings (or one
/// that mixes them) keeps what the editor sent, with a bare `\n` turned into `\r\n` when the original
/// used `\r\n` throughout. A new file (`original` empty) is stored with `\n`.
#[must_use]
pub fn match_line_endings(original: &str, edited: &str) -> String {
    let crlf_lines = original.matches("\r\n").count();
    let lf_lines = original.matches('\n').count();
    let all_crlf = crlf_lines > 0 && crlf_lines == lf_lines;
    let unified = edited.replace("\r\n", "\n");
    if all_crlf {
        unified.replace('\n', "\r\n")
    } else if original.contains('\r') {
        edited.to_owned()
    } else {
        unified
    }
}

#[cfg(test)]
mod line_ending_tests {
    use super::match_line_endings;

    #[test]
    fn line_endings_follow_the_original() {
        assert_eq!(match_line_endings("a\nb\n", "a\r\nc\r\n"), "a\nc\n");
        assert_eq!(match_line_endings("a\r\nb\r\n", "a\r\nc\nd"), "a\r\nc\r\nd");
        assert_eq!(match_line_endings("", "x\r\ny"), "x\ny");
        assert_eq!(match_line_endings("a\r\nb\n", "a\r\nb\n"), "a\r\nb\n");
    }
}
