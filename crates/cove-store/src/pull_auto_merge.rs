//! The schedules of auto-merge (migration `0135_pull_auto_merge.sql`, E11.28).
//!
//! The rows only. When a schedule is due and what a merge needs is decided in `cove_core::pulls`.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A schedule as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct AutoMergeRow {
    /// The pull request.
    pub issue_id: IssueId,
    /// Who scheduled it.
    pub scheduled_by: UserId,
    /// The merge style (`None`: the repository's default).
    pub style: Option<String>,
    /// The subject line of the merge commit.
    pub title: Option<String>,
    /// The body of the merge commit.
    pub message: Option<String>,
    /// Delete the head branch with the merge.
    #[sqlx(try_from = "Flag")]
    pub delete_branch: bool,
    /// A push to the head does not cancel the schedule.
    #[sqlx(try_from = "Flag")]
    pub keep_on_push: bool,
    /// The head the schedule was made for.
    pub head_commit: String,
    /// When it was scheduled.
    pub created_at: Timestamp,
    /// The code of the blocker the last attempt found.
    pub last_blocker: Option<String>,
    /// When the last attempt was.
    pub last_attempt: Option<Timestamp>,
}

/// What [`upsert`] stores.
#[derive(Clone, Copy, Debug)]
pub struct NewAutoMerge<'a> {
    /// The pull request.
    pub issue_id: IssueId,
    /// Who schedules it.
    pub scheduled_by: UserId,
    /// The style.
    pub style: Option<&'a str>,
    /// The subject line.
    pub title: Option<&'a str>,
    /// The body.
    pub message: Option<&'a str>,
    /// Delete the head branch.
    pub delete_branch: bool,
    /// Keep the schedule on a push.
    pub keep_on_push: bool,
    /// The head now.
    pub head_commit: &'a str,
    /// When.
    pub now: Timestamp,
}

/// Stores a schedule, replacing an earlier one of the pull request.
pub async fn upsert(tx: &mut WriteTx, new: &NewAutoMerge<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO pull_auto_merges (issue_id, scheduled_by, style, title, message, delete_branch, \
         keep_on_push, head_commit, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (issue_id) DO UPDATE SET scheduled_by = excluded.scheduled_by, style = excluded.style, \
         title = excluded.title, message = excluded.message, delete_branch = excluded.delete_branch, \
         keep_on_push = excluded.keep_on_push, head_commit = excluded.head_commit, \
         created_at = excluded.created_at, last_blocker = NULL, last_attempt = NULL",
    )
    .bind(new.issue_id)
    .bind(new.scheduled_by)
    .bind(new.style)
    .bind(new.title)
    .bind(new.message)
    .bind(flag(new.delete_branch))
    .bind(flag(new.keep_on_push))
    .bind(new.head_commit)
    .bind(new.now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The schedule of a pull request.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Option<AutoMergeRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT issue_id, scheduled_by, style, title, message, delete_branch, keep_on_push, \
             head_commit, created_at, last_blocker, last_attempt FROM pull_auto_merges WHERE issue_id = $1",
    )
    .bind(issue)
    .fetch_optional(executor)
    .await?)
}

/// Removes the schedule of a pull request. Returns whether there was one.
pub async fn delete(tx: &mut WriteTx, issue: IssueId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM pull_auto_merges WHERE issue_id = $1")
        .bind(issue)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Remembers what the last attempt found in the way.
pub async fn note_attempt(
    tx: &mut WriteTx,
    issue: IssueId,
    blocker: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE pull_auto_merges SET last_blocker = $2, last_attempt = $3 WHERE issue_id = $1")
        .bind(issue)
        .bind(blocker)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// The scheduled pull requests of `repo` whose tracked head is `commit` (open ones only).
pub async fn scheduled_with_head<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    commit: &str,
) -> Result<Vec<IssueId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT a.issue_id FROM pull_auto_merges a JOIN pull_requests p ON p.issue_id = a.issue_id \
         WHERE p.repository_id = $1 AND p.head_commit = $2 AND p.merged_at IS NULL ORDER BY a.issue_id LIMIT 200",
    )
    .bind(repo)
    .bind(commit)
    .fetch_all(executor)
    .await?)
}

/// The scheduled pull requests among `issues`.
pub async fn scheduled_among<'e>(
    executor: impl Executor<'e, Database = Db>,
    issues: &[IssueId],
) -> Result<Vec<IssueId>, StoreError> {
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let mut query =
        sqlx::QueryBuilder::<Db>::new("SELECT issue_id FROM pull_auto_merges WHERE issue_id IN (");
    let mut list = query.separated(", ");
    for id in issues {
        list.push_bind(*id);
    }
    query.push(") ORDER BY issue_id");
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// Remembers the head the schedule follows (after a push that kept it).
pub async fn set_head(tx: &mut WriteTx, issue: IssueId, head: &str) -> Result<(), StoreError> {
    sqlx::query("UPDATE pull_auto_merges SET head_commit = $2 WHERE issue_id = $1")
        .bind(issue)
        .bind(head)
        .execute(tx)
        .await?;
    Ok(())
}
