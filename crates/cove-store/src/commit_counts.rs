//! The table `commit_count_cache` (migration `0061_commit_count_cache.sql`, E07.3): the number of commits
//! in the history of a commit, per repository and optional path. Rows are immutable. The table holds at
//! most [`MAX_ROWS`] rows; an insert deletes the oldest ones above that. What a count means is decided in
//! `cove-core` (`code::history`); this module stores numbers.

use crate::db::Db;
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The most rows kept.
pub const MAX_ROWS: i64 = 200_000;

/// The cached count of `commit` in `repo`, for `path` (`""`: the whole history).
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    commit: &str,
    path: &str,
) -> Result<Option<u64>, StoreError> {
    let count: Option<i64> = sqlx::query_scalar(
        "SELECT commit_count FROM commit_count_cache \
         WHERE repository_id = $1 AND commit_id = $2 AND path = $3",
    )
    .bind(repo)
    .bind(commit)
    .bind(path)
    .fetch_optional(executor)
    .await?;
    Ok(count.map(|c| u64::try_from(c).unwrap_or(0)))
}

/// Stores a count; a row that exists stays as it is. Deletes the oldest rows above [`MAX_ROWS`]. A missing
/// repository is [`StoreError::ForeignKey`].
pub async fn put(
    tx: &mut WriteTx,
    repo: RepoId,
    commit: &str,
    path: &str,
    count: u64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO commit_count_cache (repository_id, commit_id, path, commit_count, created_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (repository_id, commit_id, path) DO NOTHING",
    )
    .bind(repo)
    .bind(commit)
    .bind(path)
    .bind(i64::try_from(count).unwrap_or(i64::MAX))
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM commit_count_cache WHERE (repository_id, commit_id, path) IN ( \
           SELECT repository_id, commit_id, path FROM commit_count_cache ORDER BY created_at LIMIT \
           MAX(0, (SELECT COUNT(*) FROM commit_count_cache) - $1))",
    )
    .bind(MAX_ROWS)
    .execute(tx)
    .await?;
    Ok(())
}

/// The number of rows, for tests.
pub async fn rows<'e>(executor: impl Executor<'e, Database = Db>) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM commit_count_cache")
        .fetch_one(executor)
        .await?)
}
