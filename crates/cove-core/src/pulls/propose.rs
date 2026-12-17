//! Propose a change to a repository you cannot write to (E11.32, edit-by-fork; docs/dev/pulls.md): the files
//! are committed to a new branch and a pull request opens for it.
//!
//! - **With write access** to the repository the branch is made in it, starting at the base branch.
//! - **Without** it, the actor's fork of the repository is used (made when they have none: the one-fork-per-owner
//!   rule of `fork_repository`), its base branch is brought up to date with the parent (`sync_fork`: a fork whose
//!   branch has commits of its own that the parent lacks is `fork_diverged`, nothing is changed) and the branch is
//!   made there; the pull request goes from the fork to the repository, with maintainer edits allowed.
//!
//! The file changes are the commit service's ([`FileOp`], with the expected blobs the caller read, so a file that
//! changed meanwhile is a [`ProposeOutcome::Conflicts`] and nothing is committed; the fork may have been made by
//! this call, which is kept). The branch is called `patch-<n>` (the first free `n`) unless named. The web editor
//! (M30) uses this when its user may not write.

use serde::Serialize;

use super::{PullRequest, codes as pull_codes};
use crate::actor::Actor;
use crate::code_write::{
    self, CommitFiles, CommitOutcome, FileOp, PathConflict, authorize_write, codes as write_codes,
};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::{self, ForkRepository, RepoRef, SyncFork, SyncState};

/// Codes of this module.
pub mod propose_codes {
    /// The branch of the fork has commits the parent lacks: bring them together first.
    pub const FORK_DIVERGED: &str = "fork_diverged";
}

/// Input of [`propose_change`].
#[derive(Clone, Debug)]
pub struct ProposeChange {
    /// The repository the change is for.
    pub repo: RepoRef,
    /// The branch the change is based on and merged into; the default branch when absent.
    pub branch: Option<String>,
    /// The name of the new branch; `patch-<n>` when absent.
    pub new_branch: Option<String>,
    /// The changes (the commit service's rules).
    pub files: Vec<FileOp>,
    /// The commit message.
    pub message: String,
    /// The title of the pull request; the first line of the message when absent.
    pub title: Option<String>,
    /// The body of the pull request.
    pub body: Option<String>,
}

/// What was proposed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Proposed {
    /// The pull request.
    pub pull_request: PullRequest,
    /// The new branch.
    pub branch: String,
    /// The commit.
    pub commit: String,
    /// `owner/name` of the fork the branch is in; `None` when it is in the repository itself.
    pub fork: Option<String>,
}

/// The outcome of [`propose_change`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub enum ProposeOutcome {
    /// The branch and the pull request exist.
    Proposed(Box<Proposed>),
    /// Some paths do not fit the files as they are: nothing was committed.
    Conflicts(Vec<PathConflict>),
}

/// Commits a change to a new branch (of the repository or of the actor's fork) and opens a pull request.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no user, or a repository the actor may not read);
/// whatever `fork_repository`, `sync_fork`, `commit_files` and `create_pull_request` refuse;
/// `Conflict` `fork_diverged`.
pub async fn propose_change(ctx: &Ctx, actor: &Actor, input: ProposeChange) -> Result<ProposeOutcome, Error> {
    let base = repos::repository_for_git(ctx, actor, input.repo.clone(), false).await?;
    let user = actor.user_id().ok_or(Error::Forbidden)?;
    let branch = input
        .branch
        .clone()
        .unwrap_or_else(|| base.default_branch.clone());
    let writer = authorize_write(ctx, actor, RepoRef::Id(base.id)).await.is_ok();

    let (head_repo, fork_name) = if writer {
        (base.id, None)
    } else {
        let existing = cove_store::forks::fork_of_owner(ctx.store().reader(), base.id, user).await?;
        let fork = match existing {
            Some(id) => repos::get_repository(ctx, actor, RepoRef::Id(id)).await?,
            None => {
                repos::fork_repository(
                    ctx,
                    actor,
                    ForkRepository {
                        repo: RepoRef::Id(base.id),
                        owner: None,
                        name: None,
                    },
                )
                .await?
            }
        };
        let synced = repos::sync_fork(
            ctx,
            actor,
            SyncFork {
                repo: RepoRef::Id(fork.id),
                branch: Some(branch.clone()),
            },
        )
        .await?;
        if synced.state == SyncState::Diverged {
            return Err(Error::conflict(propose_codes::FORK_DIVERGED));
        }
        (fork.id, Some(format!("{}/{}", fork.owner.name, fork.name)))
    };

    let message = input.message.clone();
    let names: Vec<String> = match &input.new_branch {
        Some(name) => vec![name.clone()],
        None => (1..30).map(|n| format!("patch-{n}")).collect(),
    };
    let explicit = input.new_branch.is_some();
    let mut done = None;
    for name in names {
        match code_write::commit_files(
            ctx,
            actor,
            CommitFiles {
                repo: RepoRef::Id(head_repo),
                branch: name.clone(),
                create_branch: true,
                start: Some(branch.clone()),
                expected_tip: None,
                files: input.files.clone(),
                message: message.clone(),
                signoff: false,
                allow_empty: false,
            },
        )
        .await
        {
            Ok(CommitOutcome::Committed(result)) => {
                done = Some((name, result.commit));
                break;
            }
            Ok(CommitOutcome::Conflicts(conflicts)) => return Ok(ProposeOutcome::Conflicts(conflicts)),
            Err(Error::Conflict { code }) if code == write_codes::BRANCH_EXISTS && !explicit => {}
            Err(error) => return Err(error),
        }
    }
    let Some((new_branch, commit)) = done else {
        return Err(Error::conflict(write_codes::BRANCH_EXISTS));
    };

    let subject = message.lines().next().unwrap_or_default().trim().to_owned();
    let pull_request = super::create_pull_request(
        ctx,
        actor,
        super::CreatePullRequest {
            repo: RepoRef::Id(base.id),
            head_repo: (head_repo != base.id).then_some(RepoRef::Id(head_repo)),
            head: new_branch.clone(),
            base: Some(branch),
            title: Some(
                input
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or(subject),
            ),
            body: input.body.clone(),
            draft: false,
        },
    )
    .await
    .map_err(|error| match error {
        Error::Conflict { code } if code == pull_codes::NO_CHANGES => {
            Error::conflict(write_codes::NOTHING_TO_COMMIT)
        }
        other => other,
    })?;
    Ok(ProposeOutcome::Proposed(Box::new(Proposed {
        pull_request,
        branch: new_branch,
        commit,
        fork: fork_name,
    })))
}
