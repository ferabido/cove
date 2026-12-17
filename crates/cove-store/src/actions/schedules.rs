//! The `action_schedules` table (migration `0169_action_schedules.sql`): the cron entries of the workflows
//! of a repository's default branch, with the next time each one is due.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A cron entry of a workflow.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ScheduleRow {
    /// The id.
    pub id: i64,
    /// The repository.
    pub repository_id: RepoId,
    /// The workflow file.
    pub workflow_file: String,
    /// The cron expression as written.
    pub cron: String,
    /// When it is due next.
    pub next_run_at: Timestamp,
}

/// Replaces the entries of `repository` with `entries` (file, cron, first due time). An entry that exists
/// keeps its due time.
pub async fn replace(
    tx: &mut WriteTx,
    repository: RepoId,
    entries: &[(String, String, Timestamp)],
) -> Result<(), StoreError> {
    let existing: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT id, workflow_file, cron FROM action_schedules WHERE repository_id = $1")
            .bind(repository)
            .fetch_all(&mut *tx)
            .await?;
    for (id, file, cron) in &existing {
        if !entries.iter().any(|(f, c, _)| f == file && c == cron) {
            sqlx::query("DELETE FROM action_schedules WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
    }
    for (file, cron, next) in entries {
        sqlx::query(
            "INSERT INTO action_schedules (repository_id, workflow_file, cron, next_run_at) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (repository_id, workflow_file, cron) DO NOTHING",
        )
        .bind(repository)
        .bind(file)
        .bind(cron)
        .bind(next)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// The entries due at `now`, oldest first.
pub async fn due<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    now: Timestamp,
    limit: i64,
) -> Result<Vec<ScheduleRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, repository_id, workflow_file, cron, next_run_at FROM action_schedules \
         WHERE next_run_at <= $1 ORDER BY next_run_at, id LIMIT $2",
    )
    .bind(now)
    .bind(limit)
    .fetch_all(executor)
    .await?)
}

/// The entries of a repository.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
) -> Result<Vec<ScheduleRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, repository_id, workflow_file, cron, next_run_at FROM action_schedules \
         WHERE repository_id = $1 ORDER BY workflow_file, cron",
    )
    .bind(repository)
    .fetch_all(executor)
    .await?)
}

/// Sets when an entry is due next.
pub async fn set_next(tx: &mut WriteTx, id: i64, next: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_schedules SET next_run_at = $2 WHERE id = $1")
        .bind(id)
        .bind(next)
        .execute(tx)
        .await?;
    Ok(())
}

/// Removes all entries of a repository.
pub async fn clear(tx: &mut WriteTx, repository: RepoId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM action_schedules WHERE repository_id = $1")
        .bind(repository)
        .execute(tx)
        .await?;
    Ok(())
}

/// The text of a comment (a timeline entry of kind `comment`).
pub async fn comment_body<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: crate::ids::CommentId,
) -> Result<Option<(String, Option<crate::ids::UserId>)>, StoreError> {
    Ok(
        sqlx::query_as("SELECT body, author_id FROM issue_timeline WHERE id = $1 AND kind = 'comment'")
            .bind(id)
            .fetch_optional(executor)
            .await?,
    )
}
