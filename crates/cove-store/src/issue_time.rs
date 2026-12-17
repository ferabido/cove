//! Time tracking (migration `0043_time_tracking.sql`): stopwatches, tracked times, estimates and
//! totals. Rules live in `cove-core`; this module stores and finds rows.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, MilestoneId, TimeEntryId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A running stopwatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct StopwatchRow {
    /// The issue.
    pub issue_id: IssueId,
    /// The user.
    pub user_id: UserId,
    /// When it was started.
    pub started_at: Timestamp,
}

/// The running stopwatch of a user, `None` when there is none.
pub async fn stopwatch_of_user<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Option<StopwatchRow>, StoreError> {
    Ok(
        sqlx::query_as("SELECT issue_id, user_id, started_at FROM issue_stopwatches WHERE user_id = $1")
            .bind(user)
            .fetch_optional(executor)
            .await?,
    )
}

/// Starts a stopwatch. [`StoreError`] (a constraint) when the user has one running.
pub async fn start_stopwatch(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO issue_stopwatches (issue_id, user_id, started_at) VALUES ($1, $2, $3)")
        .bind(issue)
        .bind(user)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Removes the stopwatch of `user` on `issue`; `false` when there was none.
pub async fn delete_stopwatch(tx: &mut WriteTx, issue: IssueId, user: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM issue_stopwatches WHERE issue_id = $1 AND user_id = $2")
        .bind(issue)
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Tracked time as stored, with the user's names.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TimeRow {
    /// The id.
    pub id: TimeEntryId,
    /// The issue.
    pub issue_id: IssueId,
    /// Who spent it; `None` when the account is gone.
    pub user_id: Option<UserId>,
    /// The user's name.
    pub user_name: Option<String>,
    /// The user's display name.
    pub user_display_name: Option<String>,
    /// The seconds.
    pub seconds: i64,
    /// When it was entered.
    pub created_at: Timestamp,
}

macro_rules! time_columns {
    () => {
        "t.id, t.issue_id, t.user_id, u.name AS user_name, u.display_name AS user_display_name, \
         t.seconds, t.created_at FROM issue_tracked_times t LEFT JOIN users u ON u.id = t.user_id"
    };
}

/// Stores tracked time.
pub async fn insert_time(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    seconds: i64,
    now: Timestamp,
) -> Result<TimeEntryId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO issue_tracked_times (issue_id, user_id, seconds, created_at) \
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(issue)
    .bind(user)
    .bind(seconds)
    .bind(now)
    .fetch_one(tx)
    .await?)
}

/// One entry of an issue.
pub async fn get_time<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    id: TimeEntryId,
) -> Result<Option<TimeRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        time_columns!(),
        " WHERE t.issue_id = $1 AND t.id = $2"
    ))
    .bind(issue)
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// Removes an entry.
pub async fn delete_time(tx: &mut WriteTx, id: TimeEntryId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM issue_tracked_times WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// The entries of an issue, newest first, after `before` (the cursor).
pub async fn list_times<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    before: Option<TimeEntryId>,
    limit: u32,
) -> Result<Vec<TimeRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(concat!("SELECT ", time_columns!(), " WHERE t.issue_id = "));
    query.push_bind(issue);
    if let Some(before) = before {
        query.push(" AND t.id < ").push_bind(before);
    }
    query
        .push(" ORDER BY t.id DESC LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The sum of the entries of an issue, their number and the estimate, in one query.
pub async fn totals<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
) -> Result<(i64, i64, i64), StoreError> {
    Ok(sqlx::query_as(
        "SELECT COALESCE((SELECT sum(seconds) FROM issue_tracked_times WHERE issue_id = $1), 0), \
         (SELECT count(*) FROM issue_tracked_times WHERE issue_id = $1), \
         COALESCE((SELECT time_estimate_seconds FROM issues WHERE id = $1), 0)",
    )
    .bind(issue)
    .fetch_one(executor)
    .await?)
}

/// What each user spent on an issue: `(user, name, display name, seconds)`, most first.
pub async fn spent_by_user<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<(Option<UserId>, Option<String>, Option<String>, i64)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT t.user_id, u.name, u.display_name, sum(t.seconds) AS total FROM issue_tracked_times t \
         LEFT JOIN users u ON u.id = t.user_id WHERE t.issue_id = $1 GROUP BY t.user_id \
         ORDER BY total DESC, t.user_id LIMIT $2",
    )
    .bind(issue)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// The estimate of an issue in seconds (0: none).
pub async fn estimate<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT time_estimate_seconds FROM issues WHERE id = $1")
            .bind(issue)
            .fetch_optional(executor)
            .await?
            .unwrap_or(0),
    )
}

/// Sets the estimate of an issue.
pub async fn set_estimate(tx: &mut WriteTx, issue: IssueId, seconds: i64) -> Result<(), StoreError> {
    sqlx::query("UPDATE issues SET time_estimate_seconds = $2 WHERE id = $1")
        .bind(issue)
        .bind(seconds)
        .execute(tx)
        .await?;
    Ok(())
}

/// The estimates and the spent time of the issues in a milestone: `(estimate, spent)` in seconds.
pub async fn milestone_totals<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    milestone: MilestoneId,
) -> Result<(i64, i64), StoreError> {
    Ok(sqlx::query_as(
        "SELECT COALESCE((SELECT sum(time_estimate_seconds) FROM issues WHERE milestone_id = $1), 0), \
         COALESCE((SELECT sum(t.seconds) FROM issue_tracked_times t JOIN issues i ON i.id = t.issue_id \
         WHERE i.milestone_id = $1), 0)",
    )
    .bind(milestone)
    .fetch_one(executor)
    .await?)
}

/// A tracked time with the place of its issue.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct UserTimeRow {
    /// The id.
    pub id: TimeEntryId,
    /// The issue.
    pub issue_id: IssueId,
    /// The seconds.
    pub seconds: i64,
    /// When it was entered.
    pub created_at: Timestamp,
    /// The repository of the issue.
    pub repository_id: crate::ids::RepoId,
    /// The number of the issue in its repository.
    pub number: i64,
}

/// The time `user` entered on any issue, newest first, after the entry `before` (the cursor), between
/// `since` (inclusive) and `until` (exclusive); at most `limit`.
pub async fn list_times_of_user<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    before: Option<TimeEntryId>,
    limit: u32,
) -> Result<Vec<UserTimeRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT t.id, t.issue_id, t.seconds, t.created_at, i.repository_id, i.number \
         FROM issue_tracked_times t JOIN issues i ON i.id = t.issue_id WHERE t.user_id = ",
    );
    query.push_bind(user);
    if let Some(since) = since {
        query.push(" AND t.created_at >= ").push_bind(since);
    }
    if let Some(until) = until {
        query.push(" AND t.created_at < ").push_bind(until);
    }
    if let Some(before) = before {
        query.push(" AND t.id < ").push_bind(before);
    }
    query
        .push(" ORDER BY t.id DESC LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
