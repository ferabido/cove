//! Updating the head branch of a pull request from its base (E11.12; docs/dev/pulls.md).
//!
//! [`update_branch`] brings the head up to date with the base: [`UpdateMethod::Merge`] makes a merge commit
//! on the head (parents head tip and base tip), [`UpdateMethod::Rebase`] replays the head's commits on the
//! base tip and rewrites the head branch. The git work is `cove_git::write::RepoStorage::update_branch`
//! (in-memory merge, no work tree); the head branch moves in ONE reference transaction whose expected old
//! value is the tip the work was built on, so a push in between fails the call (`head_changed`) and changes
//! nothing. [`try_update_branch`] is the same call that reports file conflicts as data.
//!
//! # Who may
//!
//! Write access to the repository of the head branch (the decision a push gets: archived repositories,
//! read-only tokens and private repositories included) and read access to the pull requests unit. The
//! protection hook ([`RefProtection`](crate::code_write::RefProtection)) is asked for an update of the head
//! branch. The pull request must be open and its head branch must exist.

use cove_git::GitError;
use cove_git::write::{self as git, WriteError};
use serde::{Deserialize, Serialize};

use super::{PullState, codes as pull_codes};
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error};
use crate::code_write::{RefChange, authorize_write, commit_identity, protect, record_push};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::issues::IssueRef;
use crate::repos::RepoRef;

/// How the head is brought up to date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMethod {
    /// A merge commit of the base into the head (a fast-forward when the head is behind the base).
    Merge,
    /// The head's commits replayed on the base; the head branch is rewritten.
    Rebase,
}

impl UpdateMethod {
    /// The name in the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
        }
    }

    fn to_git(self) -> git::UpdateMethod {
        match self {
            Self::Merge => git::UpdateMethod::Merge,
            Self::Rebase => git::UpdateMethod::Rebase,
        }
    }
}

/// Input of [`update_branch`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateBranch {
    /// The pull request.
    pub pull: IssueRef,
    /// Merge or rebase.
    pub method: UpdateMethod,
    /// The head tip the caller looked at (hexadecimal); a head elsewhere is `Conflict head_changed`.
    #[serde(default)]
    pub expected_head: Option<String>,
}

/// A head branch that was brought up to date.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct UpdatedBranch {
    /// The tip of the head branch now.
    pub head: String,
    /// The method used.
    pub method: UpdateMethod,
    /// The head tip before.
    pub old_head: String,
    /// The base tip the head was brought up to.
    pub base: String,
}

/// What [`try_update_branch`] reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum UpdateOutcome {
    /// The head branch was updated.
    Updated(UpdatedBranch),
    /// Merging or replaying conflicts; nothing was changed.
    Conflicts {
        /// The conflicting files (at most 1,000, sorted).
        files: Vec<String>,
        /// How many files conflict.
        total: u64,
    },
}

/// Brings the head branch of an open pull request up to date with its base (rules in the module
/// documentation).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_open`,
/// `head_deleted`, `base_missing`, `up_to_date` (the head contains the base), `unrelated`,
/// `merge_conflicts` (use [`try_update_branch`] for the files), `rebase_not_possible`, `too_many_commits`,
/// `head_changed`; `Invalid` on `expected_head`; whatever the protection hook returns. Records the change
/// like a push, so the pull request is tracked (a rebase counts as a force push).
pub async fn update_branch(ctx: &Ctx, actor: &Actor, input: UpdateBranch) -> Result<UpdatedBranch, Error> {
    match try_update_branch(ctx, actor, input).await? {
        UpdateOutcome::Updated(done) => Ok(done),
        UpdateOutcome::Conflicts { .. } => Err(Error::conflict(pull_codes::MERGE_CONFLICTS)),
    }
}

/// [`update_branch`] with file conflicts as an outcome instead of an error.
pub async fn try_update_branch(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateBranch,
) -> Result<UpdateOutcome, Error> {
    let pull = super::get_pull_request(ctx, actor, input.pull.clone()).await?;
    let repo_id = pull.issue.repository;
    let (_repository, _user) = authorize_write(ctx, actor, RepoRef::Id(repo_id)).await?;
    if pull.is_cross_repository() {
        // The head branch is in another repository: this one has no right to move it (maintainer edits
        // are a later feature).
        return Err(Error::conflict(pull_codes::CROSS_REPOSITORY));
    }
    let mut v = Validation::new();
    if let Some(id) = input.expected_head.as_deref()
        && !(id.len() >= 40 && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        v.check("expected_head", Err(codes::INVALID));
    }
    v.finish()?;
    if pull.pull_state != PullState::Open {
        return Err(Error::conflict(pull_codes::NOT_OPEN));
    }
    for (branch, missing) in [
        (&pull.head_branch, pull_codes::HEAD_DELETED),
        (&pull.base_branch, pull_codes::BASE_MISSING),
    ] {
        match ctx
            .repos()
            .resolve_revision(
                repo_id.get(),
                &format!("refs/heads/{branch}"),
                library_deadline(GIT_TIMEOUT),
            )
            .await
        {
            Ok(_) => {}
            Err(GitError::RevisionNotFound) => return Err(Error::conflict(missing)),
            Err(e) => return Err(git_error(repo_id, "resolve a branch", e)),
        }
    }
    let head_ref = format!("refs/heads/{}", pull.head_branch);
    protect(ctx, actor, repo_id, &head_ref, RefChange::Update, None, &[]).await?;

    let committer = commit_identity(ctx, actor).await?;
    let message = format!("Merge branch '{}' into {}", pull.base_branch, pull.head_branch);
    let storage = crate::signing::signing_storage(ctx, actor).await;
    let updated = match storage
        .update_branch(
            repo_id.get(),
            git::UpdateBranch {
                base_branch: pull.base_branch.clone(),
                head_branch: pull.head_branch.clone(),
                method: input.method.to_git(),
                expected_head: input.expected_head.clone(),
                message,
                committer,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
    {
        Ok(updated) => updated,
        Err(WriteError::MergeConflicts { paths, total }) => {
            return Ok(UpdateOutcome::Conflicts {
                files: paths,
                total: total as u64,
            });
        }
        Err(error) => return Err(failure(repo_id, error)),
    };

    record_push(
        ctx,
        actor,
        repo_id,
        vec![cove_git::receive::RefUpdate {
            name: head_ref,
            old: Some(updated.old_head),
            new: Some(updated.commit),
        }],
    )
    .await;
    Ok(UpdateOutcome::Updated(UpdatedBranch {
        head: updated.commit.to_hex(),
        method: input.method,
        old_head: updated.old_head.to_hex(),
        base: updated.base.to_hex(),
    }))
}

pub(super) fn failure(repo: crate::RepoId, error: WriteError) -> Error {
    match error {
        WriteError::HeadChanged { .. } | WriteError::TipChanged { .. } => {
            Error::conflict(pull_codes::HEAD_CHANGED)
        }
        WriteError::HeadNotFound => Error::conflict(pull_codes::HEAD_DELETED),
        WriteError::BranchNotFound => Error::conflict(pull_codes::BASE_MISSING),
        WriteError::NothingToMerge => Error::conflict(pull_codes::UP_TO_DATE),
        WriteError::Unrelated => Error::conflict(pull_codes::UNRELATED),
        WriteError::RebaseNotPossible => Error::conflict(pull_codes::REBASE_NOT_POSSIBLE),
        WriteError::TooManyCommits => Error::conflict(pull_codes::TOO_MANY_COMMITS),
        WriteError::Git(e) => git_error(repo, "update a branch", e),
        WriteError::InvalidInput => Error::invalid("expected_head", codes::INVALID),
        other => {
            tracing::error!(repo = %repo, error = %other, "updating a branch failed");
            Error::Internal
        }
    }
}
