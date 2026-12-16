//! Fork maintenance (E05.16): bringing a branch of a fork up to date with its parent. Deleting, privatizing
//! or transferring a parent needs no code: the forks borrow from the pool, not from the parent (`fork.rs`).

use cove_git::{FastForward, GitError};
use cove_store::repos as store;
use serde::{Deserialize, Serialize};

use super::fork::{default_none, fork_codes};
use super::{GIT_TIMEOUT, RepoRef, rules};
use crate::actor::Actor;
use crate::code_write::{RefChange, protect, record_push};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};

/// Input of [`sync_fork`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SyncFork {
    /// The fork.
    pub repo: RepoRef,
    /// The branch to bring up to date; the fork's default branch when `None`.
    #[serde(default = "default_none")]
    pub branch: Option<String>,
}

/// What [`sync_fork`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    /// The branch had everything the parent's branch has.
    UpToDate,
    /// The branch moved to the parent's tip (or was created there).
    FastForwarded,
    /// Both have commits the other lacks; nothing changed.
    Diverged,
}

/// The result of [`sync_fork`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ForkSync {
    /// The fork's branch.
    pub branch: String,
    /// What happened.
    pub state: SyncState,
    /// The tip of the branch now.
    pub tip: String,
    /// The tip before; `None` when the branch was created.
    pub previous: Option<String>,
    /// The commits the branch gained.
    pub commits: u64,
    /// For [`SyncState::Diverged`]: the commits only the fork has.
    pub ahead: u64,
    /// For [`SyncState::Diverged`]: the commits only the parent has.
    pub behind: u64,
}

/// Brings a branch of a fork up to date with the same branch of its parent: a fast-forward, which also
/// creates a branch the fork lacks. A branch with commits of its own and the parent's news is reported as
/// [`SyncState::Diverged`] and left alone. Needs write access to the fork's code; the protection of the
/// branch applies. Records the change like a push.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_a_fork`,
/// `parent_gone` (deleted, or the actor may not read it), `branch_changed`; `Invalid` on `branch`
/// (`invalid`, `unknown` when the parent has no such branch); whatever the protection hook returns.
pub async fn sync_fork(ctx: &Ctx, actor: &Actor, input: SyncFork) -> Result<ForkSync, Error> {
    let (fork, _user) = crate::code_write::authorize_write(ctx, actor, input.repo.clone()).await?;
    let fork_id = fork.id;
    let row = store::get(ctx.store().reader(), fork_id)
        .await?
        .ok_or(Error::NotFound)?;
    if !row.is_fork {
        return Err(Error::conflict(fork_codes::NOT_A_FORK));
    }
    let Some(parent_id) = row.fork_parent_id else {
        return Err(Error::conflict(fork_codes::PARENT_GONE));
    };
    // The parent must be readable by the actor: nothing of a repository they may not see crosses over.
    if super::repository_for_git(ctx, actor, RepoRef::Id(parent_id), false)
        .await
        .is_err()
    {
        return Err(Error::conflict(fork_codes::PARENT_GONE));
    }
    let branch = input.branch.unwrap_or_else(|| row.default_branch.clone());
    let mut v = Validation::new();
    v.check("branch", rules::check_branch(&branch));
    v.finish()?;
    let full = format!("refs/heads/{branch}");
    let exists = match ctx
        .repos()
        .resolve_revision(fork_id.get(), &full, library_deadline(GIT_TIMEOUT))
        .await
    {
        Ok(_) => true,
        Err(GitError::RevisionNotFound) => false,
        Err(e) => return Err(crate::code::git_error(fork_id, "resolve a branch", e)),
    };
    let change = if exists {
        RefChange::Update
    } else {
        RefChange::Create
    };
    protect(ctx, actor, fork_id, &full, change, None, &[]).await?;

    let outcome = match ctx
        .repos()
        .fast_forward_from(
            fork_id.get(),
            parent_id.get(),
            &branch,
            library_deadline(GIT_TIMEOUT),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(GitError::NoSuchBranch) => return Err(Error::invalid("branch", codes::UNKNOWN)),
        Err(GitError::Reference(_)) => return Err(Error::conflict(fork_codes::BRANCH_CHANGED)),
        Err(e) => return Err(crate::code::git_error(fork_id, "synchronize a fork", e)),
    };
    Ok(match outcome {
        FastForward::UpToDate { tip } => ForkSync {
            branch,
            state: SyncState::UpToDate,
            tip: tip.to_hex(),
            previous: Some(tip.to_hex()),
            commits: 0,
            ahead: 0,
            behind: 0,
        },
        FastForward::Moved { old, new, commits } => {
            record_push(
                ctx,
                actor,
                fork_id,
                vec![cove_git::receive::RefUpdate {
                    name: full,
                    old,
                    new: Some(new),
                }],
            )
            .await;
            ForkSync {
                branch,
                state: SyncState::FastForwarded,
                tip: new.to_hex(),
                previous: old.map(|o| o.to_hex()),
                commits,
                ahead: 0,
                behind: 0,
            }
        }
        FastForward::Diverged { ahead, behind } => {
            let tip = ctx
                .repos()
                .resolve_revision(fork_id.get(), &full, library_deadline(GIT_TIMEOUT))
                .await
                .map_err(|e| crate::code::git_error(fork_id, "resolve a branch", e))?
                .commit
                .to_hex();
            ForkSync {
                branch,
                state: SyncState::Diverged,
                previous: Some(tip.clone()),
                tip,
                commits: 0,
                ahead,
                behind,
            }
        }
        _ => return Err(Error::Internal),
    })
}
