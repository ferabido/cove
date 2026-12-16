//! Close, reopen, merged state and closing of linked issues (E11.5).
//!
//! # Rules
//!
//! - [`close_pull_request`]: `issues::close_issue` on a pull request (its author or a writer of the unit).
//!   A merged pull request cannot be closed (`Conflict merged`); closing a closed one changes nothing.
//! - [`reopen_pull_request`] is refused (`Conflict`) when the pull request is **merged** (`merged`), its
//!   **head branch is gone** (`head_deleted`), its **base branch is gone** (`base_missing`), its head is
//!   already **reachable from the base** (`head_in_base`: there is nothing left to propose), or another
//!   **open pull request has the same head and base** (`pull_request_exists`). Otherwise it is reopened
//!   and tracking looks at the branches once, so a head that moved while it was closed is recorded (a
//!   push or force push entry) and the mergeability job runs.
//! - **Merged** is closed plus the merge facts (`merged_at`, `merged_by`, `merge_commit`), written by
//!   [`record_merged`] in the transaction of the merge service ([`super::merge_pull_request`]) or of the
//!   tracking that found a **manual merge**: after a push to the base branch an open pull request whose
//!   head became reachable from the base is marked merged with the oldest commit of the base's
//!   first-parent history that contains the head (a merge commit, or the head itself after a fast-forward),
//!   by the pusher, with the style `manual`.
//! - **Closing linked issues**: a merge into the **default branch** closes the issues named with a closing
//!   keyword (`fixes #12`, E10.8's parser) in the title and body of the pull request and, for a squash, in
//!   the squashed commit messages (the other styles bring their commits to the default branch, where the
//!   commit job of E10.8 reads them). The **merger's permissions decide** (`close_issue` as the merger: an
//!   issue they cannot close stays open, silently). Pull requests are never closed this way.
//! - **Retarget**: when a merge deletes the head branch, the other open pull requests that have that branch as
//!   their **base** get the merged pull request's base as their new base (`PullBaseChanged`), as GitHub
//!   does; one that cannot be moved (it would duplicate an open pair, or its head is the new base) stays.
//!   A base branch deleted any other way leaves its pull requests open (mergeability `checking` until
//!   they get a new base through `update_pull_request`; merging says `base_missing`).

use cove_git::GitError;
use cove_store::ids::{IssueId, RepoId, UserId};
use cove_store::issues::{self as issue_store, IssueState as StoredState};
use cove_store::pulls::{self as store, NewPullEntry};

use super::{PullRequest, PullState, codes as pull_codes};
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::events::{Event, IssueChange, PullRequestMerged};
use crate::issues::{
    self, IssueKind, IssueRef, IssueState, KeywordAction, StateReason, kinds, parse_commit_message,
};
use crate::repos::RepoRef;
use crate::uow::UnitOfWork;

/// Closes a pull request without merging it.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `merged`.
/// Publishes [`Event::IssueClosed`] when it was open.
pub async fn close_pull_request(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<PullRequest, Error> {
    let current = super::get_pull_request(ctx, actor, pull.clone()).await?;
    if current.pull_state == PullState::Merged {
        return Err(Error::conflict(pull_codes::MERGED));
    }
    issues::close_issue(ctx, actor, pull.clone(), StateReason::Completed).await?;
    super::get_pull_request(ctx, actor, pull).await
}

/// Reopens a closed pull request (rules in the module documentation).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `merged`,
/// `head_deleted`, `base_missing`, `head_in_base`, `pull_request_exists`. Publishes
/// [`Event::IssueReopened`] when it was closed.
pub async fn reopen_pull_request(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<PullRequest, Error> {
    let current = super::get_pull_request(ctx, actor, pull.clone()).await?;
    match current.pull_state {
        PullState::Open => return Ok(current),
        PullState::Merged => return Err(Error::conflict(pull_codes::MERGED)),
        PullState::Closed => {}
    }
    let repo = current.issue.repository;
    // Closed pull requests are not tracked, so the stored flags may be old: look at the repository.
    let tip_of = |branch: String| async move {
        match ctx
            .repos()
            .resolve_revision(
                repo.get(),
                &format!("refs/heads/{branch}"),
                library_deadline(GIT_TIMEOUT),
            )
            .await
        {
            Ok(rev) => Ok(Some(rev.commit.to_hex())),
            Err(GitError::RevisionNotFound) => Ok(None),
            Err(e) => Err(git_error(repo, "resolve a branch", e)),
        }
    };
    let pull_row = store::get(ctx.store().reader(), current.issue.id)
        .await?
        .ok_or(Error::Internal)?;
    let head = match super::track::head_tip(ctx, repo, &pull_row).await? {
        cove_git::pulls::HeadSource::Branch => tip_of(current.head_branch.clone()).await?,
        cove_git::pulls::HeadSource::Imported(tip) => tip,
    };
    let Some(head) = head else {
        return Err(Error::conflict(pull_codes::HEAD_DELETED));
    };
    let Some(base) = tip_of(current.base_branch.clone()).await? else {
        return Err(Error::conflict(pull_codes::BASE_MISSING));
    };
    if ctx
        .repos()
        .is_ancestor_of(repo.get(), &head, &base, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(repo, "compare branches", e))?
    {
        return Err(Error::conflict(pull_codes::HEAD_IN_BASE));
    }
    if store::find_open_pair(
        ctx.store().reader(),
        repo,
        pull_row.head_repository_id,
        &current.head_branch,
        &current.base_branch,
    )
    .await?
    .is_some()
    {
        return Err(Error::conflict(pull_codes::PULL_REQUEST_EXISTS));
    }
    issues::reopen_issue(ctx, actor, pull.clone()).await?;
    // Look at the branches once: a head that moved while it was closed is recorded now.
    if let Some(row) = store::get(ctx.store().reader(), current.issue.id).await? {
        let tracked = store::TrackedPull {
            pull: row,
            number: current.issue.number,
        };
        if let Err(e) = super::track::sync_one(ctx, actor, repo, &tracked).await {
            tracing::error!(repo = %repo, number = current.issue.number, error = %e, "cannot track a reopened pull request");
        }
    }
    super::get_pull_request(ctx, actor, pull).await
}

/// Marks a pull request merged inside the transaction of `uow`: closes the issue (reason `completed`),
/// stores the merge facts, adds the `PullMerged` entry and publishes [`Event::PullRequestMerged`].
pub(crate) async fn record_merged(
    uow: &mut UnitOfWork,
    issue: IssueId,
    change: IssueChange,
    by: Option<UserId>,
    commit: &str,
    style: &str,
) -> Result<(), Error> {
    let now = uow.now();
    issue_store::set_state(
        uow.tx(),
        issue,
        StoredState::Closed {
            by,
            reason: "completed",
        },
        now,
    )
    .await?;
    store::set_merged(uow.tx(), issue, by, Some(commit), now).await?;
    store::insert_entry(
        uow.tx(),
        &NewPullEntry {
            issue_id: issue,
            kind: kinds::PULL_MERGED,
            actor_id: by,
            old_value: Some(style),
            new_value: Some(commit),
            commit_count: None,
            now,
        },
    )
    .await?;
    uow.publish(Event::PullRequestMerged(PullRequestMerged::new(
        change,
        commit.to_owned(),
        style.to_owned(),
    )));
    Ok(())
}

/// Records that a merge overrode protection blockers: a timeline entry with their codes.
pub(crate) async fn record_override(
    uow: &mut UnitOfWork,
    issue: IssueId,
    by: Option<UserId>,
    blockers: &[String],
) -> Result<(), Error> {
    let now = uow.now();
    store::insert_entry(
        uow.tx(),
        &NewPullEntry {
            issue_id: issue,
            kind: kinds::PULL_MERGE_OVERRIDDEN,
            actor_id: by,
            old_value: None,
            new_value: Some(&blockers.join(",")),
            commit_count: None,
            now,
        },
    )
    .await?;
    Ok(())
}

/// Closes the issues of the repository `repo` that `texts` name with a closing keyword, as `actor` (their
/// permissions decide; what they may not close stays open). Pull requests, issues that are closed, and
/// issues the actor cannot read are skipped. Returns the numbers of the issues closed now.
pub(crate) async fn close_linked(ctx: &Ctx, actor: &Actor, repo: RepoId, texts: &[&str]) -> Vec<i64> {
    let mut closed: Vec<(RepoId, i64)> = Vec::new();
    let mut seen: Vec<(Option<(String, String)>, i64)> = Vec::new();
    for text in texts {
        for mention in parse_commit_message(text) {
            if mention.action != Some(KeywordAction::Close) {
                continue;
            }
            let key = (mention.repo.clone(), mention.number);
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let target_repo = match &mention.repo {
                None => RepoRef::Id(repo),
                Some((owner, name)) => RepoRef::name(owner.clone(), name.clone()),
            };
            let target = IssueRef::new(target_repo, mention.number);
            let issue = match issues::get_issue(ctx, actor, target).await {
                Ok(issue) => issue,
                Err(e) => {
                    tracing::debug!(%repo, number = mention.number, error = %e, "closing skipped: cannot read the issue");
                    continue;
                }
            };
            if issue.kind != IssueKind::Issue || issue.state != IssueState::Open {
                continue;
            }
            let acting = IssueRef::new(RepoRef::Id(issue.repository), issue.number);
            match issues::close_issue(ctx, actor, acting, StateReason::Completed).await {
                Ok(_) => closed.push((issue.repository, issue.number)),
                Err(e) => {
                    tracing::debug!(%repo, number = issue.number, error = %e, "closing skipped: the merger may not close the issue")
                }
            }
        }
    }
    closed.into_iter().map(|(_, number)| number).collect()
}
