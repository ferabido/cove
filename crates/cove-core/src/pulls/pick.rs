//! Revert and cherry-pick (E11.31; docs/dev/pulls.md): a commit, or a merged pull request, is applied (or
//! undone) on the tip of a target branch and the result becomes a **new branch** with one commit, by default
//! with a pull request for it.
//!
//! The change is built in memory (`cove_git::write::pick_commit`); a pick that conflicts makes nothing and is
//! the [`PickOutcome::Conflicts`] outcome with the files (resolve it by hand: check the branch out and use
//! git, the in-browser resolution is for pull requests, see `resolve_conflicts`). The actor needs write
//! access to the repository (the new branch is protected like any new branch). A merge commit needs the
//! `mainline` (the parent the changes are measured against); for a merged pull request it is chosen: 1 for
//! a merge commit, none for a squash or rebase result.
//!
//! The default branch name is `revert-<7 hex>-<target>` or `cherry-pick-<7 hex>-<target>` and gets a number
//! when taken; a name given by the caller that is taken is `branch_exists`. The pull request, when asked for
//! (the default), goes from the new branch to the target; failing to open it (for instance because pull
//! requests are off) leaves the branch and reports no pull request.

use cove_git::write::{self as git, WriteError};
use serde::{Deserialize, Serialize};

use super::{PullRequest, PullState, codes as pull_codes};
use crate::actor::Actor;
use crate::code::{self, GIT_TIMEOUT, GetCommit, git_error};
use crate::code_write::{
    RefChange, authorize_write, codes as write_codes, commit_identity, protect, record_push,
};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::issues::IssueRef;
use crate::repos::RepoRef;

/// What to do with the commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickKind {
    /// Apply the commit's changes on the target branch.
    CherryPick,
    /// Undo the commit's changes on the target branch.
    Revert,
}

/// Input of [`pick_commit`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PickCommit {
    /// The repository.
    pub repo: RepoRef,
    /// The commit (id or revision).
    pub commit: String,
    /// What to do.
    pub kind: PickKind,
    /// The target branch; the default branch when absent.
    #[serde(default)]
    pub onto: Option<String>,
    /// The name of the new branch; derived when absent.
    #[serde(default)]
    pub new_branch: Option<String>,
    /// For a merge commit: the parent (from 1) the changes are measured against.
    #[serde(default)]
    pub mainline: Option<u32>,
    /// Open a pull request for the new branch (default true).
    #[serde(default = "yes")]
    pub open_pull_request: bool,
    /// The title of the pull request and the first line of the commit; derived when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// The body of the pull request.
    #[serde(default)]
    pub body: Option<String>,
}

fn yes() -> bool {
    true
}

/// The new branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PickedBranch {
    /// The new branch.
    pub branch: String,
    /// The target branch it is based on.
    pub onto: String,
    /// The new commit.
    pub commit: String,
    /// The commit that was picked.
    pub picked: String,
    /// The pull request, when one was asked for and could be opened.
    pub pull_request: Option<PullRequest>,
}

/// What [`pick_commit`] did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub enum PickOutcome {
    /// The branch was made.
    Picked(Box<PickedBranch>),
    /// The change conflicts with the target branch: nothing was made.
    Conflicts {
        /// The conflicting files (at most 1,000).
        files: Vec<String>,
        /// How many files conflict.
        total: u64,
    },
}

fn short(id: &str) -> &str {
    &id[..id.len().min(7)]
}

/// Cherry-picks or reverts a commit onto a branch as a new branch (and pull request).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`,
/// `branch_exists`, `nothing_to_commit` (the target has the change or never had it), `branch_changed`;
/// `Invalid` on `commit` (`required`, `unknown`), `onto` (`unknown`), `new_branch` (`invalid`),
/// `mainline` (`invalid`: a merge commit needs one in range, any other commit none; a root commit cannot be
/// picked); whatever the protection hook returns.
pub async fn pick_commit(ctx: &Ctx, actor: &Actor, input: PickCommit) -> Result<PickOutcome, Error> {
    let (repository, _user) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let repo_id = repository.id;
    let mut v = Validation::new();
    if input.commit.trim().is_empty() {
        v.check("commit", Err(codes::REQUIRED));
    }
    if let Some(name) = &input.new_branch
        && (name.is_empty() || name.len() > 255 || name.contains(char::is_whitespace))
    {
        v.check("new_branch", Err(codes::INVALID));
    }
    v.finish()?;
    let onto = input
        .onto
        .clone()
        .unwrap_or_else(|| repository.default_branch.clone());
    let details = code::get_commit(
        ctx,
        actor,
        GetCommit {
            repo: RepoRef::Id(repo_id),
            rev: Some(input.commit.trim().to_owned()),
            containing: false,
        },
    )
    .await
    .map_err(|e| match e {
        Error::Invalid { .. } => Error::invalid("commit", codes::UNKNOWN),
        e => e,
    })?;
    let commit_id = details.commit.id.clone();
    let summary = details.commit.summary.clone();
    let message = details.commit.message.clone().unwrap_or_else(|| summary.clone());
    let committer = commit_identity(ctx, actor).await?;

    let title = input.title.clone().filter(|t| !t.trim().is_empty());
    let subject = match input.kind {
        PickKind::Revert => title.clone().unwrap_or_else(|| format!("Revert \"{summary}\"")),
        PickKind::CherryPick => title.clone().unwrap_or_else(|| summary.clone()),
    };
    let commit_message = match input.kind {
        PickKind::Revert => format!("{subject}\n\nThis reverts commit {commit_id}."),
        PickKind::CherryPick => {
            let rest = message.strip_prefix(&summary).unwrap_or("").trim();
            if rest.is_empty() {
                format!("{subject}\n\n(cherry picked from commit {commit_id})")
            } else {
                format!("{subject}\n\n{rest}\n\n(cherry picked from commit {commit_id})")
            }
        }
    };
    let prefix = match input.kind {
        PickKind::Revert => "revert",
        PickKind::CherryPick => "cherry-pick",
    };
    let base_name = format!("{prefix}-{}-{onto}", short(&commit_id));
    let (names, explicit): (Vec<String>, bool) = match &input.new_branch {
        Some(name) => (vec![name.clone()], true),
        None => (
            std::iter::once(base_name.clone())
                .chain((2..10).map(|n| format!("{base_name}-{n}")))
                .collect(),
            false,
        ),
    };

    let mut done = None;
    for name in &names {
        let reference = format!("refs/heads/{name}");
        protect(ctx, actor, repo_id, &reference, RefChange::Create, None, &[]).await?;
        let request = git::PickCommit {
            commit: commit_id.clone(),
            kind: match input.kind {
                PickKind::CherryPick => git::PickKind::CherryPick,
                PickKind::Revert => git::PickKind::Revert,
            },
            mainline: input.mainline.map(|m| m as usize),
            onto_branch: onto.clone(),
            expected_onto: None,
            new_branch: name.clone(),
            message: commit_message.clone(),
            committer: committer.clone(),
        };
        match ctx
            .repos()
            .pick_commit(repo_id.get(), request, library_deadline(GIT_TIMEOUT))
            .await
        {
            Ok(picked) => {
                done = Some((name.clone(), picked));
                break;
            }
            Err(WriteError::BranchExists) if !explicit => {}
            Err(WriteError::MergeConflicts { paths, total }) => {
                return Ok(PickOutcome::Conflicts {
                    files: paths,
                    total: total as u64,
                });
            }
            Err(error) => return Err(failure(repo_id, error)),
        }
    }
    let Some((branch, picked)) = done else {
        return Err(Error::conflict(write_codes::BRANCH_EXISTS));
    };
    record_push(
        ctx,
        actor,
        repo_id,
        vec![cove_git::receive::RefUpdate {
            name: format!("refs/heads/{branch}"),
            old: None,
            new: Some(picked.commit),
        }],
    )
    .await;

    let pull_request = if input.open_pull_request {
        let body = input.body.clone().unwrap_or_else(|| match input.kind {
            PickKind::Revert => format!("Reverts {}.", short(&commit_id)),
            PickKind::CherryPick => format!("Cherry-picks {}.", short(&commit_id)),
        });
        match super::create_pull_request(
            ctx,
            actor,
            super::CreatePullRequest {
                repo: RepoRef::Id(repo_id),
                head_repo: None,
                head: branch.clone(),
                base: Some(onto.clone()),
                title: Some(subject.clone()),
                body: Some(body),
                draft: false,
            },
        )
        .await
        {
            Ok(pull) => Some(pull),
            Err(error) => {
                tracing::warn!(repo = %repo_id, %error, "cannot open the pull request of a pick");
                None
            }
        }
    } else {
        None
    };
    Ok(PickOutcome::Picked(Box::new(PickedBranch {
        branch,
        onto,
        commit: picked.commit.to_hex(),
        picked: picked.picked.to_hex(),
        pull_request,
    })))
}

/// Input of [`revert_pull_request`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RevertPullRequest {
    /// The merged pull request.
    pub pull: IssueRef,
    /// The target branch; the pull request's base branch when absent.
    #[serde(default)]
    pub onto: Option<String>,
    /// The name of the new branch; derived when absent.
    #[serde(default)]
    pub new_branch: Option<String>,
}

/// Reverts a merged pull request: its merge commit is undone on the target branch (a merge commit against
/// its first parent), as a new branch and a pull request that says what it reverts.
///
/// Errors: as [`pick_commit`]; `Conflict` `not_merged` when the pull request is not merged.
pub async fn revert_pull_request(
    ctx: &Ctx,
    actor: &Actor,
    input: RevertPullRequest,
) -> Result<PickOutcome, Error> {
    let pull = super::get_pull_request(ctx, actor, input.pull.clone()).await?;
    let (PullState::Merged, Some(commit)) = (pull.pull_state, pull.merge_commit.clone()) else {
        return Err(Error::conflict(pull_codes::NOT_MERGED));
    };
    let repo = RepoRef::Id(pull.issue.repository);
    let details = code::get_commit(
        ctx,
        actor,
        GetCommit {
            repo: repo.clone(),
            rev: Some(commit.clone()),
            containing: false,
        },
    )
    .await?;
    let mainline = (details.commit.parents.len() > 1).then_some(1);
    pick_commit(
        ctx,
        actor,
        PickCommit {
            repo,
            commit,
            kind: PickKind::Revert,
            onto: Some(input.onto.unwrap_or_else(|| pull.base_branch.clone())),
            new_branch: input.new_branch,
            mainline,
            open_pull_request: true,
            title: Some(format!("Revert \"{}\"", pull.issue.title)),
            body: Some(format!("Reverts #{}.", pull.issue.number)),
        },
    )
    .await
}

fn failure(repo: crate::RepoId, error: WriteError) -> Error {
    match error {
        WriteError::BranchNotFound => Error::invalid("onto", codes::UNKNOWN),
        WriteError::StartNotFound => Error::invalid("commit", codes::UNKNOWN),
        WriteError::InvalidInput => Error::invalid("mainline", codes::INVALID),
        WriteError::InvalidName => Error::invalid("new_branch", codes::INVALID),
        WriteError::NothingToCommit => Error::conflict(write_codes::NOTHING_TO_COMMIT),
        WriteError::TipChanged { .. } => Error::conflict(write_codes::BRANCH_CHANGED),
        WriteError::BranchExists => Error::conflict(write_codes::BRANCH_EXISTS),
        WriteError::Git(e) => git_error(repo, "pick a commit", e),
        other => {
            tracing::error!(repo = %repo, error = %other, "a pick failed");
            Error::Internal
        }
    }
}
