//! The `action_caches` table (migration `0167_action_caches.sql`).

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::store::WriteTx;
use crate::time::Timestamp;

const COLUMNS: &str =
    "id, repository_id, key, version, size, complete, blob_sha256, staging_path, created_at, used_at";

/// A cache entry as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CacheRow {
    /// The id.
    pub id: i64,
    /// The repository.
    pub repository_id: RepoId,
    /// The key (lower case).
    pub key: String,
    /// The version (a hash the toolkit makes of the paths and compression).
    pub version: String,
    /// The size.
    pub size: i64,
    /// Committed.
    pub complete: bool,
    /// The object of the content (when complete).
    pub blob_sha256: Option<String>,
    /// The file being filled (when not complete).
    pub staging_path: Option<String>,
    /// Reserved.
    pub created_at: Timestamp,
    /// Last written or read.
    pub used_at: Timestamp,
}

/// Reserves an entry.
pub async fn reserve(
    tx: &mut WriteTx,
    repository: RepoId,
    key: &str,
    version: &str,
    size: i64,
    staging_path: &str,
    now: Timestamp,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO action_caches (repository_id, key, version, size, complete, staging_path, created_at, \
         used_at) VALUES ($1, $2, $3, $4, 0, $5, $6, $6) RETURNING id",
    )
    .bind(repository)
    .bind(key)
    .bind(version)
    .bind(size)
    .bind(staging_path)
    .bind(now)
    .fetch_one(tx)
    .await?)
}

/// One entry of a repository.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    id: i64,
) -> Result<Option<CacheRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_caches WHERE repository_id = ")
        .push_bind(repository)
        .push(" AND id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The newest complete entry of the version with exactly this key.
pub async fn find_exact<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    key: &str,
    version: &str,
) -> Result<Option<CacheRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_caches WHERE complete = 1 AND repository_id = ")
        .push_bind(repository)
        .push(" AND version = ")
        .push_bind(version.to_owned())
        .push(" AND key = ")
        .push_bind(key.to_owned())
        .push(" ORDER BY created_at DESC, id DESC LIMIT 1");
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The newest complete entry of the version whose key starts with `prefix`.
pub async fn find_prefix<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    prefix: &str,
    version: &str,
) -> Result<Option<CacheRow>, StoreError> {
    let escaped = prefix
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_caches WHERE complete = 1 AND repository_id = ")
        .push_bind(repository)
        .push(" AND version = ")
        .push_bind(version.to_owned())
        .push(" AND key LIKE ")
        .push_bind(format!("{escaped}%"))
        .push(" ESCAPE '\\' ORDER BY created_at DESC, id DESC LIMIT 1");
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Marks an entry as read or written now.
pub async fn touch(tx: &mut WriteTx, id: i64, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_caches SET used_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Completes an entry with its object and size.
pub async fn commit(
    tx: &mut WriteTx,
    id: i64,
    blob: &str,
    size: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_caches SET complete = 1, blob_sha256 = $2, size = $3, staging_path = NULL, \
         used_at = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(blob)
    .bind(size)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes an entry; returns its staging file when it had one.
pub async fn delete(tx: &mut WriteTx, id: i64) -> Result<Option<String>, StoreError> {
    let path: Option<Option<String>> =
        sqlx::query_scalar("SELECT staging_path FROM action_caches WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM action_caches WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(path.flatten())
}

/// The entries of a repository, least recently used first.
pub async fn list_by_use<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    limit: u32,
) -> Result<Vec<CacheRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_caches WHERE repository_id = ")
        .push_bind(repository)
        .push(" ORDER BY used_at, id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The entries of a repository, newest first (by id, below `before`).
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    before: Option<i64>,
    limit: u32,
) -> Result<Vec<CacheRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_caches WHERE complete = 1 AND repository_id = ")
        .push_bind(repository);
    if let Some(before) = before {
        query.push(" AND id < ").push_bind(before);
    }
    query.push(" ORDER BY id DESC LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Entries not used since `before` (complete ones) and reservations never committed since `stale_before`.
pub async fn unused<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    before: Timestamp,
    stale_before: Timestamp,
    limit: u32,
) -> Result<Vec<CacheRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_caches WHERE (complete = 1 AND used_at < ")
        .push_bind(before)
        .push(") OR (complete = 0 AND used_at < ")
        .push_bind(stale_before)
        .push(") ORDER BY used_at LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The number and size of the complete entries of a repository (all repositories when `None`).
pub async fn usage<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: Option<RepoId>,
) -> Result<(i64, i64), StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new(
        "SELECT count(*), COALESCE(sum(size), 0) FROM action_caches WHERE complete = 1",
    );
    if let Some(repository) = repository {
        query.push(" AND repository_id = ").push_bind(repository);
    }
    Ok(query.build_query_as().fetch_one(executor).await?)
}

/// The repositories that have entries, for the size limit's cleanup.
pub async fn repositories_with_caches<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    after: RepoId,
    limit: u32,
) -> Result<Vec<RepoId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT repository_id FROM action_caches WHERE repository_id > $1 ORDER BY repository_id LIMIT $2",
    )
    .bind(after)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}
