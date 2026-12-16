//! Inline comments on the diff of a pull request (E11.8): threads, replies, resolving.
//!
//! # Model
//!
//! A **thread** is anchored to one line or a range of lines of one file on one side of the pull request's
//! diff (`DiffSide::New`: the file as the head has it; `Old`: as the merge base has it) and holds
//! comments, the first of which started it. Each comment belongs to a review ([`super::reviews`]) or, for a
//! reply published at once, to none. A comment of a **pending** review is seen by its reviewer only; a
//! thread is seen by someone who sees at least one of its comments.
//!
//! - [`create_review_comment`]: needs the code unit's read access too (the diff is code). The path must be
//!   part of the pull request's diff on that side (not added for `old`, not deleted for `new`) and the
//!   lines must exist in the file. `commit` (a commit of the pull request, default: the head) names the
//!   version the lines were chosen on; if it is not the head the lines are moved to the head right away
//!   (see below). With `review` the comment goes to that pending review; without, to the actor's pending
//!   review if they have one, else it is published at once as a single comment, as a review of its own with
//!   the verdict `commented` and an empty text (Gitea's behaviour).
//! - [`reply_to_thread`]: the same rule for `review`; without a pending review the reply is published at
//!   once and gets the timeline entry `review_reply`.
//! - [`resolve_thread`], [`reopen_thread`]: the author of the thread's first comment, the author of the pull
//!   request and writers of the unit. Idempotent.
//! - Each thread keeps a **code context**: the text of the anchored lines and up to two lines before them
//!   (at most 12 lines in all) as they were when the thread was made, so the timeline and tools can show
//!   what was meant after the code changed.
//!
//! # Placement
//!
//! See `review_anchor.rs` (summarized in docs/dev/pulls.md): a push moves the lines of every thread that is
//! not outdated by mapping them through the diff between the commit they refer to and the new commit; a
//! thread whose lines are changed or gone becomes **outdated** and keeps its last place and its snapshot.
//!
//! Limits: at most 12 lines of snapshot, 1,000 threads moved per push, comments up to 65,536 characters.

use cove_store::Timestamp;
use cove_store::ids::{IssueId, ReviewCommentId, ReviewId, ReviewThreadId, UserId};
use cove_store::issues::IssueRow;
use cove_store::reviews::{self as store, CommentRow, ThreadFilter as StoreFilter, ThreadRow};
use serde::{Deserialize, Serialize};

use super::review_anchor::{self, FileChange};
use super::reviews::{ReviewState, load_pull, own_pending, publish_review, read_pull, require_open};
use super::{PullRequest, codes as pull_codes};
use crate::actor::Actor;
use crate::code::{self, ContentKind, GIT_TIMEOUT, LineRange, ReadFile, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, IssueChange, PullThreadChange};
use crate::issues::{self, IssueRef, IssueUser, kinds, mentions, policy};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Authorized};
use crate::repos::{RepoRef, Unit};
use crate::uow::UnitOfWork;

const THREADS_LIST: &str = "pull_review_threads";
/// The most lines of the snapshot of a thread.
pub const CONTEXT_MAX_LINES: u32 = 12;
/// Lines before the anchor in the snapshot.
const CONTEXT_BEFORE: u32 = 2;
/// The longest range of a comment, in lines.
pub const RANGE_MAX_LINES: u32 = 1000;

/// The side of the diff a comment is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    /// The file as the merge base has it (removed and unchanged lines).
    Old,
    /// The file as the head has it (added and unchanged lines). The default.
    #[default]
    New,
}

impl DiffSide {
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }

    pub(crate) fn from_db(text: &str) -> Self {
        if text == "old" { Self::Old } else { Self::New }
    }
}

/// The code a thread was about when it was made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CodeContext {
    /// The line number of the first line of `lines`.
    pub first_line: u32,
    /// The lines (user content: code).
    pub lines: Vec<String>,
}

/// Where a thread was made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ThreadOrigin {
    /// The commit.
    pub commit: String,
    /// The first line there.
    pub start_line: u32,
    /// The last line there.
    pub line: u32,
}

/// Who resolved a thread, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Resolution {
    /// Who; `None` when the account is gone.
    pub by: Option<IssueUser>,
    /// When.
    pub at: Timestamp,
}

/// An inline comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReviewComment {
    /// The id.
    pub id: ReviewCommentId,
    /// The author; `None` when the account is gone.
    pub author: Option<IssueUser>,
    /// The text (user content).
    pub body: String,
    /// The head commit when it was written.
    pub commit_id: String,
    /// The review that collected it; `None`: published at once.
    pub review: Option<ReviewId>,
    /// Its review is pending: only its reviewer sees it.
    pub pending: bool,
    /// When it was written.
    pub created_at: Timestamp,
    /// The last edit.
    pub edited_at: Option<Timestamp>,
}

/// A thread of inline comments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReviewThread {
    /// The id.
    pub id: ReviewThreadId,
    /// The path on the thread's side.
    pub path: String,
    /// The side.
    pub side: DiffSide,
    /// The first line now (the last known one while outdated).
    pub start_line: u32,
    /// The last line now; the same as `start_line` for a single line.
    pub line: u32,
    /// The commit the lines refer to: the head, or the merge base for the old side (the last one the
    /// lines were found at while outdated).
    pub anchor_commit: String,
    /// The lines are changed or gone: the thread does not belong to the current diff any more.
    pub outdated: bool,
    /// Resolved, by whom.
    pub resolved: Option<Resolution>,
    /// Where the thread was made.
    pub original: ThreadOrigin,
    /// The code at the original place.
    pub code: CodeContext,
    /// The comments the viewer sees, oldest first.
    pub comments: Vec<ReviewComment>,
    /// When the thread was made.
    pub created_at: Timestamp,
}

/// A thread as the timeline shows it: the comments of one review (or one reply) only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TimelineThread {
    /// The id.
    pub thread: ReviewThreadId,
    /// The path.
    pub path: String,
    /// The side.
    pub side: DiffSide,
    /// The first line now.
    pub start_line: u32,
    /// The last line now.
    pub line: u32,
    /// The lines are gone from the current diff.
    pub outdated: bool,
    /// The thread is resolved.
    pub resolved: bool,
    /// The code at the original place.
    pub code: CodeContext,
    /// The comments of this review or reply.
    pub comments: Vec<ReviewComment>,
}

fn line_of(n: i64) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

pub(crate) fn context_of(row: &ThreadRow) -> CodeContext {
    CodeContext {
        first_line: line_of(row.context_first_line),
        lines: row.context.split('\n').map(str::to_owned).collect(),
    }
}

pub(crate) fn comment_of(row: CommentRow) -> ReviewComment {
    ReviewComment {
        id: row.id,
        author: IssueUser::of(row.author_id, row.author_name, row.author_display_name),
        body: row.body,
        commit_id: row.commit_id,
        review: row.review_id,
        pending: row.pending,
        created_at: row.created_at,
        edited_at: row.edited_at,
    }
}

pub(crate) fn timeline_thread(row: &ThreadRow, comments: Vec<ReviewComment>) -> TimelineThread {
    TimelineThread {
        thread: row.id,
        path: row.path.clone(),
        side: DiffSide::from_db(&row.side),
        start_line: line_of(row.start_line),
        line: line_of(row.end_line),
        outdated: row.outdated,
        resolved: row.resolved_at.is_some(),
        code: context_of(row),
        comments,
    }
}

/// The threads `rows` with the comments `viewer` sees.
fn views(rows: Vec<ThreadRow>, mut comments: Vec<CommentRow>) -> Vec<ReviewThread> {
    rows.into_iter()
        .map(|row| {
            let (mine, rest): (Vec<_>, Vec<_>) = comments.drain(..).partition(|c| c.thread_id == row.id);
            comments = rest;
            ReviewThread {
                id: row.id,
                side: DiffSide::from_db(&row.side),
                start_line: line_of(row.start_line),
                line: line_of(row.end_line),
                anchor_commit: row.anchor_commit.clone(),
                outdated: row.outdated,
                resolved: row.resolved_at.map(|at| Resolution {
                    by: IssueUser::of(
                        row.resolved_by_id,
                        row.resolved_by_name.clone(),
                        row.resolved_by_display_name.clone(),
                    ),
                    at,
                }),
                original: ThreadOrigin {
                    commit: row.original_commit.clone(),
                    start_line: line_of(row.original_start),
                    line: line_of(row.original_end),
                },
                code: context_of(&row),
                comments: mine.into_iter().map(comment_of).collect(),
                created_at: row.created_at,
                path: row.path,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------
// Creating

/// Input of [`create_review_comment`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateReviewComment {
    /// The pull request.
    pub pull: IssueRef,
    /// The pending review to collect the comment; default: the actor's pending review, else the comment is
    /// published at once.
    #[serde(default)]
    pub review: Option<ReviewId>,
    /// The file (on the side's version).
    pub path: String,
    /// The side; default `new`.
    #[serde(default)]
    pub side: DiffSide,
    /// The line, or the last line of a range (1-based).
    pub line: u32,
    /// The first line of a range; absent: the comment is about `line` only.
    #[serde(default)]
    pub start_line: Option<u32>,
    /// The commit of the pull request the lines were chosen on (default: the head). Ignored for the old
    /// side, whose lines belong to the merge base.
    #[serde(default)]
    pub commit: Option<String>,
    /// The text (user content, not blank, at most 65,536 characters).
    pub body: String,
}

/// What reading the file gave.
struct Snapshot {
    first_line: u32,
    lines: Vec<String>,
}

fn split_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_owned())
        .collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Whether the file is part of the diff on that side.
async fn in_diff(ctx: &Ctx, pull: &PullRequest, path: &str, side: DiffSide) -> Result<bool, Error> {
    let repo = pull.issue.repository;
    let result = ctx
        .repos()
        .diff(
            repo.get(),
            cove_git::code::DiffRequest {
                old: cove_git::code::DiffBase::MergeBase(pull.base_commit.clone()),
                new: pull.head_commit.clone(),
                paths: vec![path.to_owned()],
                renames: true,
                copies: false,
                whitespace: cove_git::code::Whitespace::Exact,
                ignore_blank_lines: false,
                context: 0,
                detail: cove_git::code::DiffDetail::Stats,
                after: None,
                files: 5,
                max_lines: 1,
                max_hunk_lines: 1,
                totals: false,
                totals_budget: std::time::Duration::ZERO,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "compute a diff", e))?;
    use cove_git::code::FileStatus;
    Ok(result.files.iter().any(|f| match side {
        DiffSide::New => f.path == path && f.status != FileStatus::Deleted,
        DiffSide::Old => f.old_path.as_deref().unwrap_or(&f.path) == path && f.status != FileStatus::Added,
    }))
}

/// Reads the lines `start..=end` and the lines before them at `rev` as text, checking that they exist.
async fn read_snapshot(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    rev: &str,
    path: &str,
    start: u32,
    end: u32,
) -> Result<Snapshot, Error> {
    let mut first = start.saturating_sub(CONTEXT_BEFORE).max(1);
    if end + 1 - first > CONTEXT_MAX_LINES {
        first = end + 1 - CONTEXT_MAX_LINES;
    }
    let content = code::read_file(
        ctx,
        actor,
        ReadFile {
            repo,
            rev: Some(rev.to_owned()),
            path: path.to_owned(),
            lines: Some(LineRange {
                start: first,
                end: Some(end),
            }),
            max_bytes: None,
        },
    )
    .await
    .map_err(|e| match e {
        Error::Invalid { ref fields } if fields.iter().any(|f| f.field == "lines") => {
            Error::invalid("line", codes::OUT_OF_RANGE)
        }
        other => other,
    })?;
    if content.kind != ContentKind::Text {
        return Err(Error::invalid("path", pull_codes::NOT_TEXT));
    }
    if content.end_line < end || content.truncated && content.end_line < end {
        return Err(Error::invalid("line", codes::OUT_OF_RANGE));
    }
    Ok(Snapshot {
        first_line: content.start_line.max(1),
        lines: split_lines(&content.text.unwrap_or_default()),
    })
}

/// Everything about a new comment that needs git, found before the transaction.
struct Placement {
    head: String,
    original_commit: String,
    anchor_commit: String,
    start: u32,
    end: u32,
    outdated: bool,
    snapshot: Snapshot,
}

async fn place(
    ctx: &Ctx,
    actor: &Actor,
    pull: &PullRequest,
    input: &CreateReviewComment,
    path: &str,
    start: u32,
    end: u32,
) -> Result<Placement, Error> {
    let repo = RepoRef::Id(pull.issue.repository);
    if !in_diff(ctx, pull, path, input.side).await? {
        return Err(Error::invalid("path", pull_codes::NOT_IN_DIFF));
    }
    match input.side {
        DiffSide::Old => {
            let base = pull
                .merge_base
                .clone()
                .ok_or_else(|| Error::invalid("side", pull_codes::NO_MERGE_BASE))?;
            let snapshot = read_snapshot(ctx, actor, repo, &base, path, start, end).await?;
            Ok(Placement {
                head: pull.head_commit.clone(),
                original_commit: base.clone(),
                anchor_commit: base,
                start,
                end,
                outdated: false,
                snapshot,
            })
        }
        DiffSide::New => {
            let original = match input.commit.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                Some(commit) => super::query::members(ctx, pull, "commit", &[commit])
                    .await?
                    .remove(0),
                None => pull.head_commit.clone(),
            };
            let snapshot = read_snapshot(ctx, actor, repo, &original, path, start, end).await?;
            let (mut s, mut e, mut outdated) = (start, end, false);
            if original != pull.head_commit {
                let changes = review_anchor::file_changes(
                    ctx,
                    pull.issue.repository,
                    &original,
                    &pull.head_commit,
                    &[path.to_owned()],
                )
                .await
                .map_err(|err| git_error(pull.issue.repository, "map a comment to the head", err))?;
                let moved = match changes.get(path) {
                    None | Some(FileChange::Unchanged) => Some((start, end)),
                    Some(FileChange::Hunks(hunks)) => review_anchor::map_range(hunks, start, end),
                    Some(FileChange::Gone) => None,
                };
                match moved {
                    Some((ms, me)) => (s, e) = (ms, me),
                    None => outdated = true,
                }
            }
            Ok(Placement {
                head: pull.head_commit.clone(),
                original_commit: original,
                anchor_commit: pull.head_commit.clone(),
                start: s,
                end: e,
                outdated,
                snapshot,
            })
        }
    }
}

/// The review a new comment goes to inside the command: the named pending one, the actor's own pending
/// one, or (`None`) none: the comment is published at once.
async fn target_review(
    uow: &mut UnitOfWork,
    issue: IssueId,
    user: UserId,
    named: Option<ReviewId>,
) -> Result<Option<store::ReviewRow>, Error> {
    match named {
        Some(id) => Ok(Some(own_pending(uow, issue, id, user).await?)),
        None => Ok(store::pending_of(uow.tx(), issue, user).await?),
    }
}

/// Adds an inline comment, starting a thread.
///
/// Errors: `NotFound` (also a review that is not the actor's pending one), `Unauthenticated`, `Forbidden`
/// (also: no read access to the code unit); `Conflict` `repository_archived`, `conversation_locked`,
/// `not_open`, `head_changed` (the head moved while the comment was prepared: try again); `Invalid` on
/// `body`, `path` (`not_in_diff`, `not_text`, `invalid`), `line` (`out_of_range`, `invalid`), `side`
/// (`no_merge_base`), `commit` (`not_in_pull`, `unknown`, `invalid`); `DeadlineExceeded`. Publishes
/// `Event::PullReviewSubmitted` for a comment published at once.
pub async fn create_review_comment(
    ctx: &Ctx,
    actor: &Actor,
    input: CreateReviewComment,
) -> Result<ReviewThread, Error> {
    let pull = super::get_pull_request(ctx, actor, input.pull.clone()).await?;
    let mut v = Validation::new();
    v.check("body", comment_check(&input.body));
    let start = input.start_line.unwrap_or(input.line);
    v.check(
        "line",
        if input.line == 0 || start == 0 || start > input.line {
            Err(codes::INVALID)
        } else if input.line - start + 1 > RANGE_MAX_LINES {
            Err(codes::TOO_LONG)
        } else {
            Ok(())
        },
    );
    let path = code::path_of(&input.path)?;
    if path.is_empty() {
        v.check("path", Err(codes::REQUIRED));
    }
    v.finish()?;
    // The permission first: whoever may not take part learns nothing from the git work.
    {
        let mut resolver = access::Resolver::new(ctx, actor);
        let (granted, row, pull_row) = read_pull(ctx, &mut resolver, &input.pull).await?;
        policy::take_part(actor, &granted, Unit::PullRequests, row.is_locked)?;
        require_open(&row, &pull_row)?;
    }
    code::authorize(ctx, actor, &RepoRef::Id(pull.issue.repository)).await?;
    let placed = place(ctx, actor, &pull, &input, &path, start, input.line).await?;

    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, pull_row) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    let user = policy::take_part(actor, &granted, Unit::PullRequests, row.is_locked)?;
    require_open(&row, &pull_row)?;
    if pull_row.head_commit != placed.head
        || (input.side == DiffSide::Old
            && pull_row.merge_base.as_deref() != Some(placed.anchor_commit.as_str()))
    {
        return Err(Error::conflict(pull_codes::HEAD_CHANGED));
    }
    let now = uow.now();
    let review = target_review(&mut uow, row.id, user, input.review).await?;
    let thread = store::insert_thread(
        uow.tx(),
        &store::NewThread {
            issue_id: row.id,
            path: &path,
            side: input.side.as_db(),
            original_commit: &placed.original_commit,
            original_start: start,
            original_end: input.line,
            anchor_commit: &placed.anchor_commit,
            start_line: placed.start,
            end_line: placed.end,
            outdated: placed.outdated,
            context_first_line: placed.snapshot.first_line,
            context: &placed.snapshot.lines.join("\n"),
            now,
        },
    )
    .await?;
    let single = review.is_none();
    let review = match review {
        Some(review) => review,
        None => {
            let id = store::insert_review(uow.tx(), row.id, user, &pull_row.head_commit, now).await?;
            store::get_review(uow.tx(), row.id, id)
                .await?
                .ok_or(Error::Internal)?
        }
    };
    store::insert_comment(
        uow.tx(),
        &store::NewComment {
            issue_id: row.id,
            thread_id: thread,
            review_id: Some(review.id),
            author_id: user,
            body: &input.body,
            commit_id: &pull_row.head_commit,
            now,
        },
    )
    .await?;
    if single {
        publish_review(
            &mut uow,
            &granted,
            &row,
            &pull_row,
            &review,
            ReviewState::Commented,
            "",
            user,
        )
        .await?;
    }
    let row_thread = store::get_thread(uow.tx(), row.id, thread)
        .await?
        .ok_or(Error::Internal)?;
    let comments = store::comments_of_threads(uow.tx(), &[row_thread.id], Some(user)).await?;
    let view = views(vec![row_thread], comments).remove(0);
    uow.commit().await?;
    Ok(view)
}

fn comment_check(body: &str) -> Result<(), &'static str> {
    if body.trim().is_empty() {
        Err(codes::REQUIRED)
    } else {
        issues::check_body(body)
    }
}

// ---------------------------------------------------------------------------------------------------
// Replying

/// Input of [`reply_to_thread`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReplyToThread {
    /// The pull request.
    pub pull: IssueRef,
    /// The thread.
    pub thread: ReviewThreadId,
    /// The pending review to collect the reply; default: the actor's pending review, else the reply is
    /// published at once.
    #[serde(default)]
    pub review: Option<ReviewId>,
    /// The text (user content, not blank).
    pub body: String,
}

/// The thread inside a command, if the actor sees it.
async fn visible_thread(
    uow: &mut UnitOfWork,
    issue: IssueId,
    thread: ReviewThreadId,
    viewer: Option<UserId>,
) -> Result<ThreadRow, Error> {
    let row = store::get_thread(uow.tx(), issue, thread)
        .await?
        .ok_or(Error::NotFound)?;
    if !store::thread_visible(uow.tx(), thread, viewer).await? {
        return Err(Error::NotFound);
    }
    Ok(row)
}

/// Adds a comment to a thread, also on a closed or merged pull request.
///
/// Errors: `NotFound` (also a thread the actor does not see, a review that is not their pending one),
/// `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `conversation_locked`; `Invalid` on
/// `body`. Publishes `Event::PullThreadReplied` for a reply published at once.
pub async fn reply_to_thread(ctx: &Ctx, actor: &Actor, input: ReplyToThread) -> Result<ReviewThread, Error> {
    let mut v = Validation::new();
    v.check("body", comment_check(&input.body));
    v.finish()?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, pull_row) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    let user = policy::take_part(actor, &granted, Unit::PullRequests, row.is_locked)?;
    let thread = visible_thread(&mut uow, row.id, input.thread, Some(user)).await?;
    let now = uow.now();
    let review = target_review(&mut uow, row.id, user, input.review).await?;
    let comment = store::insert_comment(
        uow.tx(),
        &store::NewComment {
            issue_id: row.id,
            thread_id: thread.id,
            review_id: review.as_ref().map(|r| r.id),
            author_id: user,
            body: &input.body,
            commit_id: &pull_row.head_commit,
            now,
        },
    )
    .await?;
    if review.is_none() {
        publish_reply(&mut uow, &granted, &row, thread.id, comment, user, &input.body).await?;
    }
    let comments = store::comments_of_threads(uow.tx(), &[thread.id], Some(user)).await?;
    let view = views(vec![thread], comments).remove(0);
    uow.commit().await?;
    Ok(view)
}

/// The timeline entry, the mentions and the event of a reply published at once.
async fn publish_reply(
    uow: &mut UnitOfWork,
    granted: &Authorized,
    row: &IssueRow,
    thread: ReviewThreadId,
    comment: ReviewCommentId,
    user: UserId,
    body: &str,
) -> Result<(), Error> {
    let now = uow.now();
    let comment_text = comment.get().to_string();
    let entry = store::insert_entry(
        uow.tx(),
        &store::NewReviewEntry {
            issue_id: row.id,
            kind: kinds::REVIEW_REPLY,
            actor_id: Some(user),
            body,
            new_value: Some(&comment_text),
            review_id: None,
            thread_id: Some(thread),
            subject_user_id: None,
            team_id: None,
            now,
        },
    )
    .await?;
    cove_store::issues::touch(uow.tx(), row.id, 0, now).await?;
    mentions::record_mentions(
        uow,
        granted.row(),
        &mentions::Text {
            issue: row.id,
            number: row.number,
            unit: Unit::PullRequests,
            comment: Some(entry),
            text: body,
            author: Some(user),
            replace: false,
        },
    )
    .await?;
    uow.publish(Event::PullThreadReplied(PullThreadChange::new(
        IssueChange::new(row.repository_id, row.id, row.number),
        thread,
        Some(entry),
    )));
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Resolving

/// Input of [`resolve_thread`] and [`reopen_thread`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ThreadRef {
    /// The pull request.
    pub pull: IssueRef,
    /// The thread.
    pub thread: ReviewThreadId,
}

async fn set_resolved(
    ctx: &Ctx,
    actor: &Actor,
    input: ThreadRef,
    resolve: bool,
) -> Result<ReviewThread, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, _pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    let user = policy::participate(actor, &granted, Unit::PullRequests)?;
    let thread = visible_thread(&mut uow, row.id, input.thread, Some(user)).await?;
    let root = store::root_author(uow.tx(), thread.id).await?;
    let may = root == Some(user)
        || row.author_id == Some(user)
        || granted.level().allows(Unit::PullRequests) == Some(crate::actor::Access::Write);
    if !may {
        return Err(Error::Forbidden);
    }
    let now = uow.now();
    let changed = store::set_resolved(uow.tx(), thread.id, resolve.then_some((Some(user), now))).await?;
    if changed {
        cove_store::issues::touch(uow.tx(), row.id, 0, now).await?;
        let change = PullThreadChange::new(
            IssueChange::new(row.repository_id, row.id, row.number),
            thread.id,
            None,
        );
        uow.publish(if resolve {
            Event::PullThreadResolved(change)
        } else {
            Event::PullThreadReopened(change)
        });
    }
    let fresh = store::get_thread(uow.tx(), row.id, thread.id)
        .await?
        .ok_or(Error::Internal)?;
    let comments = store::comments_of_threads(uow.tx(), &[fresh.id], Some(user)).await?;
    let view = views(vec![fresh], comments).remove(0);
    uow.commit().await?;
    Ok(view)
}

/// Resolves a thread: the author of its first comment, the author of the pull request, writers of the
/// unit. Resolving a resolved thread changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`. Publishes
/// `Event::PullThreadResolved` when it changed.
pub async fn resolve_thread(ctx: &Ctx, actor: &Actor, input: ThreadRef) -> Result<ReviewThread, Error> {
    set_resolved(ctx, actor, input, true).await
}

/// Reopens a resolved thread (same rules as [`resolve_thread`]).
///
/// Errors: as for [`resolve_thread`]. Publishes `Event::PullThreadReopened` when it changed.
pub async fn reopen_thread(ctx: &Ctx, actor: &Actor, input: ThreadRef) -> Result<ReviewThread, Error> {
    set_resolved(ctx, actor, input, false).await
}

// ---------------------------------------------------------------------------------------------------
// Reading

/// Which threads a list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadFilter {
    /// All.
    #[default]
    All,
    /// Not resolved.
    Unresolved,
    /// Resolved.
    Resolved,
    /// Outdated.
    Outdated,
}

/// Input of [`list_review_threads`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ListReviewThreads {
    /// The pull request.
    pub pull: IssueRef,
    /// Which threads.
    #[serde(default)]
    pub filter: ThreadFilter,
    /// Only threads of this path.
    #[serde(default)]
    pub path: Option<String>,
}

/// The threads of a pull request the actor sees (everything published, plus the comments of their own
/// pending review), oldest first, one page at a time.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_review_threads(
    ctx: &Ctx,
    actor: &Actor,
    input: ListReviewThreads,
    page: PageRequest,
) -> Result<Page<ReviewThread>, Error> {
    let after: Option<i64> = page.cursor.as_ref().map(|c| c.decode(THREADS_LIST)).transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _pull) = read_pull(ctx, &mut resolver, &input.pull).await?;
    let limit = page.limit();
    let viewer = actor.user_id();
    let rows = store::list_threads(
        ctx.store().reader(),
        row.id,
        viewer,
        match input.filter {
            ThreadFilter::All => StoreFilter::All,
            ThreadFilter::Unresolved => StoreFilter::Unresolved,
            ThreadFilter::Resolved => StoreFilter::Resolved,
            ThreadFilter::Outdated => StoreFilter::Outdated,
        },
        input.path.as_deref(),
        after.map(ReviewThreadId::new),
        limit + 1,
    )
    .await?;
    let ids: Vec<ReviewThreadId> = rows.iter().map(|t| t.id).collect();
    let comments = store::comments_of_threads(ctx.store().reader(), &ids, viewer).await?;
    let items = views(rows, comments);
    Ok(Page::from_probe(
        items,
        limit,
        |t| Cursor::encode(THREADS_LIST, &t.id.get()),
        |t| t,
    ))
}

/// One thread of a pull request, if the actor sees it.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_review_thread(ctx: &Ctx, actor: &Actor, input: ThreadRef) -> Result<ReviewThread, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _pull) = read_pull(ctx, &mut resolver, &input.pull).await?;
    let thread = store::get_thread(ctx.store().reader(), row.id, input.thread)
        .await?
        .ok_or(Error::NotFound)?;
    if !store::thread_visible(ctx.store().reader(), thread.id, actor.user_id()).await? {
        return Err(Error::NotFound);
    }
    let comments = store::comments_of_threads(ctx.store().reader(), &[thread.id], actor.user_id()).await?;
    Ok(views(vec![thread], comments).remove(0))
}
