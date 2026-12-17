//! Dependencies between issues and the per-repository settings of the issues unit (migration
//! `0042_issue_dependencies.sql`). Rules (who may, cycles refused, the closing rule) live in
//! `cove-core`; this module stores and finds rows.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// An issue on one side of a dependency, with where it is.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct DependencyRow {
    /// The issue.
    pub id: IssueId,
    /// Its repository.
    pub repository_id: RepoId,
    /// The owner of the repository.
    pub owner_name: String,
    /// The repository.
    pub repository_name: String,
    /// The number.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: String,
    /// The title.
    pub title: String,
    /// Closed.
    #[sqlx(try_from = "Flag")]
    pub is_closed: bool,
}

macro_rules! columns {
    () => {
        "SELECT i.id, i.repository_id, u.name AS owner_name, r.name AS repository_name, i.number, \
         i.kind, i.title, i.is_closed FROM issues i JOIN repositories r ON r.id = i.repository_id \
         JOIN users u ON u.id = r.owner_id"
    };
}

/// The issues that block `issue`, by repository and number. At most `limit` rows.
pub async fn blockers_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<DependencyRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        columns!(),
        " JOIN issue_dependencies d ON d.blocker_id = i.id WHERE d.issue_id = $1 \
         ORDER BY u.lower_name, r.lower_name, i.number LIMIT $2"
    ))
    .bind(issue)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// The issues `issue` blocks, by repository and number. At most `limit` rows.
pub async fn blocked_by<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<DependencyRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        columns!(),
        " JOIN issue_dependencies d ON d.issue_id = i.id WHERE d.blocker_id = $1 \
         ORDER BY u.lower_name, r.lower_name, i.number LIMIT $2"
    ))
    .bind(issue)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// How many issues block `issue` (`blockers` true) or are blocked by it.
pub async fn count<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    blockers: bool,
) -> Result<i64, StoreError> {
    let sql = if blockers {
        "SELECT count(*) FROM issue_dependencies WHERE issue_id = $1"
    } else {
        "SELECT count(*) FROM issue_dependencies WHERE blocker_id = $1"
    };
    Ok(sqlx::query_scalar(sql).bind(issue).fetch_one(executor).await?)
}

/// How many open issues block `issue`, whoever may see them.
pub async fn open_blockers<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM issue_dependencies d JOIN issues b ON b.id = d.blocker_id \
         WHERE d.issue_id = $1 AND b.is_closed = 0",
    )
    .bind(issue)
    .fetch_one(executor)
    .await?)
}

/// Whether `blocker` blocks `issue` already.
pub async fn exists<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    blocker: IssueId,
) -> Result<bool, StoreError> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM issue_dependencies WHERE issue_id = $1 AND blocker_id = $2")
            .bind(issue)
            .bind(blocker)
            .fetch_optional(executor)
            .await?;
    Ok(found.is_some())
}

/// Whether making `blocker` block `issue` would close a cycle: `issue` blocks `blocker`, directly or
/// through other issues. The walk visits every issue once (a recursive query with `UNION`), so it ends
/// also in data that already holds a cycle.
pub async fn would_cycle<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    blocker: IssueId,
) -> Result<bool, StoreError> {
    let found: Option<i64> = sqlx::query_scalar(
        "WITH RECURSIVE reach (id) AS (\
           SELECT issue_id FROM issue_dependencies WHERE blocker_id = $1 \
           UNION \
           SELECT d.issue_id FROM issue_dependencies d JOIN reach r ON d.blocker_id = r.id) \
         SELECT 1 FROM reach WHERE id = $2 LIMIT 1",
    )
    .bind(issue)
    .bind(blocker)
    .fetch_optional(executor)
    .await?;
    Ok(found.is_some())
}

/// Stores that `blocker` blocks `issue`; `false` when it did already.
pub async fn insert(
    tx: &mut WriteTx,
    issue: IssueId,
    blocker: IssueId,
    by: Option<UserId>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO issue_dependencies (issue_id, blocker_id, created_by, created_at) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (issue_id, blocker_id) DO NOTHING",
    )
    .bind(issue)
    .bind(blocker)
    .bind(by)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Removes the dependency; `false` when there was none.
pub async fn delete(tx: &mut WriteTx, issue: IssueId, blocker: IssueId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM issue_dependencies WHERE issue_id = $1 AND blocker_id = $2")
        .bind(issue)
        .bind(blocker)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

// ---------------------------------------------------------------------------------------------------
// Settings

/// The settings of the issues unit of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SettingsRow {
    /// An issue with open blockers cannot be closed.
    #[sqlx(try_from = "Flag")]
    pub block_close_with_open_blockers: bool,
    /// Time tracking is on.
    #[sqlx(try_from = "Flag")]
    pub time_tracking_enabled: bool,
    /// Only writers of the issues unit track time.
    #[sqlx(try_from = "Flag")]
    pub time_tracking_writers_only: bool,
}

impl Default for SettingsRow {
    fn default() -> Self {
        Self {
            block_close_with_open_blockers: true,
            time_tracking_enabled: true,
            time_tracking_writers_only: true,
        }
    }
}

/// The settings of a repository; the defaults when none were stored.
pub async fn settings<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<SettingsRow, StoreError> {
    let row = sqlx::query_as(
        "SELECT block_close_with_open_blockers, time_tracking_enabled, time_tracking_writers_only \
         FROM issue_repo_settings WHERE repository_id = $1",
    )
    .bind(repo)
    .fetch_optional(executor)
    .await?;
    Ok(row.unwrap_or_default())
}

/// Stores the settings of a repository.
pub async fn set_settings(
    tx: &mut WriteTx,
    repo: RepoId,
    settings: SettingsRow,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO issue_repo_settings (repository_id, block_close_with_open_blockers, \
         time_tracking_enabled, time_tracking_writers_only, updated_at) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (repository_id) DO UPDATE SET \
         block_close_with_open_blockers = excluded.block_close_with_open_blockers, \
         time_tracking_enabled = excluded.time_tracking_enabled, \
         time_tracking_writers_only = excluded.time_tracking_writers_only, updated_at = excluded.updated_at",
    )
    .bind(repo)
    .bind(flag(settings.block_close_with_open_blockers))
    .bind(flag(settings.time_tracking_enabled))
    .bind(flag(settings.time_tracking_writers_only))
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}
