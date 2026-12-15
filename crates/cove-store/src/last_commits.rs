//! The table `last_commit_cache` (migration `0060_last_commit_cache.sql`, E07.6): last-commit maps by
//! repository, commit and directory. Rows are immutable; only `last_used_at` moves. The size cap evicts
//! the least recently used rows. What the maps mean is decided in `cove-core` (`last_commits`); this module
//! stores and finds opaque `entries` text. Deleting a repository drops its rows (foreign key).

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Space the row needs besides its text, for the size estimate (keys, indexes, row header).
const ROW_OVERHEAD: i64 = 96;

/// How many rows one eviction step reads.
const EVICT_BATCH: i64 = 256;

/// A cached map as stored.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct CachedMap {
    /// The entries as the caller wrote them (JSON text).
    pub entries: String,
    /// When the row was last read through [`touch`] (or created).
    pub last_used_at: Timestamp,
}

/// What an eviction removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Evicted {
    /// Rows deleted.
    pub rows: u64,
    /// Their estimated size.
    pub bytes: i64,
}

/// The map of `dir` at `commit` in `repo`, if cached.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    commit: &str,
    dir: &str,
) -> Result<Option<CachedMap>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT entries, last_used_at FROM last_commit_cache \
         WHERE repository_id = $1 AND commit_id = $2 AND dir_path = $3",
    )
    .bind(repo)
    .bind(commit)
    .bind(dir)
    .fetch_optional(executor)
    .await?)
}

/// Stores a map. Immutable: a row that exists stays as it is and `false` is returned (two requests may
/// compute the same map at once; both results are equal). A missing repository is
/// [`StoreError::ForeignKey`].
pub async fn insert(
    tx: &mut WriteTx,
    repo: RepoId,
    commit: &str,
    dir: &str,
    entries: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let size = i64::try_from(entries.len() + dir.len() + commit.len()).unwrap_or(i64::MAX) + ROW_OVERHEAD;
    let done = sqlx::query(
        "INSERT INTO last_commit_cache \
         (repository_id, commit_id, dir_path, entries, size_bytes, created_at, last_used_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $6) \
         ON CONFLICT (repository_id, commit_id, dir_path) DO NOTHING",
    )
    .bind(repo)
    .bind(commit)
    .bind(dir)
    .bind(entries)
    .bind(size)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Marks the row as used at `now` (the eviction order). A missing row is ignored.
pub async fn touch(
    tx: &mut WriteTx,
    repo: RepoId,
    commit: &str,
    dir: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE last_commit_cache SET last_used_at = $4 \
         WHERE repository_id = $1 AND commit_id = $2 AND dir_path = $3 AND last_used_at < $4",
    )
    .bind(repo)
    .bind(commit)
    .bind(dir)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The estimated size of all rows, in bytes. Reads one index only.
pub async fn total_size<'e>(executor: impl Executor<'e, Database = Sqlite>) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0) FROM last_commit_cache")
            .fetch_one(executor)
            .await?,
    )
}

/// The number of rows of `repo`, or of all repositories with `None`.
pub async fn count<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: Option<RepoId>,
) -> Result<i64, StoreError> {
    let query = match repo {
        Some(repo) => {
            sqlx::query_scalar("SELECT COUNT(*) FROM last_commit_cache WHERE repository_id = $1").bind(repo)
        }
        None => sqlx::query_scalar("SELECT COUNT(*) FROM last_commit_cache"),
    };
    Ok(query.fetch_one(executor).await?)
}

/// Deletes the least recently used rows until the estimated size is at most `cap_bytes`.
pub async fn evict_to(tx: &mut WriteTx, cap_bytes: i64) -> Result<Evicted, StoreError> {
    let mut total: i64 = total_size(&mut *tx).await?;
    let mut evicted = Evicted::default();
    while total > cap_bytes {
        let batch: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT repository_id, commit_id, dir_path, size_bytes FROM last_commit_cache \
             ORDER BY last_used_at, created_at, repository_id, commit_id, dir_path LIMIT $1",
        )
        .bind(EVICT_BATCH)
        .fetch_all(&mut *tx)
        .await?;
        if batch.is_empty() {
            break;
        }
        for (repo, commit, dir, size) in batch {
            if total <= cap_bytes {
                break;
            }
            sqlx::query(
                "DELETE FROM last_commit_cache \
                 WHERE repository_id = $1 AND commit_id = $2 AND dir_path = $3",
            )
            .bind(repo)
            .bind(commit)
            .bind(dir)
            .execute(&mut *tx)
            .await?;
            total -= size;
            evicted.rows += 1;
            evicted.bytes += size;
        }
    }
    Ok(evicted)
}
