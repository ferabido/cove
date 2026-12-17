//! The table `repository_insights` (migration `0128_insights.sql`, E17.8): the cached statistics of a
//! repository as one JSON document. What it contains is decided in `cove-core` (`insights`).

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A cached row.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct InsightsRow {
    /// The tip the statistics are for (hex).
    pub commit_id: String,
    /// The branch.
    pub branch: String,
    /// When they were computed.
    pub computed_at: Timestamp,
    /// The JSON document.
    pub data: String,
}

/// The cached statistics of a repository.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<Option<InsightsRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT commit_id, branch, computed_at, data FROM repository_insights WHERE repository_id = $1",
    )
    .bind(repo)
    .fetch_optional(executor)
    .await?)
}

/// Stores the statistics, replacing older ones. A missing repository is [`StoreError::ForeignKey`].
pub async fn put(
    tx: &mut WriteTx,
    repo: RepoId,
    commit: &str,
    branch: &str,
    data: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO repository_insights (repository_id, commit_id, branch, computed_at, data) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (repository_id) DO UPDATE SET commit_id = excluded.commit_id, \
         branch = excluded.branch, computed_at = excluded.computed_at, data = excluded.data",
    )
    .bind(repo)
    .bind(commit)
    .bind(branch)
    .bind(now)
    .bind(data)
    .execute(tx)
    .await?;
    Ok(())
}

/// Forgets the statistics of a repository (it has no default branch any more).
pub async fn delete(tx: &mut WriteTx, repo: RepoId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM repository_insights WHERE repository_id = $1")
        .bind(repo)
        .execute(tx)
        .await?;
    Ok(())
}
