//! Auto-merge (E11.28; docs/dev/pulls.md): a pull request that is merged as soon as every requirement is
//! met.
//!
//! [`schedule_auto_merge`] stores the wish (style, message, whether the head branch goes, whether a push
//! to the head keeps it) for an open pull request; whoever may merge it may schedule it, and the merge is
//! made later **with the permissions of the user who scheduled it**. When nothing stands in the way already
//! the merge happens at once ([`AutoMergeOutcome::Merged`]).
//!
//! # When it is tried again
//!
//! Each of these looks at the schedules it concerns (best effort: a failure is logged, the change that
//! caused it stands):
//!
//! - a commit status is reported for the head commit ([`crate::statuses::create_commit_status`]);
//! - a review is submitted or dismissed, or a review is requested;
//! - the head or base branch of the pull request moves (every push and every service that moves a branch).
//!
//! A new push to the head branch **cancels** the schedule unless it was made with `keep_on_push`: the
//! approvals and checks the user waited for were about the earlier head. A pull request that is closed,
//! merged, or whose head branch is gone loses its schedule too. A draft, a blocker of the protection
//! rules (approvals, checks, changes requested, up-to-date) or a base that moved while the merge was
//! built keeps it; `last_blocker` says what the last attempt found. A merge that conflicts cancels it.

use cove_store::ids::{IssueId, RepoId};
use cove_store::pull_auto_merge::{self as store, AutoMergeRow, NewAutoMerge};
use cove_store::pulls as pull_store;
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use super::{
    MergeOutcome, MergePullRequest, MergeResult, MergeStyle, PullState, blockers, codes as pull_codes,
    get_merge_settings, merge_pull_request,
};
use crate::actor::{Actor, UserActor};
use crate::code_write::authorize_write;
use crate::ctx::Ctx;
use crate::error::{Error, Validation};
use crate::issues::IssueRef;
use crate::repos::RepoRef;

/// Input of [`schedule_auto_merge`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ScheduleAutoMerge {
    /// The pull request.
    pub pull: IssueRef,
    /// The merge style; default: the repository's default style at the time of the merge.
    #[serde(default)]
    pub style: Option<MergeStyle>,
    /// Replaces the subject line of the merge or squash commit.
    #[serde(default)]
    pub title: Option<String>,
    /// Replaces the body of the merge or squash commit.
    #[serde(default)]
    pub message: Option<String>,
    /// Delete the head branch with the merge.
    #[serde(default)]
    pub delete_branch: bool,
    /// A push to the head branch does not cancel the schedule.
    #[serde(default)]
    pub keep_on_push: bool,
}

/// A schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct AutoMerge {
    /// The number of the pull request.
    pub number: i64,
    /// Who scheduled it (the merge uses their permissions); `None` once the account is gone.
    pub scheduled_by: Option<String>,
    /// The style; `None`: the repository's default.
    pub style: Option<MergeStyle>,
    /// The subject line of the merge commit, if set.
    pub title: Option<String>,
    /// The body of the merge commit, if set.
    pub message: Option<String>,
    /// The head branch is deleted with the merge.
    pub delete_branch: bool,
    /// A push to the head branch keeps the schedule.
    pub keep_on_push: bool,
    /// The head the schedule was made for.
    pub head_commit: String,
    /// When it was scheduled.
    pub created_at: cove_store::Timestamp,
    /// The code of the blocker the last attempt found (`approvals_required`, `status_pending`, `draft`, ...).
    pub blocker: Option<String>,
    /// When the last attempt was.
    pub last_attempt: Option<cove_store::Timestamp>,
}

/// What [`schedule_auto_merge`] did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AutoMergeOutcome {
    /// Something stands in the way: the pull request is merged when it is gone.
    Scheduled(Box<AutoMerge>),
    /// Nothing stood in the way: it was merged at once.
    Merged(Box<MergeResult>),
}

pub(super) async fn view(ctx: &Ctx, number: i64, row: AutoMergeRow) -> Result<AutoMerge, Error> {
    let scheduled_by = user_store::get(ctx.store().reader(), row.scheduled_by)
        .await?
        .map(|u| u.name);
    Ok(AutoMerge {
        number,
        scheduled_by,
        style: row.style.as_deref().and_then(MergeStyle::parse),
        title: row.title,
        message: row.message,
        delete_branch: row.delete_branch,
        keep_on_push: row.keep_on_push,
        head_commit: row.head_commit,
        created_at: row.created_at,
        blocker: row.last_blocker,
        last_attempt: row.last_attempt,
    })
}

/// Schedules the merge of an open pull request (rules in the module documentation). Replaces an earlier
/// schedule of the pull request. Needs what a merge needs: write access to the code and read access to the
/// pull requests unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_open`,
/// `style_not_allowed`, `head_deleted`, `merge_conflicts` (the merge was tried at once and conflicts;
/// nothing is scheduled); `Invalid` on `title` and `message`.
pub async fn schedule_auto_merge(
    ctx: &Ctx,
    actor: &Actor,
    input: ScheduleAutoMerge,
) -> Result<AutoMergeOutcome, Error> {
    let pull = super::get_pull_request(ctx, actor, input.pull.clone()).await?;
    let repo = pull.issue.repository;
    let (_repository, user) = authorize_write(ctx, actor, RepoRef::Id(repo)).await?;
    let user = user.ok_or(Error::Forbidden)?;
    let mut v = Validation::new();
    super::merge::check_title_message(&mut v, input.title.as_deref(), input.message.as_deref());
    v.finish()?;
    if pull.pull_state != PullState::Open {
        return Err(Error::conflict(pull_codes::NOT_OPEN));
    }
    if pull.head_deleted {
        return Err(Error::conflict(pull_codes::HEAD_DELETED));
    }
    if let Some(style) = input.style {
        let settings = get_merge_settings(ctx, actor, RepoRef::Id(repo)).await?;
        if !settings.allowed.contains(&style) {
            return Err(Error::conflict(pull_codes::STYLE_NOT_ALLOWED));
        }
    }
    {
        let mut uow = ctx.write(actor).await?;
        let now = uow.now();
        store::upsert(
            uow.tx(),
            &NewAutoMerge {
                issue_id: pull.issue.id,
                scheduled_by: user,
                style: input.style.map(MergeStyle::as_str),
                title: input.title.as_deref(),
                message: input.message.as_deref(),
                delete_branch: input.delete_branch,
                keep_on_push: input.keep_on_push,
                head_commit: &pull.head_commit,
                now,
            },
        )
        .await?;
        uow.commit().await?;
    }
    match attempt(ctx, pull.issue.id).await? {
        Attempt::Merged(done) => Ok(AutoMergeOutcome::Merged(done)),
        Attempt::Conflicts => Err(Error::conflict(pull_codes::MERGE_CONFLICTS)),
        Attempt::Waiting | Attempt::Dropped => {
            let row = store::get(ctx.store().reader(), pull.issue.id)
                .await?
                .ok_or(Error::conflict(pull_codes::NOT_OPEN))?;
            Ok(AutoMergeOutcome::Scheduled(Box::new(
                view(ctx, pull.issue.number, row).await?,
            )))
        }
    }
}

/// Takes the schedule off a pull request. Needs write access to the code. Returns whether there was one.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`.
pub async fn cancel_auto_merge(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<bool, Error> {
    let current = super::get_pull_request(ctx, actor, pull).await?;
    authorize_write(ctx, actor, RepoRef::Id(current.issue.repository)).await?;
    let mut uow = ctx.write(actor).await?;
    let removed = store::delete(uow.tx(), current.issue.id).await?;
    uow.commit().await?;
    Ok(removed)
}

/// The schedule of a pull request, if it has one. Whoever may read the pull request may ask.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_auto_merge(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<Option<AutoMerge>, Error> {
    Ok(super::get_pull_request(ctx, actor, pull).await?.auto_merge)
}

/// What one attempt found.
enum Attempt {
    /// There is no schedule or it is not due: it stays.
    Waiting,
    /// The pull request was merged.
    Merged(Box<MergeResult>),
    /// The merge conflicts; the schedule was removed.
    Conflicts,
    /// The schedule was removed (cancelled by a push, closed pull request, refused merge).
    Dropped,
}

async fn drop_schedule(ctx: &Ctx, issue: IssueId) -> Result<(), Error> {
    let mut uow = ctx.write(&Actor::System).await?;
    store::delete(uow.tx(), issue).await?;
    uow.commit().await?;
    Ok(())
}

async fn note(ctx: &Ctx, issue: IssueId, blocker: &str, head: Option<&str>) -> Result<(), Error> {
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    store::note_attempt(uow.tx(), issue, Some(blocker), now).await?;
    if let Some(head) = head {
        store::set_head(uow.tx(), issue, head).await?;
    }
    uow.commit().await?;
    Ok(())
}

/// Looks at the schedule of `issue` and merges when nothing stands in the way.
async fn attempt(ctx: &Ctx, issue: IssueId) -> Result<Attempt, Error> {
    let Some(row) = store::get(ctx.store().reader(), issue).await? else {
        return Ok(Attempt::Waiting);
    };
    let Some(issue_row) = cove_store::issues::get_by_id(ctx.store().reader(), issue).await? else {
        return Ok(Attempt::Waiting);
    };
    let Some(pull_row) = pull_store::get(ctx.store().reader(), issue).await? else {
        return Ok(Attempt::Waiting);
    };
    if issue_row.is_closed || pull_row.merged_at.is_some() || pull_row.head_deleted {
        drop_schedule(ctx, issue).await?;
        return Ok(Attempt::Dropped);
    }
    let moved = pull_row.head_commit != row.head_commit;
    if moved && !row.keep_on_push {
        drop_schedule(ctx, issue).await?;
        return Ok(Attempt::Dropped);
    }
    let Some(user) = user_store::get(ctx.store().reader(), row.scheduled_by).await? else {
        drop_schedule(ctx, issue).await?;
        return Ok(Attempt::Dropped);
    };
    let actor = Actor::User(UserActor::new(user.id, user.is_admin));
    let repo: RepoId = issue_row.repository_id;
    let reference = IssueRef::new(RepoRef::Id(repo), issue_row.number);
    let current_head = moved.then_some(pull_row.head_commit.as_str());
    let pull = match super::get_pull_request(ctx, &actor, reference.clone()).await {
        Ok(pull) => pull,
        Err(e) => {
            tracing::warn!(repo = %repo, number = issue_row.number, error = %e, "auto-merge cannot read the pull request");
            drop_schedule(ctx, issue).await?;
            return Ok(Attempt::Dropped);
        }
    };
    if pull.draft {
        note(ctx, issue, pull_codes::DRAFT, current_head).await?;
        return Ok(Attempt::Waiting);
    }
    let guarded = blockers::evaluate(
        ctx,
        &actor,
        repo,
        issue,
        &pull.base_branch,
        &pull.base_commit,
        &pull.head_commit,
    )
    .await?;
    if let Some(first) = guarded.blockers.first() {
        note(ctx, issue, first.code(), current_head).await?;
        return Ok(Attempt::Waiting);
    }
    let merged = merge_pull_request(
        ctx,
        &actor,
        MergePullRequest {
            pull: reference,
            style: row.style.as_deref().and_then(MergeStyle::parse),
            title: row.title.clone(),
            message: row.message.clone(),
            delete_branch: row.delete_branch,
            expected_head: None,
            expected_base: None,
            override_protection: false,
        },
    )
    .await;
    match merged {
        Ok(MergeOutcome::Merged(done)) => {
            drop_schedule(ctx, issue).await?;
            Ok(Attempt::Merged(done))
        }
        Ok(MergeOutcome::Conflicts { .. }) => {
            drop_schedule(ctx, issue).await?;
            Ok(Attempt::Conflicts)
        }
        Err(Error::Conflict { code })
            if code == crate::code_write::codes::BRANCH_CHANGED || code == pull_codes::HEAD_CHANGED =>
        {
            note(ctx, issue, code, current_head).await?;
            Ok(Attempt::Waiting)
        }
        Err(e) => {
            tracing::info!(repo = %repo, number = issue_row.number, error = %e, "auto-merge gave up");
            drop_schedule(ctx, issue).await?;
            Ok(Attempt::Dropped)
        }
    }
}

/// Tries the schedules among `issues` once. Boxed so that a merge, which tracks pull requests, can end
/// here again without the futures containing each other. Never fails: the change that caused the call
/// stands.
pub(crate) fn after_change<'a>(
    ctx: &'a Ctx,
    issues: Vec<IssueId>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let scheduled = match store::scheduled_among(ctx.store().reader(), &issues).await {
            Ok(list) => list,
            Err(e) => {
                tracing::error!(error = %e, "cannot look for auto-merge schedules");
                return;
            }
        };
        for issue in scheduled {
            if let Err(e) = attempt(ctx, issue).await {
                tracing::warn!(issue = %issue, error = %e, "an auto-merge attempt failed");
            }
        }
    })
}

/// A commit status was reported for `commit` of `repo`: tries the schedules of the open pull requests whose
/// head it is.
pub(crate) async fn after_status(ctx: &Ctx, repo: RepoId, commit: &str) {
    match store::scheduled_with_head(ctx.store().reader(), repo, commit).await {
        Ok(issues) if !issues.is_empty() => after_change(ctx, issues).await,
        Ok(_) => {}
        Err(e) => tracing::error!(repo = %repo, error = %e, "cannot look for auto-merge schedules"),
    }
}
