//! Reviews, inline comment threads and review requests of pull requests (migrations
//! `0072_pull_reviews.sql`, `0073_pull_review_threads.sql`, `0074_pull_review_requests.sql`,
//! `0075_review_timeline.sql`).
//!
//! The rows only; what a state means, who may do what and which timeline entries exist is decided in
//! `cove_core::pulls` (`reviews.rs`, `review_comments.rs`, `review_requests.rs`, `review_anchor.rs`).
//! **Visibility** of the content of a pending review is a condition of the queries: a comment whose
//! review is pending is seen by the reviewer only (`visible_to`).

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId, ReviewCommentId, ReviewId, ReviewThreadId, TeamId, TimelineId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

// ---------------------------------------------------------------------------------------------------
// Reviews

const REVIEW_SELECT: &str = "SELECT r.id, r.issue_id, r.reviewer_id, u.name AS reviewer_name, \
     u.display_name AS reviewer_display_name, r.state, r.body, r.commit_id, r.created_at, r.updated_at, \
     r.submitted_at, r.timeline_id, r.dismissed_at, r.dismissed_by_id, d.name AS dismissed_by_name, \
     d.display_name AS dismissed_by_display_name, r.dismissed_message, r.dismissed_reason, \
     (SELECT COUNT(*) FROM pull_review_comments c WHERE c.review_id = r.id) AS comment_count \
     FROM pull_reviews r LEFT JOIN users u ON u.id = r.reviewer_id LEFT JOIN users d ON d.id = r.dismissed_by_id";

/// A review as stored, with the names of the reviewer and of who dismissed it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ReviewRow {
    /// The id.
    pub id: ReviewId,
    /// The pull request.
    pub issue_id: IssueId,
    /// The reviewer; `None` when the account is gone.
    pub reviewer_id: Option<UserId>,
    /// Their name.
    pub reviewer_name: Option<String>,
    /// Their display name.
    pub reviewer_display_name: Option<String>,
    /// `pending`, `approved`, `changes_requested` or `commented`.
    pub state: String,
    /// The text of the review.
    pub body: String,
    /// The head commit the review was started on (submission: the one it is about).
    pub commit_id: String,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// When it was submitted; `None` while pending.
    pub submitted_at: Option<Timestamp>,
    /// The timeline entry of the submission.
    pub timeline_id: Option<TimelineId>,
    /// When it was dismissed.
    pub dismissed_at: Option<Timestamp>,
    /// Who dismissed it; `None`: the server (a stale approval) or an account that is gone.
    pub dismissed_by_id: Option<UserId>,
    /// Their name.
    pub dismissed_by_name: Option<String>,
    /// Their display name.
    pub dismissed_by_display_name: Option<String>,
    /// The message of the dismissal.
    pub dismissed_message: Option<String>,
    /// `manual` or `stale`.
    pub dismissed_reason: Option<String>,
    /// The number of inline comments the review collected.
    pub comment_count: i64,
}

/// Starts a pending review. [`StoreError::Conflict`] when the reviewer has one on this pull request.
pub async fn insert_review(
    tx: &mut WriteTx,
    issue: IssueId,
    reviewer: UserId,
    commit: &str,
    now: Timestamp,
) -> Result<ReviewId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO pull_reviews (issue_id, reviewer_id, state, commit_id, created_at, updated_at) \
         VALUES ($1, $2, 'pending', $3, $4, $4) RETURNING id",
    )
    .bind(issue)
    .bind(reviewer)
    .bind(commit)
    .bind(now)
    .fetch_one(tx)
    .await?)
}

/// The review `id` of the pull request `issue`.
pub async fn get_review<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    id: ReviewId,
) -> Result<Option<ReviewRow>, StoreError> {
    let sql = format!("{REVIEW_SELECT} WHERE r.issue_id = $1 AND r.id = $2");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .bind(id)
        .fetch_optional(executor)
        .await?)
}

/// The pending review of `reviewer` on the pull request `issue`.
pub async fn pending_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    reviewer: UserId,
) -> Result<Option<ReviewRow>, StoreError> {
    let sql = format!("{REVIEW_SELECT} WHERE r.issue_id = $1 AND r.reviewer_id = $2 AND r.state = 'pending'");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .bind(reviewer)
        .fetch_optional(executor)
        .await?)
}

/// Submits a pending review with its verdict and text at `now`.
pub async fn submit_review(
    tx: &mut WriteTx,
    id: ReviewId,
    state: &str,
    body: &str,
    commit: &str,
    timeline: TimelineId,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE pull_reviews SET state = $2, body = $3, commit_id = $4, timeline_id = $5, submitted_at = $6, \
         updated_at = $6 WHERE id = $1 AND state = 'pending'",
    )
    .bind(id)
    .bind(state)
    .bind(body)
    .bind(commit)
    .bind(timeline)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// A review created and submitted in one step (a single inline comment, a review without a pending
/// phase).
pub async fn insert_submitted_review(
    tx: &mut WriteTx,
    issue: IssueId,
    reviewer: UserId,
    commit: &str,
    now: Timestamp,
) -> Result<ReviewId, StoreError> {
    // The state is written by `submit_review` right after (the pending state keeps the unique index honest
    // while the rows are being made).
    insert_review(tx, issue, reviewer, commit, now).await
}

/// Deletes a pending review with its comments (and the threads only it started).
pub async fn delete_pending_review(tx: &mut WriteTx, id: ReviewId) -> Result<(), StoreError> {
    // Threads whose only comments belong to this review.
    sqlx::query(
        "DELETE FROM pull_review_threads WHERE id IN (SELECT c.thread_id FROM pull_review_comments c \
         WHERE c.review_id = $1) AND NOT EXISTS (SELECT 1 FROM pull_review_comments o \
         WHERE o.thread_id = pull_review_threads.id AND o.review_id IS NOT $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM pull_reviews WHERE id = $1 AND state = 'pending'")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Dismisses a submitted review at `now`.
pub async fn dismiss_review(
    tx: &mut WriteTx,
    id: ReviewId,
    by: Option<UserId>,
    message: &str,
    reason: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE pull_reviews SET dismissed_at = $2, dismissed_by_id = $3, dismissed_message = $4, \
         dismissed_reason = $5, updated_at = $2 WHERE id = $1 AND dismissed_at IS NULL",
    )
    .bind(id)
    .bind(now)
    .bind(by)
    .bind(message)
    .bind(reason)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The submitted reviews of a pull request, newest first (at most `limit`): all of them, dismissed ones
/// included.
pub async fn submitted_reviews<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<ReviewRow>, StoreError> {
    let sql = format!(
        "{REVIEW_SELECT} WHERE r.issue_id = $1 AND r.state <> 'pending' \
         ORDER BY r.submitted_at DESC, r.id DESC LIMIT $2"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .bind(i64::from(limit))
        .fetch_all(executor)
        .await?)
}

/// The reviews `viewer` may see (the submitted ones and their own pending one), oldest first after
/// `after`.
pub async fn list_reviews<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    viewer: Option<UserId>,
    after: Option<ReviewId>,
    limit: u32,
) -> Result<Vec<ReviewRow>, StoreError> {
    let sql = format!(
        "{REVIEW_SELECT} WHERE r.issue_id = $1 AND (r.state <> 'pending' OR r.reviewer_id = $2) \
         AND r.id > $3 ORDER BY r.id LIMIT $4"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .bind(viewer)
        .bind(after.map_or(0, ReviewId::get))
        .bind(i64::from(limit))
        .fetch_all(executor)
        .await?)
}

/// The approvals of a pull request that are not dismissed.
pub async fn live_approvals<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Vec<ReviewRow>, StoreError> {
    let sql = format!(
        "{REVIEW_SELECT} WHERE r.issue_id = $1 AND r.state = 'approved' AND r.dismissed_at IS NULL ORDER BY r.id"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .fetch_all(executor)
        .await?)
}

/// Whether stale approvals are dismissed on a push (the repository setting).
pub async fn get_dismiss_stale<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<bool, StoreError> {
    let flag: Option<Flag> =
        sqlx::query_scalar("SELECT pull_dismiss_stale_approvals FROM repositories WHERE id = $1")
            .bind(repo)
            .fetch_optional(executor)
            .await?;
    Ok(flag.is_some_and(|flag| flag.0))
}

/// Stores the setting "dismiss stale approvals" as a change at `now`.
pub async fn set_dismiss_stale(
    tx: &mut WriteTx,
    repo: RepoId,
    on: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET pull_dismiss_stale_approvals = $2, updated_at = $3 WHERE id = $1",
    )
    .bind(repo)
    .bind(flag(on))
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Appends a timeline entry of a review (`review_submitted`, `review_dismissed`, `review_reply`,
/// `review_requested`, `review_request_removed`).
#[derive(Clone, Copy, Debug)]
pub struct NewReviewEntry<'a> {
    /// The pull request.
    pub issue_id: IssueId,
    /// The kind.
    pub kind: &'a str,
    /// Who did it.
    pub actor_id: Option<UserId>,
    /// The text of the entry.
    pub body: &'a str,
    /// Kind-specific value.
    pub new_value: Option<&'a str>,
    /// The review.
    pub review_id: Option<ReviewId>,
    /// The thread.
    pub thread_id: Option<ReviewThreadId>,
    /// The user the entry is about.
    pub subject_user_id: Option<UserId>,
    /// The team the entry is about.
    pub team_id: Option<TeamId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Writes the entry.
pub async fn insert_entry(tx: &mut WriteTx, e: &NewReviewEntry<'_>) -> Result<TimelineId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, new_value, review_id, thread_id, \
         subject_user_id, team_id, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10) \
         RETURNING id",
    )
    .bind(e.issue_id)
    .bind(e.kind)
    .bind(e.actor_id)
    .bind(e.body)
    .bind(e.new_value)
    .bind(e.review_id)
    .bind(e.thread_id)
    .bind(e.subject_user_id)
    .bind(e.team_id)
    .bind(e.now)
    .fetch_one(tx)
    .await?)
}

// ---------------------------------------------------------------------------------------------------
// Threads and comments

const THREAD_SELECT: &str = "SELECT t.id, t.issue_id, t.path, t.side, t.original_commit, t.original_start, \
     t.original_end, t.anchor_commit, t.start_line, t.end_line, t.outdated, t.context_first_line, t.context, \
     t.created_at, t.resolved_at, t.resolved_by_id, ru.name AS resolved_by_name, \
     ru.display_name AS resolved_by_display_name FROM pull_review_threads t \
     LEFT JOIN users ru ON ru.id = t.resolved_by_id";

/// A thread as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ThreadRow {
    /// The id.
    pub id: ReviewThreadId,
    /// The pull request.
    pub issue_id: IssueId,
    /// The path on the side of the thread.
    pub path: String,
    /// `old` or `new`.
    pub side: String,
    /// The commit the thread was made on.
    pub original_commit: String,
    /// The first line there.
    pub original_start: i64,
    /// The last line there.
    pub original_end: i64,
    /// The commit the current lines refer to.
    pub anchor_commit: String,
    /// The first line now (the last known one while outdated).
    pub start_line: i64,
    /// The last line now.
    pub end_line: i64,
    /// The lines are gone.
    #[sqlx(try_from = "Flag")]
    pub outdated: bool,
    /// The line number of the first line of `context`.
    pub context_first_line: i64,
    /// The snapshot of the code, lines joined by line feeds.
    pub context: String,
    /// Creation time.
    pub created_at: Timestamp,
    /// When it was resolved.
    pub resolved_at: Option<Timestamp>,
    /// Who resolved it.
    pub resolved_by_id: Option<UserId>,
    /// Their name.
    pub resolved_by_name: Option<String>,
    /// Their display name.
    pub resolved_by_display_name: Option<String>,
}

/// A new thread for [`insert_thread`].
#[derive(Clone, Copy, Debug)]
pub struct NewThread<'a> {
    /// The pull request.
    pub issue_id: IssueId,
    /// The path.
    pub path: &'a str,
    /// `old` or `new`.
    pub side: &'a str,
    /// The commit the lines were chosen on.
    pub original_commit: &'a str,
    /// The first line there.
    pub original_start: u32,
    /// The last line there.
    pub original_end: u32,
    /// The commit the current lines refer to.
    pub anchor_commit: &'a str,
    /// The first line now.
    pub start_line: u32,
    /// The last line now.
    pub end_line: u32,
    /// The lines are gone already.
    pub outdated: bool,
    /// The number of the first line of the snapshot.
    pub context_first_line: u32,
    /// The snapshot.
    pub context: &'a str,
    /// Creation time.
    pub now: Timestamp,
}

/// Stores a thread.
pub async fn insert_thread(tx: &mut WriteTx, t: &NewThread<'_>) -> Result<ReviewThreadId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO pull_review_threads (issue_id, path, side, original_commit, original_start, original_end, \
         anchor_commit, start_line, end_line, outdated, context_first_line, context, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) RETURNING id",
    )
    .bind(t.issue_id)
    .bind(t.path)
    .bind(t.side)
    .bind(t.original_commit)
    .bind(i64::from(t.original_start))
    .bind(i64::from(t.original_end))
    .bind(t.anchor_commit)
    .bind(i64::from(t.start_line))
    .bind(i64::from(t.end_line))
    .bind(flag(t.outdated))
    .bind(i64::from(t.context_first_line))
    .bind(t.context)
    .bind(t.now)
    .fetch_one(tx)
    .await?)
}

/// The thread `id` of the pull request `issue`, whatever `viewer` may see (the caller checks
/// [`thread_visible`]).
pub async fn get_thread<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    id: ReviewThreadId,
) -> Result<Option<ThreadRow>, StoreError> {
    let sql = format!("{THREAD_SELECT} WHERE t.issue_id = $1 AND t.id = $2");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .bind(id)
        .fetch_optional(executor)
        .await?)
}

/// The condition "comment `c` (with its review `rv`) is visible to the bound `viewer`".
const VISIBLE: &str = "(c.review_id IS NULL OR rv.state <> 'pending' OR rv.reviewer_id = ";

/// Whether `viewer` sees at least one comment of the thread.
pub async fn thread_visible<'e>(
    executor: impl Executor<'e, Database = Db>,
    thread: ReviewThreadId,
    viewer: Option<UserId>,
) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM pull_review_comments c LEFT JOIN pull_reviews rv ON rv.id = c.review_id \
         WHERE c.thread_id = $1 AND {VISIBLE}$2))"
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(thread)
        .bind(viewer)
        .fetch_one(executor)
        .await?)
}

/// Which threads a list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadFilter {
    /// All.
    #[default]
    All,
    /// Not resolved.
    Unresolved,
    /// Resolved.
    Resolved,
    /// The lines are gone.
    Outdated,
}

/// The threads `viewer` sees, by id after `after`, at most `limit`.
pub async fn list_threads<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    viewer: Option<UserId>,
    filter: ThreadFilter,
    path: Option<&str>,
    after: Option<ReviewThreadId>,
    limit: u32,
) -> Result<Vec<ThreadRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(THREAD_SELECT);
    query.push(" WHERE t.issue_id = ").push_bind(issue);
    match filter {
        ThreadFilter::All => {}
        ThreadFilter::Unresolved => {
            query.push(" AND t.resolved_at IS NULL");
        }
        ThreadFilter::Resolved => {
            query.push(" AND t.resolved_at IS NOT NULL");
        }
        ThreadFilter::Outdated => {
            query.push(" AND t.outdated = 1");
        }
    }
    if let Some(path) = path {
        query.push(" AND t.path = ").push_bind(path.to_owned());
    }
    if let Some(after) = after {
        query.push(" AND t.id > ").push_bind(after);
    }
    query
        .push(
            " AND EXISTS (SELECT 1 FROM pull_review_comments c LEFT JOIN pull_reviews rv ON rv.id = c.review_id \
             WHERE c.thread_id = t.id AND ",
        )
        .push(VISIBLE)
        .push_bind(viewer)
        .push(")) ORDER BY t.id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The threads of a pull request that are not outdated, to move their anchors (at most `limit`).
pub async fn active_threads<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<ThreadRow>, StoreError> {
    let sql = format!("{THREAD_SELECT} WHERE t.issue_id = $1 AND t.outdated = 0 ORDER BY t.id LIMIT $2");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .bind(i64::from(limit))
        .fetch_all(executor)
        .await?)
}

/// Whether a pull request has any thread that is not outdated (the cheap check before work with git).
pub async fn has_active_threads<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pull_review_threads WHERE issue_id = $1 AND outdated = 0)",
    )
    .bind(issue)
    .fetch_one(executor)
    .await?)
}

/// Moves the anchor of a thread, if it still refers to `expected_commit`. Returns whether it did.
pub async fn move_anchor(
    tx: &mut WriteTx,
    thread: ReviewThreadId,
    expected_commit: &str,
    anchor_commit: &str,
    start: u32,
    end: u32,
    outdated: bool,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE pull_review_threads SET anchor_commit = $3, start_line = $4, end_line = $5, outdated = $6 \
         WHERE id = $1 AND anchor_commit = $2",
    )
    .bind(thread)
    .bind(expected_commit)
    .bind(anchor_commit)
    .bind(i64::from(start))
    .bind(i64::from(end))
    .bind(flag(outdated))
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Resolves (`by` and `now`) or reopens (`None`) a thread. Returns whether the state changed.
pub async fn set_resolved(
    tx: &mut WriteTx,
    thread: ReviewThreadId,
    resolved: Option<(Option<UserId>, Timestamp)>,
) -> Result<bool, StoreError> {
    let done = match resolved {
        Some((by, at)) => {
            sqlx::query(
                "UPDATE pull_review_threads SET resolved_at = $2, resolved_by_id = $3 \
                 WHERE id = $1 AND resolved_at IS NULL",
            )
            .bind(thread)
            .bind(at)
            .bind(by)
            .execute(tx)
            .await?
        }
        None => {
            sqlx::query(
                "UPDATE pull_review_threads SET resolved_at = NULL, resolved_by_id = NULL \
                 WHERE id = $1 AND resolved_at IS NOT NULL",
            )
            .bind(thread)
            .execute(tx)
            .await?
        }
    };
    Ok(done.rows_affected() > 0)
}

const COMMENT_SELECT: &str = "SELECT c.id, c.issue_id, c.thread_id, c.review_id, c.author_id, \
     u.name AS author_name, u.display_name AS author_display_name, c.body, c.commit_id, c.created_at, \
     c.updated_at, c.edited_at, COALESCE(rv.state = 'pending', FALSE) AS pending \
     FROM pull_review_comments c LEFT JOIN users u ON u.id = c.author_id \
     LEFT JOIN pull_reviews rv ON rv.id = c.review_id";

/// An inline comment as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CommentRow {
    /// The id.
    pub id: ReviewCommentId,
    /// The pull request.
    pub issue_id: IssueId,
    /// The thread.
    pub thread_id: ReviewThreadId,
    /// The review that collected it; `None`: published at once.
    pub review_id: Option<ReviewId>,
    /// The author; `None` when the account is gone.
    pub author_id: Option<UserId>,
    /// Their name.
    pub author_name: Option<String>,
    /// Their display name.
    pub author_display_name: Option<String>,
    /// The text.
    pub body: String,
    /// The head commit when it was written.
    pub commit_id: String,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// The last edit.
    pub edited_at: Option<Timestamp>,
    /// Its review is still pending.
    #[sqlx(try_from = "Flag")]
    pub pending: bool,
}

/// A new comment for [`insert_comment`].
#[derive(Clone, Copy, Debug)]
pub struct NewComment<'a> {
    /// The pull request.
    pub issue_id: IssueId,
    /// The thread.
    pub thread_id: ReviewThreadId,
    /// The review that collects it.
    pub review_id: Option<ReviewId>,
    /// The author.
    pub author_id: UserId,
    /// The text.
    pub body: &'a str,
    /// The head commit.
    pub commit_id: &'a str,
    /// Creation time.
    pub now: Timestamp,
}

/// Stores a comment.
pub async fn insert_comment(tx: &mut WriteTx, c: &NewComment<'_>) -> Result<ReviewCommentId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO pull_review_comments (issue_id, thread_id, review_id, author_id, body, commit_id, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7) RETURNING id",
    )
    .bind(c.issue_id)
    .bind(c.thread_id)
    .bind(c.review_id)
    .bind(c.author_id)
    .bind(c.body)
    .bind(c.commit_id)
    .bind(c.now)
    .fetch_one(tx)
    .await?)
}

/// The comments of the threads `threads` that `viewer` sees, oldest first.
pub async fn comments_of_threads<'e>(
    executor: impl Executor<'e, Database = Db>,
    threads: &[ReviewThreadId],
    viewer: Option<UserId>,
) -> Result<Vec<CommentRow>, StoreError> {
    if threads.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(COMMENT_SELECT);
    query.push(" WHERE c.thread_id IN (");
    let mut ids = query.separated(", ");
    for id in threads {
        ids.push_bind(*id);
    }
    query
        .push(") AND ")
        .push(VISIBLE)
        .push_bind(viewer)
        .push(") ORDER BY c.id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The comments the reviews `reviews` collected, oldest first (the reviews are submitted: no viewer
/// check).
pub async fn comments_of_reviews<'e>(
    executor: impl Executor<'e, Database = Db>,
    reviews: &[ReviewId],
) -> Result<Vec<CommentRow>, StoreError> {
    if reviews.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(COMMENT_SELECT);
    query.push(" WHERE c.review_id IN (");
    let mut ids = query.separated(", ");
    for id in reviews {
        ids.push_bind(*id);
    }
    query.push(") ORDER BY c.id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The comments of the threads `threads` that belong to no review (replies published at once), as far as
/// `ids` names them: one comment by id.
pub async fn get_comment<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    id: ReviewCommentId,
) -> Result<Option<CommentRow>, StoreError> {
    let sql = format!("{COMMENT_SELECT} WHERE c.issue_id = $1 AND c.id = $2");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .bind(id)
        .fetch_optional(executor)
        .await?)
}

/// The comments `ids` name, in one query.
pub async fn comments_by_ids<'e>(
    executor: impl Executor<'e, Database = Db>,
    ids: &[ReviewCommentId],
) -> Result<Vec<CommentRow>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(COMMENT_SELECT);
    query.push(" WHERE c.id IN (");
    let mut list = query.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    query.push(")");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The reviews `ids` name, in one query.
pub async fn reviews_by_ids<'e>(
    executor: impl Executor<'e, Database = Db>,
    ids: &[ReviewId],
) -> Result<Vec<ReviewRow>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(REVIEW_SELECT);
    query.push(" WHERE r.id IN (");
    let mut list = query.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    query.push(")");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The threads of `ids`, in one query.
pub async fn threads_by_ids<'e>(
    executor: impl Executor<'e, Database = Db>,
    ids: &[ReviewThreadId],
) -> Result<Vec<ThreadRow>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(THREAD_SELECT);
    query.push(" WHERE t.id IN (");
    let mut list = query.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    query.push(") ORDER BY t.id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The id of the first (root) comment of a thread and its author.
pub async fn root_author<'e>(
    executor: impl Executor<'e, Database = Db>,
    thread: ReviewThreadId,
) -> Result<Option<UserId>, StoreError> {
    Ok(sqlx::query_scalar::<_, Option<UserId>>(
        "SELECT author_id FROM pull_review_comments WHERE thread_id = $1 ORDER BY id LIMIT 1",
    )
    .bind(thread)
    .fetch_optional(executor)
    .await?
    .flatten())
}

// ---------------------------------------------------------------------------------------------------
// Review requests

/// A review request with the names of who and by whom.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RequestRow {
    /// The id.
    pub id: i64,
    /// The pull request.
    pub issue_id: IssueId,
    /// The requested user.
    pub user_id: Option<UserId>,
    /// Their name.
    pub user_name: Option<String>,
    /// Their display name.
    pub user_display_name: Option<String>,
    /// The requested team.
    pub team_id: Option<TeamId>,
    /// Its name.
    pub team_name: Option<String>,
    /// Who asked.
    pub requested_by_id: Option<UserId>,
    /// Creation time.
    pub created_at: Timestamp,
}

const REQUEST_SELECT: &str = "SELECT q.id, q.issue_id, q.user_id, u.name AS user_name, \
     u.display_name AS user_display_name, q.team_id, t.name AS team_name, q.requested_by_id, q.created_at \
     FROM pull_review_requests q LEFT JOIN users u ON u.id = q.user_id LEFT JOIN teams t ON t.id = q.team_id";

/// Requests a review from a user. Returns whether the request is new (`false`: it exists).
pub async fn add_user_request(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    by: Option<UserId>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO pull_review_requests (issue_id, user_id, requested_by_id, created_at) \
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(issue)
    .bind(user)
    .bind(by)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Requests a review from a team. Returns whether the request is new.
pub async fn add_team_request(
    tx: &mut WriteTx,
    issue: IssueId,
    team: TeamId,
    by: Option<UserId>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO pull_review_requests (issue_id, team_id, requested_by_id, created_at) \
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(issue)
    .bind(team)
    .bind(by)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Takes back the request for a user; returns whether there was one.
pub async fn remove_user_request(tx: &mut WriteTx, issue: IssueId, user: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM pull_review_requests WHERE issue_id = $1 AND user_id = $2")
        .bind(issue)
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Takes back the request for a team; returns whether there was one.
pub async fn remove_team_request(tx: &mut WriteTx, issue: IssueId, team: TeamId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM pull_review_requests WHERE issue_id = $1 AND team_id = $2")
        .bind(issue)
        .bind(team)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Ends the requests a review of `user` answers: theirs and those of the teams they are in. Returns
/// how many ended.
pub async fn answer_requests(tx: &mut WriteTx, issue: IssueId, user: UserId) -> Result<u64, StoreError> {
    let done = sqlx::query(
        "DELETE FROM pull_review_requests WHERE issue_id = $1 AND (user_id = $2 OR team_id IN \
         (SELECT team_id FROM team_members WHERE user_id = $2))",
    )
    .bind(issue)
    .bind(user)
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}

/// The open requests of a pull request, oldest first.
pub async fn list_requests<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Vec<RequestRow>, StoreError> {
    let sql = format!("{REQUEST_SELECT} WHERE q.issue_id = $1 ORDER BY q.id");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(issue)
        .fetch_all(executor)
        .await?)
}

/// Whether a team of `org` covers the repository `repo` with at least read access to the pull requests
/// unit (the owners and admin teams always read it).
pub async fn team_reads_pulls<'e>(
    executor: impl Executor<'e, Database = Db>,
    team: TeamId,
    org: UserId,
    repo: RepoId,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM teams t WHERE t.id = $1 AND t.organization_id = $2 \
         AND (t.role IN ('admin', 'owner') OR t.unit_pull_requests >= 1) \
         AND (t.includes_all_repositories = 1 OR EXISTS (SELECT 1 FROM team_repositories gr \
         WHERE gr.team_id = t.id AND gr.repository_id = $3)))",
    )
    .bind(team)
    .bind(org)
    .bind(repo)
    .fetch_one(executor)
    .await?)
}

// ---------------------------------------------------------------------------------------------------
// List filters

/// The review state a list of pull requests is filtered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewStateFilter {
    /// At least one live approval and no live change request.
    Approved,
    /// At least one live change request.
    ChangesRequested,
    /// Neither (no review has decided yet, or every decision was dismissed).
    ReviewRequired,
}

/// `EXISTS (...)`: the pull request `i` has a live (latest of its reviewer, not dismissed) review in
/// `state`.
fn push_live_review(query: &mut QueryBuilder<Db>, state: &str) {
    query
        .push("EXISTS (SELECT 1 FROM pull_reviews lr WHERE lr.issue_id = i.id AND lr.state = '")
        .push(state)
        .push(
            "' AND lr.dismissed_at IS NULL AND lr.id = (SELECT lr2.id FROM pull_reviews lr2 \
             WHERE lr2.issue_id = lr.issue_id AND lr2.reviewer_id IS lr.reviewer_id \
             AND lr2.state IN ('approved', 'changes_requested') \
             ORDER BY lr2.submitted_at DESC, lr2.id DESC LIMIT 1))",
        );
}

/// The condition for a [`ReviewStateFilter`], for a query over `issues i`.
pub(crate) fn push_review_state(query: &mut QueryBuilder<Db>, state: ReviewStateFilter) {
    query.push(" AND ");
    match state {
        ReviewStateFilter::ChangesRequested => push_live_review(query, "changes_requested"),
        ReviewStateFilter::Approved => {
            push_live_review(query, "approved");
            query.push(" AND NOT ");
            push_live_review(query, "changes_requested");
        }
        ReviewStateFilter::ReviewRequired => {
            query.push("NOT ");
            push_live_review(query, "approved");
            query.push(" AND NOT ");
            push_live_review(query, "changes_requested");
        }
    }
}

/// The condition "a review is requested from `user` or from a team they are in", for a query over
/// `issues i`.
pub(crate) fn push_requested_from(query: &mut QueryBuilder<Db>, user: UserId) {
    query
        .push(
            " AND EXISTS (SELECT 1 FROM pull_review_requests rq WHERE rq.issue_id = i.id AND \
             (rq.user_id = ",
        )
        .push_bind(user)
        .push(" OR rq.team_id IN (SELECT tm.team_id FROM team_members tm WHERE tm.user_id = ")
        .push_bind(user)
        .push(")))");
}
