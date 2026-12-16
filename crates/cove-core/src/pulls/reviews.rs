//! Reviews of pull requests (E11.9).
//!
//! # The state machine
//!
//! A review belongs to one reviewer and one pull request.
//!
//! ```text
//!            start_review / first comment
//!                      |
//!                      v
//!   (nothing) ---> pending ----submit(approve)---------> approved --\
//!                     |   \---submit(request_changes)--> changes_requested --> dismissed (flag)
//!                     |    \--submit(comment)---------> commented
//!                     \--- discard_review ---> (deleted)
//! ```
//!
//! - **Pending**: one per reviewer and pull request, seen by its reviewer only (its comments too). It
//!   collects inline comments ([`super::review_comments`]). Starting one again returns the existing one.
//! - **Submitted** as `approved`, `changes_requested` or `commented`, with a text. A submission writes the
//!   timeline entry `review_submitted` (with the threads and their code context), ends the review requests
//!   that the reviewer answers (their own and those of their teams), and publishes
//!   `Event::PullReviewSubmitted`, which notifies like a comment. The author of a pull request may only
//!   comment (`Conflict own_pull_request` for the other verdicts); a change request and a comment review
//!   need a text or at least one inline comment (`Invalid body required`). New reviews and inline comments
//!   need an open pull request (`Conflict not_open`).
//! - **Dismissed** is a flag on a submitted `approved` or `changes_requested` review (`dismissed_at`, who,
//!   a message), so the verdict stays readable. Maintainers (writers of the unit) dismiss with a message;
//!   a push dismisses approvals when the repository setting `dismiss_stale_approvals` is on (reason
//!   `stale`, no user, no message). A comment review cannot be dismissed.
//!
//! # The summary
//!
//! [`get_review_summary`]: per reviewer the **latest decisive review** (`approved` or `changes_requested`,
//! by submission time); a later `commented` review does not change it, and a dismissed decisive review
//! leaves the reviewer with no decision (earlier ones were replaced by it). The decision of the pull
//! request is `changes_requested` when any reviewer's decisive review is a live change request, else
//! `approved` when any is a live approval, else `review_required`. `stale` marks a decision whose commit
//! is not the head any more (relevant while the setting is off). The same rule is the SQL of the review
//! filter of `list_pull_requests` (`cove_store::reviews::push_review_state`). Which approvals count for
//! merging (required number, who may approve) is M17.

use cove_store::Timestamp;
use cove_store::ids::{IssueId, ReviewId, TimelineId, UserId};
use cove_store::issues::IssueRow;
use cove_store::pulls::{self as pull_store, PullRow};
use cove_store::reviews::{self as store, ReviewRow};
use serde::{Deserialize, Serialize};

use super::review_anchor::{self, Moved};
use super::review_requests::{self, ReviewRequestView};
use super::{PullState, codes as pull_codes, state_of};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, IssueChange, PullReviewChange, PullReviewSubmitted, RepositoryUpdated};
use crate::issues::{self, IssueKind, IssueRef, IssueUser, kinds, mentions, policy};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Authorized, Resolver};
use crate::repos::{RepoRef, Unit};
use crate::uow::UnitOfWork;

const REVIEWS_LIST: &str = "pull_reviews";
/// The most reviews the summary reads.
const SUMMARY_REVIEWS_MAX: u32 = 1000;

/// The state of a review.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    /// Started and not submitted: seen by its reviewer only.
    Pending,
    /// Submitted as an approval.
    Approved,
    /// Submitted as a change request.
    ChangesRequested,
    /// Submitted as a comment.
    Commented,
}

impl ReviewState {
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Commented => "commented",
        }
    }

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "changes_requested" => Ok(Self::ChangesRequested),
            "commented" => Ok(Self::Commented),
            other => {
                tracing::error!(state = other, "unknown review state in the database");
                Err(Error::Internal)
            }
        }
    }

    fn decisive(self) -> bool {
        matches!(self, Self::Approved | Self::ChangesRequested)
    }
}

/// How a review is submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    /// Approve the changes.
    Approve,
    /// Ask for changes.
    RequestChanges,
    /// Comment only.
    Comment,
}

impl ReviewVerdict {
    fn state(self) -> ReviewState {
        match self {
            Self::Approve => ReviewState::Approved,
            Self::RequestChanges => ReviewState::ChangesRequested,
            Self::Comment => ReviewState::Commented,
        }
    }
}

/// Why a review was dismissed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DismissReason {
    /// A maintainer dismissed it.
    Manual,
    /// The head moved after the approval (the repository setting `dismiss_stale_approvals`).
    Stale,
}

impl DismissReason {
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Stale => "stale",
        }
    }

    pub(crate) fn from_db(text: &str) -> Self {
        if text == "stale" {
            Self::Stale
        } else {
            Self::Manual
        }
    }
}

/// A dismissal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Dismissal {
    /// Who dismissed it; `None`: the server (stale approvals) or an account that is gone.
    pub by: Option<IssueUser>,
    /// The message of the maintainer (user content); empty for a stale approval.
    pub message: String,
    /// Why.
    pub reason: DismissReason,
    /// When.
    pub at: Timestamp,
}

/// A review of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Review {
    /// The id.
    pub id: ReviewId,
    /// The reviewer; `None` when the account is gone.
    pub reviewer: Option<IssueUser>,
    /// Pending or the verdict.
    pub state: ReviewState,
    /// The text of the review (user content); empty while pending.
    pub body: String,
    /// The head commit the review was started on; once submitted, the head the verdict is about.
    pub commit_id: String,
    /// The number of inline comments it collected.
    pub comment_count: u64,
    /// When it was started.
    pub created_at: Timestamp,
    /// When it was submitted.
    pub submitted_at: Option<Timestamp>,
    /// The dismissal, if it was dismissed.
    pub dismissal: Option<Dismissal>,
}

pub(crate) fn review_from_row(row: ReviewRow) -> Result<Review, Error> {
    Ok(Review {
        id: row.id,
        reviewer: IssueUser::of(row.reviewer_id, row.reviewer_name, row.reviewer_display_name),
        state: ReviewState::from_db(&row.state)?,
        body: row.body,
        commit_id: row.commit_id,
        comment_count: u64::try_from(row.comment_count).unwrap_or(0),
        created_at: row.created_at,
        submitted_at: row.submitted_at,
        dismissal: row.dismissed_at.map(|at| Dismissal {
            by: IssueUser::of(
                row.dismissed_by_id,
                row.dismissed_by_name,
                row.dismissed_by_display_name,
            ),
            message: row.dismissed_message.unwrap_or_default(),
            reason: row
                .dismissed_reason
                .as_deref()
                .map_or(DismissReason::Manual, DismissReason::from_db),
            at,
        }),
    })
}

/// The pull request `pull` names, inside a command, with the checked repository.
pub(crate) async fn load_pull(
    uow: &mut UnitOfWork,
    resolver: &mut Resolver<'_>,
    pull: &IssueRef,
) -> Result<(Authorized, IssueRow, PullRow), Error> {
    let (granted, row, kind) = issues::load_issue(uow, resolver, pull).await?;
    if kind != IssueKind::PullRequest {
        return Err(Error::NotFound);
    }
    let pull_row = pull_store::get(uow.tx(), row.id).await?.ok_or(Error::Internal)?;
    Ok((granted, row, pull_row))
}

/// [`load_pull`] for queries.
pub(crate) async fn read_pull(
    ctx: &Ctx,
    resolver: &mut Resolver<'_>,
    pull: &IssueRef,
) -> Result<(Authorized, IssueRow, PullRow), Error> {
    let (granted, row, kind) = issues::read_issue(ctx, resolver, pull).await?;
    if kind != IssueKind::PullRequest {
        return Err(Error::NotFound);
    }
    let pull_row = pull_store::get(ctx.store().reader(), row.id)
        .await?
        .ok_or(Error::Internal)?;
    Ok((granted, row, pull_row))
}

/// The pull request must be open.
pub(crate) fn require_open(row: &IssueRow, pull: &PullRow) -> Result<(), Error> {
    if state_of(row.is_closed, pull) == PullState::Open {
        Ok(())
    } else {
        Err(Error::conflict(pull_codes::NOT_OPEN))
    }
}

/// The text of a review: at most the length of a comment, no NUL.
fn check_review_body(body: &str) -> Result<(), &'static str> {
    issues::check_body(body)
}

// ---------------------------------------------------------------------------------------------------
// Start, submit, discard

/// Input of [`start_review`] and [`discard_review`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReviewTarget {
    /// The pull request.
    pub pull: IssueRef,
}

/// Starts a pending review of the pull request, or returns the one the actor has. Every signed-in user who
/// may read the pull requests unit may review.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_open`.
pub async fn start_review(ctx: &Ctx, actor: &Actor, input: ReviewTarget) -> Result<Review, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    let user = policy::participate(actor, &granted, Unit::PullRequests)?;
    require_open(&row, &pull)?;
    let existing = store::pending_of(uow.tx(), row.id, user).await?;
    let review = match existing {
        Some(review) => review,
        None => {
            let now = uow.now();
            let id = store::insert_review(uow.tx(), row.id, user, &pull.head_commit, now).await?;
            store::get_review(uow.tx(), row.id, id)
                .await?
                .ok_or(Error::Internal)?
        }
    };
    let review = review_from_row(review)?;
    uow.commit().await?;
    Ok(review)
}

/// Input of [`submit_review`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SubmitReview {
    /// The pull request.
    pub pull: IssueRef,
    /// The pending review; default: the actor's pending review, or a new one without inline comments.
    #[serde(default)]
    pub review: Option<ReviewId>,
    /// The verdict.
    pub verdict: ReviewVerdict,
    /// The text of the review (user content, at most 65,536 characters).
    #[serde(default)]
    pub body: String,
}

/// Submits a review with a verdict and a text. See the module documentation for the rules.
///
/// Errors: `NotFound` (also a review of someone else), `Unauthenticated`, `Forbidden`; `Conflict`
/// `repository_archived`, `not_open`, `own_pull_request` (approving or asking changes on one's own pull
/// request); `Invalid` on `body` (`required` for a change request or a comment without inline comments,
/// `too_long`, `invalid`). Publishes `Event::PullReviewSubmitted`.
pub async fn submit_review(ctx: &Ctx, actor: &Actor, input: SubmitReview) -> Result<Review, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    let user = policy::participate(actor, &granted, Unit::PullRequests)?;
    require_open(&row, &pull)?;
    let existing = match input.review {
        Some(id) => Some(own_pending(&mut uow, row.id, id, user).await?),
        None => store::pending_of(uow.tx(), row.id, user).await?,
    };
    let comments = existing.as_ref().map_or(0, |r| r.comment_count);
    let mut v = Validation::new();
    v.check("body", check_review_body(&input.body));
    if matches!(
        input.verdict,
        ReviewVerdict::RequestChanges | ReviewVerdict::Comment
    ) && input.body.trim().is_empty()
        && comments == 0
    {
        v.check("body", Err(codes::REQUIRED));
    }
    v.finish()?;
    if input.verdict != ReviewVerdict::Comment && row.author_id == Some(user) {
        return Err(Error::conflict(pull_codes::OWN_PULL_REQUEST));
    }
    let review = match existing {
        Some(review) => review,
        None => {
            let now = uow.now();
            let id = store::insert_review(uow.tx(), row.id, user, &pull.head_commit, now).await?;
            store::get_review(uow.tx(), row.id, id)
                .await?
                .ok_or(Error::Internal)?
        }
    };
    let id = review.id;
    publish_review(
        &mut uow,
        &granted,
        &row,
        &pull,
        &review,
        input.verdict.state(),
        &input.body,
        user,
    )
    .await?;
    let done = store::get_review(uow.tx(), row.id, id)
        .await?
        .ok_or(Error::Internal)?;
    let review = review_from_row(done)?;
    let issue = row.id;
    uow.commit().await?;
    super::auto_merge_after_change(ctx, vec![issue]).await;
    Ok(review)
}

/// The pending review `id` of `user` on the pull request `issue` (anything else is `NotFound`).
pub(crate) async fn own_pending(
    uow: &mut UnitOfWork,
    issue: IssueId,
    id: ReviewId,
    user: UserId,
) -> Result<ReviewRow, Error> {
    store::get_review(uow.tx(), issue, id)
        .await?
        .filter(|r| r.state == "pending" && r.reviewer_id == Some(user))
        .ok_or(Error::NotFound)
}

/// Submits `review` inside the command: the timeline entry, the stored verdict, the ended requests, the
/// mentions and the event.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn publish_review(
    uow: &mut UnitOfWork,
    granted: &Authorized,
    row: &IssueRow,
    pull: &PullRow,
    review: &ReviewRow,
    state: ReviewState,
    body: &str,
    user: UserId,
) -> Result<TimelineId, Error> {
    let now = uow.now();
    let entry = store::insert_entry(
        uow.tx(),
        &store::NewReviewEntry {
            issue_id: row.id,
            kind: kinds::REVIEW_SUBMITTED,
            actor_id: Some(user),
            body,
            new_value: Some(state.as_db()),
            review_id: Some(review.id),
            thread_id: None,
            subject_user_id: None,
            team_id: None,
            now,
        },
    )
    .await?;
    store::submit_review(
        uow.tx(),
        review.id,
        state.as_db(),
        body,
        &pull.head_commit,
        entry,
        now,
    )
    .await?;
    store::answer_requests(uow.tx(), row.id, user).await?;
    cove_store::issues::touch(uow.tx(), row.id, 0, now).await?;
    // Mentions: the text of the review and of its inline comments, as one text.
    let mut text = body.to_owned();
    for comment in store::comments_of_reviews(uow.tx(), &[review.id]).await? {
        text.push_str("\n\n");
        text.push_str(&comment.body);
    }
    mentions::record_mentions(
        uow,
        granted.row(),
        &mentions::Text {
            issue: row.id,
            number: row.number,
            unit: Unit::PullRequests,
            comment: Some(entry),
            text: &text,
            author: Some(user),
            replace: false,
        },
    )
    .await?;
    uow.publish(Event::PullReviewSubmitted(PullReviewSubmitted::new(
        IssueChange::new(row.repository_id, row.id, row.number),
        review.id,
        state.as_db().to_owned(),
        entry,
    )));
    Ok(entry)
}

/// Deletes the actor's pending review with its comments (a thread that only it made goes too).
///
/// Errors: `NotFound` (no pending review), `Unauthenticated`, `Forbidden`; `Conflict`
/// `repository_archived`.
pub async fn discard_review(ctx: &Ctx, actor: &Actor, input: ReviewTarget) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, _pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    let user = policy::participate(actor, &granted, Unit::PullRequests)?;
    let review = store::pending_of(uow.tx(), row.id, user)
        .await?
        .ok_or(Error::NotFound)?;
    store::delete_pending_review(uow.tx(), review.id).await?;
    uow.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Dismissal

/// Input of [`dismiss_review`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DismissReview {
    /// The pull request.
    pub pull: IssueRef,
    /// The review.
    pub review: ReviewId,
    /// Why (user content; required, at most 65,536 characters).
    pub message: String,
}

/// Dismisses an approval or a change request (maintainers: writers of the pull requests unit). The
/// verdict stays readable; it stops counting.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`,
/// `not_dismissable` (a pending or comment review), `already_dismissed`; `Invalid` on `message`.
/// Publishes `Event::PullReviewDismissed`.
pub async fn dismiss_review(ctx: &Ctx, actor: &Actor, input: DismissReview) -> Result<Review, Error> {
    let mut v = Validation::new();
    v.check(
        "message",
        if input.message.trim().is_empty() {
            Err(codes::REQUIRED)
        } else {
            check_review_body(&input.message)
        },
    );
    v.finish()?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, _pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    policy::organize(actor, &granted, Unit::PullRequests)?;
    let review = store::get_review(uow.tx(), row.id, input.review)
        .await?
        .ok_or(Error::NotFound)?;
    if !ReviewState::from_db(&review.state)?.decisive() {
        return Err(Error::conflict(pull_codes::NOT_DISMISSABLE));
    }
    if review.dismissed_at.is_some() {
        return Err(Error::conflict(pull_codes::ALREADY_DISMISSED));
    }
    let now = uow.now();
    let by = actor.user_id();
    store::dismiss_review(
        uow.tx(),
        review.id,
        by,
        input.message.trim(),
        DismissReason::Manual.as_db(),
        now,
    )
    .await?;
    record_dismissal(
        &mut uow,
        IssueChange::new(row.repository_id, row.id, row.number),
        &review,
        by,
        input.message.trim(),
        DismissReason::Manual,
    )
    .await?;
    let done = store::get_review(uow.tx(), row.id, review.id)
        .await?
        .ok_or(Error::Internal)?;
    let review = review_from_row(done)?;
    let issue = row.id;
    uow.commit().await?;
    super::auto_merge_after_change(ctx, vec![issue]).await;
    Ok(review)
}

/// The timeline entry and the event of a dismissal.
async fn record_dismissal(
    uow: &mut UnitOfWork,
    change: IssueChange,
    review: &ReviewRow,
    by: Option<UserId>,
    message: &str,
    reason: DismissReason,
) -> Result<(), Error> {
    let now = uow.now();
    store::insert_entry(
        uow.tx(),
        &store::NewReviewEntry {
            issue_id: change.issue,
            kind: kinds::REVIEW_DISMISSED,
            actor_id: by,
            body: message,
            new_value: Some(reason.as_db()),
            review_id: Some(review.id),
            thread_id: None,
            subject_user_id: review.reviewer_id,
            team_id: None,
            now,
        },
    )
    .await?;
    cove_store::issues::touch(uow.tx(), change.issue, 0, now).await?;
    uow.publish(Event::PullReviewDismissed(PullReviewChange::new(
        change, review.id,
    )));
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Tracking: placement and staleness

/// What tracking does for reviews when the head or the merge base of a pull request moved, inside the
/// transaction that records the new tips: moves the anchors of the threads (`plan` was computed before the
/// transaction, see `review_anchor::plan`) and, when the head moved and the repository setting is on,
/// dismisses the approvals that are not about the new head.
pub(crate) async fn on_tracked(
    uow: &mut UnitOfWork,
    change: IssueChange,
    plan: &[Moved],
    new_head: Option<&str>,
) -> Result<(), Error> {
    review_anchor::apply(uow.tx(), plan).await?;
    let Some(head) = new_head else {
        return Ok(());
    };
    if !store::get_dismiss_stale(uow.tx(), change.repository).await? {
        return Ok(());
    }
    for approval in store::live_approvals(uow.tx(), change.issue).await? {
        if approval.commit_id == head {
            continue;
        }
        let now = uow.now();
        store::dismiss_review(uow.tx(), approval.id, None, "", DismissReason::Stale.as_db(), now).await?;
        record_dismissal(uow, change.clone(), &approval, None, "", DismissReason::Stale).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Reading

/// The reviews of a pull request, oldest first: the submitted ones and the actor's own pending one.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_reviews(
    ctx: &Ctx,
    actor: &Actor,
    pull: IssueRef,
    page: PageRequest,
) -> Result<Page<Review>, Error> {
    let after: Option<i64> = page.cursor.as_ref().map(|c| c.decode(REVIEWS_LIST)).transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _pull) = read_pull(ctx, &mut resolver, &pull).await?;
    let limit = page.limit();
    let rows = store::list_reviews(
        ctx.store().reader(),
        row.id,
        actor.user_id(),
        after.map(ReviewId::new),
        limit + 1,
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|r| review_from_row(r).map(|review| (review.id.get(), review)))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(id, _)| Cursor::encode(REVIEWS_LIST, id),
        |(_, review)| review,
    ))
}

/// What a reviewer's current standing is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerState {
    /// Their latest decisive review is an approval.
    Approved,
    /// Their latest decisive review is a change request.
    ChangesRequested,
    /// They only commented.
    Commented,
    /// Their latest decisive review was dismissed.
    Dismissed,
}

/// What a pull request needs, as far as reviews go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    /// A live change request exists.
    ChangesRequested,
    /// At least one live approval and no live change request.
    Approved,
    /// Neither.
    ReviewRequired,
}

/// The standing of one reviewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReviewerStatus {
    /// The reviewer; `None` when the account is gone.
    pub reviewer: Option<IssueUser>,
    /// Their standing.
    pub state: ReviewerState,
    /// The review the standing comes from.
    pub review: ReviewId,
    /// The head commit that review is about.
    pub commit_id: String,
    /// That commit is not the head any more.
    pub stale: bool,
    /// When it was submitted.
    pub submitted_at: Option<Timestamp>,
}

/// The review summary of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReviewSummary {
    /// Where the pull request stands.
    pub decision: ReviewDecision,
    /// Live approvals.
    pub approvals: u32,
    /// Live change requests.
    pub changes_requested: u32,
    /// One entry per reviewer who submitted a review, latest activity first.
    pub reviewers: Vec<ReviewerStatus>,
    /// Open review requests.
    pub requested: Vec<ReviewRequestView>,
}

/// The review summary of a pull request: see the module documentation for the rules.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_review_summary(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<ReviewSummary, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, pull_row) = read_pull(ctx, &mut resolver, &pull).await?;
    let rows = store::submitted_reviews(ctx.store().reader(), row.id, SUMMARY_REVIEWS_MAX).await?;
    let requested = review_requests::requests_of(store::list_requests(ctx.store().reader(), row.id).await?);
    summarize(rows, &pull_row.head_commit, requested)
}

/// The review summary of a pull request by its issue and head, without a permission check (merge
/// protection reads it for services that authorized the actor already).
pub(crate) async fn summary_of(
    ctx: &Ctx,
    issue: cove_store::ids::IssueId,
    head: &str,
) -> Result<ReviewSummary, Error> {
    let rows = store::submitted_reviews(ctx.store().reader(), issue, SUMMARY_REVIEWS_MAX).await?;
    summarize(rows, head, Vec::new())
}

fn summarize(
    rows: Vec<ReviewRow>,
    head: &str,
    requested: Vec<ReviewRequestView>,
) -> Result<ReviewSummary, Error> {
    // Newest first: per reviewer the first decisive review, else the first comment review.
    let mut seen: Vec<(Option<UserId>, Option<ReviewRow>, Option<ReviewRow>)> = Vec::new();
    for row in rows {
        let decisive = ReviewState::from_db(&row.state)?.decisive();
        let slot = match seen.iter().position(|(who, _, _)| *who == row.reviewer_id) {
            Some(i) => i,
            None => {
                seen.push((row.reviewer_id, None, None));
                seen.len() - 1
            }
        };
        let entry = &mut seen[slot];
        if decisive {
            entry.1.get_or_insert(row);
        } else {
            entry.2.get_or_insert(row);
        }
    }
    let (mut approvals, mut changes_requested) = (0u32, 0u32);
    let mut reviewers = Vec::new();
    for (_, decisive, commented) in seen {
        let (row, state) = match (decisive, commented) {
            (Some(row), _) => {
                let state = if row.dismissed_at.is_some() {
                    ReviewerState::Dismissed
                } else if row.state == "approved" {
                    approvals += 1;
                    ReviewerState::Approved
                } else {
                    changes_requested += 1;
                    ReviewerState::ChangesRequested
                };
                (row, state)
            }
            (None, Some(row)) => (row, ReviewerState::Commented),
            (None, None) => continue,
        };
        reviewers.push(ReviewerStatus {
            reviewer: IssueUser::of(
                row.reviewer_id,
                row.reviewer_name.clone(),
                row.reviewer_display_name.clone(),
            ),
            state,
            review: row.id,
            stale: row.commit_id != head,
            commit_id: row.commit_id,
            submitted_at: row.submitted_at,
        });
    }
    reviewers.sort_by_key(|r| std::cmp::Reverse(r.submitted_at));
    let decision = if changes_requested > 0 {
        ReviewDecision::ChangesRequested
    } else if approvals > 0 {
        ReviewDecision::Approved
    } else {
        ReviewDecision::ReviewRequired
    };
    Ok(ReviewSummary {
        decision,
        approvals,
        changes_requested,
        reviewers,
        requested,
    })
}

// ---------------------------------------------------------------------------------------------------
// Settings

/// The review settings of a repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSettings {
    /// A push to the head branch of a pull request dismisses the approvals given before it.
    pub dismiss_stale_approvals: bool,
}

/// The review settings of a repository. Whoever may read its pull requests unit may ask.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_review_settings(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<ReviewSettings, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(access::Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(
            access::Db::Reader(ctx.store()),
            row,
            access::Wanted::read(super::UNIT),
        )
        .await?;
    let on = store::get_dismiss_stale(ctx.store().reader(), granted.row().id).await?;
    Ok(ReviewSettings {
        dismiss_stale_approvals: on,
    })
}

/// Stores the review settings (admins of the repository, also while it is archived). Publishes
/// `Event::RepositoryUpdated` with `pull_review_settings` when something changed.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn set_review_settings(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    settings: ReviewSettings,
) -> Result<ReviewSettings, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(access::Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(access::Db::Tx(uow.tx()), row, access::Wanted::SETTINGS)
        .await?;
    let row = granted.into_row();
    if store::get_dismiss_stale(uow.tx(), row.id).await? == settings.dismiss_stale_approvals {
        return Ok(settings);
    }
    let now = uow.now();
    store::set_dismiss_stale(uow.tx(), row.id, settings.dismiss_stale_approvals, now).await?;
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        row.id,
        row.owner_id,
        row.name,
        None,
        vec!["pull_review_settings"],
    )));
    uow.commit().await?;
    Ok(settings)
}
