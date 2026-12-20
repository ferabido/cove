//! Writing code: commits, references and patches (E07.8 to E07.11; docs/dev/code-write.md).
//!
//! Typed operations on [`RepoStorage`](crate::RepoStorage) that change a repository without a work tree or
//! an index: the library's tree editor builds the new tree, `commit_tree` writes the commit and a
//! reference transaction with an expected old value moves the branch. Every operation runs on the
//! executor (bounded blocking pool, [`Deadline`](crate::Deadline), `Cancel`) and takes and returns types
//! of this crate only.
//!
//! | Module | Operations |
//! |---|---|
//! | `commit` | [`commit_files`](crate::RepoStorage::commit_files): create, update, delete and move files in one commit |
//! | `patch` | [`check_patch`](crate::RepoStorage::check_patch) (dry run) and [`apply_patch`](crate::RepoStorage::apply_patch) |
//! | `pick` | [`pick_commit`](crate::RepoStorage::pick_commit): cherry-pick or revert one commit onto a branch as a new branch |
//! | `refs` | branches ([`create_branch`](crate::RepoStorage::create_branch), [`rename_branch`](crate::RepoStorage::rename_branch), [`delete_branch`](crate::RepoStorage::delete_branch)) and tags ([`create_tag`](crate::RepoStorage::create_tag), [`delete_tag`](crate::RepoStorage::delete_tag)) |
//!
//! Failures that the caller can act on are a [`WriteError`] (a branch that moved, a file that changed, a
//! name that is taken); infrastructure failures are its [`WriteError::Git`] variant.

mod commit;
mod merge;
mod patch;
mod pick;
mod refs;
mod resolve;

pub use commit::{
    ChangeKind, ChangedFile, CommitFiles, Committed, ConflictKind, Content, Expect, FileChange, FileMode,
    Identity, NewBranch, PathConflict, finish_message,
};
pub use merge::{BranchUpdated, MergeBranches, MergeStyle, Merged, UpdateBranch, UpdateMethod};
pub use patch::{
    ApplyPatch, CheckPatch, Patch, PatchFile, PatchFileStatus, PatchReport, Patched, RejectedHunk,
};
pub use pick::{PickCommit, PickKind, Picked};
pub use refs::{Annotation, CreateBranch, CreateTag, DeleteRef, RefChanged, RenameBranch};
pub use resolve::{
    ConflictSide, ConflictedFile, MAX_SIDE_BYTES, MergeConflicts, Resolution, ResolveConflicts, Resolved,
};

use crate::{GitError, ObjectId};

/// The most commits a rebase merge replays.
pub const MAX_REBASE_COMMITS: usize = 1_000;

/// Why a write operation did not happen. Nothing was changed when one of these is returned.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WriteError {
    /// The git layer failed (deadline, closed executor, library failure).
    #[error(transparent)]
    Git(#[from] GitError),
    /// The branch does not exist and no new one was asked for.
    #[error("no such branch")]
    BranchNotFound,
    /// A new branch was asked for and a branch of that name exists.
    #[error("the branch exists")]
    BranchExists,
    /// The start point of a new branch names no commit.
    #[error("start point not found")]
    StartNotFound,
    /// The branch is not where the caller expected it, or it moved while the commit was made. `actual`
    /// is its tip now (`None`: it does not exist).
    #[error("the branch changed")]
    TipChanged {
        /// The tip of the branch now.
        actual: Option<ObjectId>,
    },
    /// Some paths of the request do not fit the tree; no commit was made. All are listed.
    #[error("{} path(s) conflict", .0.len())]
    Conflicts(Vec<PathConflict>),
    /// The change would not change the tree (and an empty commit was not asked for).
    #[error("nothing to commit")]
    NothingToCommit,
    /// The name of an author or committer, or an expected object id, is not valid.
    #[error("invalid identity or object id")]
    InvalidInput,
    /// The branch or tag name is not a valid reference name.
    #[error("invalid reference name")]
    InvalidName,
    /// A tag of that name exists.
    #[error("the tag exists")]
    TagExists,
    /// There is no such tag.
    #[error("no such tag")]
    TagNotFound,
    /// A reference whose name is a prefix of the new one, or has it as prefix, exists (`a` and `a/b`).
    #[error("the name clashes with another reference")]
    NameConflict,
    /// The patch cannot be read, or the library refuses it (whitespace errors under `error`); the text
    /// says why.
    #[error("invalid patch: {0}")]
    PatchInvalid(String),
    /// The patch does not apply: files or hunks fail, or a three-way merge conflicts. The report says
    /// which; nothing was written to the branch.
    #[error("the patch does not apply")]
    PatchFailed(PatchReport),
    /// The branch is the one `HEAD` points at (the default branch) and cannot be deleted.
    #[error("the branch is the default branch")]
    IsHead,
    /// The head branch of a merge does not exist.
    #[error("no such head branch")]
    HeadNotFound,
    /// The head branch is not where the caller expected it, or it moved while the merge was made.
    #[error("the head branch changed")]
    HeadChanged {
        /// The tip of the head branch now (`None`: it does not exist).
        actual: Option<ObjectId>,
    },
    /// The merge conflicts: nothing was changed. At most 1,000 paths are listed, sorted; `total` counts all.
    #[error("{total} path(s) conflict in the merge")]
    MergeConflicts {
        /// The conflicting paths.
        paths: Vec<String>,
        /// How many paths conflict.
        total: usize,
    },
    /// The head is reachable from the base: there is nothing to merge.
    #[error("nothing to merge")]
    NothingToMerge,
    /// The two branches have no common history.
    #[error("unrelated histories")]
    Unrelated,
    /// A fast-forward was asked, but the base has commits the head lacks.
    #[error("not a fast-forward")]
    NotFastForward,
    /// A rebase was asked and the commits to replay include a merge commit.
    #[error("the commits cannot be rebased")]
    RebaseNotPossible,
    /// A rebase was asked and there are more than [`MAX_REBASE_COMMITS`] commits to replay.
    #[error("too many commits")]
    TooManyCommits,
}

impl From<ferabido::Error> for WriteError {
    fn from(e: ferabido::Error) -> WriteError {
        match e {
            ferabido::Error::InvalidRefName { .. } => WriteError::InvalidName,
            e => WriteError::Git(GitError::from(e)),
        }
    }
}
