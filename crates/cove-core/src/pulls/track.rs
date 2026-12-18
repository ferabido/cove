//! Following the branches of open pull requests (E11.1, E11.6).
//!
//! [`track_push`] is called by `git_receive::ReceiveHooks::record` after every change of references (a
//! push over HTTP or SSH, and the services that write: commits, branches, patches and, later, merges), with
//! the references that changed. It looks at the open pull requests of the repository whose head or base
//! branch is among them (one indexed query, at most [`MAX_PER_PUSH`] pull requests) and brings each
//! up to date with [`sync_one`]:
//!
//! 1. one library call looks at both branches, moves `refs/pull/<n>/head` to the head branch's tip and
//!    reports the merge base, whether the head is reachable from the base and whether the move was a force
//!    push (the tracked head is not an ancestor of the new one) and how many commits it added;
//! 2. one transaction stores the new tips, writes the timeline entry (`PullPushed`, `PullForcePushed`,
//!    `PullHeadDeleted`, `PullHeadRestored`), publishes [`Event::PullRequestHeadMoved`] and queues the
//!    mergeability job for the new pair of tips.
//!
//! Work that finds nothing changed writes nothing. A failure of one pull request is logged and does not
//! stop the others (the next push looks again: the steps are idempotent).

use cove_git::GitError;
use cove_git::pulls::{HeadSource, SyncPull};
use cove_store::ids::RepoId;
use cove_store::pulls::{self as store, NewPullEntry, PullRow, TrackedPull, Tracking};
use cove_store::repos as repo_store;

use super::{mergeability, review_anchor, reviews, state};
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::events::{Event, IssueChange, PullRequestHeadMoved, PushedRef};
use crate::issues::{self, IssueRef, kinds, policy};
use crate::repos::access;

/// The most pull requests one push brings up to date.
pub const MAX_PER_PUSH: u32 = 200;

/// Brings the open pull requests of `repo` that touch one of the changed `refs` up to date. Never fails:
/// problems are logged (the reference changed already).
pub(crate) async fn track_push(ctx: &Ctx, actor: &Actor, repo: RepoId, refs: &[PushedRef]) {
    let branches: Vec<String> = refs
        .iter()
        .filter_map(|r| r.name.strip_prefix("refs/heads/"))
        .map(str::to_owned)
        .collect();
    if branches.is_empty() {
        return;
    }
    let found = async {
        let Some(row) = repo_store::get(ctx.store().reader(), repo).await? else {
            return Ok(Vec::new());
        };
        if !row.pull_requests_enabled {
            return Ok(Vec::new());
        }
        store::open_touching(ctx.store().reader(), repo, &branches, MAX_PER_PUSH).await
    }
    .await;
    let pulls = match found {
        Ok(pulls) => pulls,
        Err(e) => {
            tracing::error!(repo = %repo, error = %e, "cannot look for pull requests after a push");
            return;
        }
    };
    let mut touched = Vec::new();
    for pull in pulls {
        match sync_one(ctx, actor, repo, &pull).await {
            Ok(true) => super::codeowners::auto_request(ctx, repo, pull.number).await,
            Ok(false) => {}
            Err(e) => {
                tracing::error!(repo = %repo, number = pull.number, error = %e, "cannot track a pull request");
            }
        }
        touched.push(pull.pull.issue_id);
    }
    // A pull request waiting to be merged (E11.28) is looked at again: its head or base moved.
    super::auto_merge_after_change(ctx, touched).await;
    // Pull requests of other repositories whose head branch lives here (E11.14).
    let from_here = store::open_with_head_in(ctx.store().reader(), repo, &branches, MAX_PER_PUSH).await;
    let from_here = match from_here {
        Ok(pulls) => pulls,
        Err(e) => {
            tracing::error!(repo = %repo, error = %e, "cannot look for pull requests from a repository after a push");
            return;
        }
    };
    for pull in from_here {
        let base = pull.pull.repository_id;
        match repo_store::get(ctx.store().reader(), base).await {
            Ok(Some(row)) if row.pull_requests_enabled => {}
            _ => continue,
        }
        if let Err(e) = sync_one(ctx, actor, base, &pull).await {
            tracing::error!(repo = %base, number = pull.number, error = %e, "cannot track a pull request from a fork");
        }
    }
}

/// The tip of the head branch of `pull`, read from where the branch lives; for a head in another repository
/// the objects are brought into the base repository `base` first. `None`: the branch does not exist (or
/// the head repository is not there any more and the pull request is frozen at its last head, which is
/// then returned instead).
pub(crate) async fn head_tip(ctx: &Ctx, base: RepoId, pull: &PullRow) -> Result<HeadSource, Error> {
    if pull.is_agit() {
        // No branch: the head is what the AGit push stored.
        return Ok(HeadSource::Imported(Some(pull.head_commit.clone())));
    }
    match (&pull.head_repository_label, pull.head_repository_id) {
        (None, _) => Ok(HeadSource::Branch),
        (Some(_), None) => Ok(HeadSource::Imported(Some(pull.head_commit.clone()))),
        (Some(_), Some(head_repo)) => {
            match ctx
                .repos()
                .import_branch(
                    base.get(),
                    head_repo.get(),
                    &pull.head_branch,
                    library_deadline(GIT_TIMEOUT),
                )
                .await
            {
                Ok(tip) => Ok(HeadSource::Imported(tip.map(|t| t.to_hex()))),
                // The directory of the head repository is gone: as if it were deleted.
                Err(GitError::NotFound) => Ok(HeadSource::Imported(Some(pull.head_commit.clone()))),
                Err(e) => Err(git_error(base, "bring in the head of a pull request", e)),
            }
        }
    }
}

/// Looks at the branches of one pull request and stores what changed. Returns whether anything did.
pub(crate) async fn sync_one(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    tracked: &TrackedPull,
) -> Result<bool, Error> {
    sync_one_with(ctx, actor, repo, tracked, None).await
}

/// [`sync_one`] with the head tip given (an AGit push moved it: there is no branch to read it from).
pub(crate) async fn sync_one_with(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    tracked: &TrackedPull,
    head_given: Option<String>,
) -> Result<bool, Error> {
    let pull = &tracked.pull;
    let head_source = match head_given {
        Some(tip) => HeadSource::Imported(Some(tip)),
        None => head_tip(ctx, repo, pull).await?,
    };
    let found = ctx
        .repos()
        .sync_pull(
            repo.get(),
            SyncPull {
                number: tracked.number,
                head_branch: pull.head_branch.clone(),
                head_source,
                base_branch: pull.base_branch.clone(),
                tracked_head: pull.head_commit.clone(),
                tracked_base: pull.base_commit.clone(),
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "track a pull request", e))?;

    let head_now = found.head.map(|id| id.to_hex());
    let base_now = found.base.map(|id| id.to_hex());
    let head_deleted = head_now.is_none();
    let head = head_now.clone().unwrap_or_else(|| pull.head_commit.clone());
    let base = base_now.clone().unwrap_or_else(|| pull.base_commit.clone());
    let merge_base = if head_now.is_some() && base_now.is_some() {
        found.merge_base.map(|id| id.to_hex())
    } else {
        pull.merge_base.clone()
    };
    let head_moved = head_now.as_deref().is_some_and(|h| h != pull.head_commit);
    let base_moved = base_now.as_deref().is_some_and(|b| b != pull.base_commit);
    if !head_moved && !base_moved && head_deleted == pull.head_deleted && merge_base == pull.merge_base {
        return Ok(false);
    }

    // Inline comments follow the head (and the merge base, for the old side): the moves are computed before
    // the transaction (git work) and stored in it.
    let anchors_moved = head_moved || merge_base != pull.merge_base;
    let plan = if anchors_moved
        && !head_deleted
        && !found.head_in_base
        && cove_store::reviews::has_active_threads(ctx.store().reader(), pull.issue_id).await?
    {
        review_anchor::plan(ctx, repo, pull.issue_id, &head, merge_base.as_deref()).await
    } else {
        Vec::new()
    };
    let mut uow = ctx.write(actor).await?;
    // The row as it is now: another look may have been faster.
    let Some(fresh) = store::get(uow.tx(), pull.issue_id).await? else {
        return Ok(false);
    };
    if fresh.head_commit != pull.head_commit
        || fresh.base_commit != pull.base_commit
        || fresh.head_deleted != pull.head_deleted
    {
        return Ok(false);
    }
    let now = uow.now();
    store::set_tracking(
        uow.tx(),
        pull.issue_id,
        &Tracking {
            head_commit: &head,
            base_commit: &base,
            merge_base: merge_base.as_deref(),
            head_deleted,
        },
        now,
    )
    .await?;
    let by = actor.user_id();
    let issue_id = pull.issue_id;
    if anchors_moved || head_moved {
        reviews::on_tracked(
            &mut uow,
            IssueChange::new(repo, pull.issue_id, tracked.number),
            &plan,
            head_moved.then_some(head.as_str()),
        )
        .await?;
    }
    fn entry<'a>(
        issue_id: cove_store::ids::IssueId,
        by: Option<cove_store::ids::UserId>,
        now: cove_store::Timestamp,
        kind: &'a str,
        old: Option<&'a str>,
        new: Option<&'a str>,
        count: Option<i64>,
    ) -> NewPullEntry<'a> {
        NewPullEntry {
            issue_id,
            kind,
            actor_id: by,
            old_value: old,
            new_value: new,
            commit_count: count,
            now,
        }
    }
    if head_deleted && !pull.head_deleted {
        store::insert_entry(
            uow.tx(),
            &entry(
                issue_id,
                by,
                now,
                kinds::PULL_HEAD_DELETED,
                Some(&pull.head_branch),
                None,
                None,
            ),
        )
        .await?;
    }
    if !head_deleted && pull.head_deleted {
        store::insert_entry(
            uow.tx(),
            &entry(
                issue_id,
                by,
                now,
                kinds::PULL_HEAD_RESTORED,
                None,
                Some(&pull.head_branch),
                None,
            ),
        )
        .await?;
    }
    if head_moved {
        let (kind, count) = if found.force_pushed {
            (kinds::PULL_FORCE_PUSHED, None)
        } else {
            (
                kinds::PULL_PUSHED,
                Some(i64::try_from(found.new_commits).unwrap_or(i64::MAX)),
            )
        };
        store::insert_entry(
            uow.tx(),
            &entry(
                issue_id,
                by,
                now,
                kind,
                Some(&pull.head_commit),
                Some(&head),
                count,
            ),
        )
        .await?;
        uow.publish(Event::PullRequestHeadMoved(PullRequestHeadMoved::new(
            IssueChange::new(repo, pull.issue_id, tracked.number),
            pull.head_commit.clone(),
            head.clone(),
            found.force_pushed,
            found.new_commits,
        )));
    }
    // A manual merge: the head became reachable from the base (a `git merge` pushed to the base branch, a
    // fast-forward, or the base branch moved onto the head). The pull request is merged by the pusher, with
    // the oldest commit of the base's first-parent history that contains the head.
    let merged_by_push = !head_deleted && found.head_in_base;
    if merged_by_push {
        let commit = found
            .merged_in
            .map(|id| id.to_hex())
            .unwrap_or_else(|| base.clone());
        state::record_merged(
            &mut uow,
            pull.issue_id,
            IssueChange::new(repo, pull.issue_id, tracked.number),
            by,
            &commit,
            "manual",
        )
        .await?;
    } else if !head_deleted && (head_moved || base_moved || pull.head_deleted) {
        uow.enqueue(&mergeability::job(repo, &base, &head)).await?;
    }
    uow.commit().await?;
    if merged_by_push {
        close_linked_after_manual_merge(ctx, actor, repo, tracked.number, &pull.base_branch).await;
    }
    Ok(true)
}

/// Looks at the branches of a pull request again and stores what changed, also when it is closed
/// (`refs/pull/<n>/head` follows the head). For the services that reopen a pull request or move its
/// branches, and to repair a pull request whose tracking failed. Needs write access to the pull requests
/// unit. Returns whether anything changed.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`;
/// `DeadlineExceeded`.
pub async fn sync_pull_request(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<bool, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = issues::read_issue(ctx, &mut resolver, &pull).await?;
    if kind != issues::IssueKind::PullRequest {
        return Err(Error::NotFound);
    }
    policy::organize(actor, &granted, kind.unit())?;
    let Some(pull_row) = store::get(ctx.store().reader(), row.id).await? else {
        return Err(Error::Internal);
    };
    sync_one(
        ctx,
        actor,
        row.repository_id,
        &TrackedPull {
            pull: pull_row,
            number: row.number,
        },
    )
    .await
}

/// Closes the issues the title and body of a pull request that was found merged name (a merge into the
/// default branch only; the pusher's permissions decide). Problems are logged.
async fn close_linked_after_manual_merge(ctx: &Ctx, actor: &Actor, repo: RepoId, number: i64, base: &str) {
    let default_branch = match repo_store::get(ctx.store().reader(), repo).await {
        Ok(Some(row)) => row.default_branch,
        _ => return,
    };
    if default_branch != base {
        return;
    }
    let Ok(pull) =
        super::get_pull_request(ctx, actor, IssueRef::new(crate::repos::RepoRef::Id(repo), number)).await
    else {
        return;
    };
    state::close_linked(ctx, actor, repo, &[&pull.issue.title, &pull.issue.body]).await;
}
