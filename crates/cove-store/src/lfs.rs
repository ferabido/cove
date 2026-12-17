//! The table `lfs_objects` (migration `0160_lfs_objects.sql`): which Git LFS objects a repository holds.
//!
//! The bytes are not here: an object is named by its SHA-256 (the LFS "oid") and lives in the object store.
//! Who may read or write is decided in `cove-core`.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// An object of a repository.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LfsObjectRow {
    /// The repository.
    pub repository_id: RepoId,
    /// The oid (SHA-256, lowercase hexadecimal).
    pub oid: String,
    /// The size in bytes.
    pub size: i64,
    /// When the repository first received it.
    pub created_at: Timestamp,
}

/// Records that `repo` holds the object. Returns whether the row is new (a second upload of the same
/// object changes nothing).
pub async fn insert(
    tx: &mut WriteTx,
    repo: RepoId,
    oid: &str,
    size: i64,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO lfs_objects (repository_id, oid, size, created_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (repository_id, oid) DO NOTHING",
    )
    .bind(repo)
    .bind(oid)
    .bind(size)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The object `oid` of a repository.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    oid: &str,
) -> Result<Option<LfsObjectRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT repository_id, oid, size, created_at FROM lfs_objects WHERE repository_id = $1 AND oid = $2",
    )
    .bind(repo)
    .bind(oid)
    .fetch_optional(executor)
    .await?)
}

/// Which of `oids` the repository holds, with their sizes.
pub async fn get_many<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    oids: &[String],
) -> Result<Vec<LfsObjectRow>, StoreError> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT repository_id, oid, size, created_at FROM lfs_objects WHERE repository_id = ",
    );
    query.push_bind(repo).push(" AND oid IN (");
    let mut separated = query.separated(", ");
    for oid in oids {
        separated.push_bind(oid.as_str());
    }
    query.push(")");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The objects of a repository by oid after `after` (exclusive), at most `limit`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<LfsObjectRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT repository_id, oid, size, created_at FROM lfs_objects WHERE repository_id = $1 \
         AND oid > $2 ORDER BY oid LIMIT $3",
    )
    .bind(repo)
    .bind(after.unwrap_or(""))
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// The number of objects and their total size in bytes, for the quota and the settings page.
pub async fn totals<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<(i64, i64), StoreError> {
    Ok(
        sqlx::query_as("SELECT count(*), COALESCE(sum(size), 0) FROM lfs_objects WHERE repository_id = $1")
            .bind(repo)
            .fetch_one(executor)
            .await?,
    )
}

/// Removes the row of an object from a repository. Returns whether there was one.
pub async fn delete(tx: &mut WriteTx, repo: RepoId, oid: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM lfs_objects WHERE repository_id = $1 AND oid = $2")
        .bind(repo)
        .bind(oid)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether any repository holds the object `oid`.
pub async fn oid_in_use<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    oid: &str,
) -> Result<bool, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM lfs_objects WHERE oid = $1)")
            .bind(oid)
            .fetch_one(executor)
            .await?,
    )
}

/// Copies every row of `from` to `to` (a fork starts with the objects of its origin). Returns how many.
pub async fn copy_all(tx: &mut WriteTx, from: RepoId, to: RepoId, now: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query(
        "INSERT INTO lfs_objects (repository_id, oid, size, created_at) \
         SELECT $2, oid, size, $3 FROM lfs_objects WHERE repository_id = $1 \
         ON CONFLICT (repository_id, oid) DO NOTHING",
    )
    .bind(from)
    .bind(to)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}
/// A file lock.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LfsLockRow {
    /// The id (the lock id of the protocol is its decimal text).
    pub id: i64,
    /// The repository.
    pub repository_id: RepoId,
    /// The locked path, as git writes it (slashes, no leading slash).
    pub path: String,
    /// Who holds the lock; `None` when the account is gone.
    pub owner_id: Option<UserId>,
    /// The reference the client named when it locked (may be empty).
    pub ref_name: String,
    /// When it was locked.
    pub created_at: Timestamp,
}

macro_rules! lock_columns {
    () => {
        "id, repository_id, path, owner_id, ref_name, created_at"
    };
}

/// Locks `path`. A path that is locked already is [`StoreError::Conflict`]; use [`lock_by_path`] to see who
/// holds it.
pub async fn lock(
    tx: &mut WriteTx,
    repo: RepoId,
    path: &str,
    owner: UserId,
    ref_name: &str,
    now: Timestamp,
) -> Result<LfsLockRow, StoreError> {
    let row = sqlx::query_as(concat!("INSERT INTO lfs_locks (repository_id, path, owner_id, ref_name, created_at) VALUES ($1, $2, $3, $4, $5) RETURNING ", lock_columns!()))
    .bind(repo)
    .bind(path)
    .bind(owner)
    .bind(ref_name)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(row)
}

/// The lock on `path`.
pub async fn lock_by_path<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    path: &str,
) -> Result<Option<LfsLockRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        lock_columns!(),
        " FROM lfs_locks WHERE repository_id = $1 AND path = $2"
    ))
    .bind(repo)
    .bind(path)
    .fetch_optional(executor)
    .await?)
}

/// The lock `id` of a repository.
pub async fn lock_by_id<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    id: i64,
) -> Result<Option<LfsLockRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        lock_columns!(),
        " FROM lfs_locks WHERE repository_id = $1 AND id = $2"
    ))
    .bind(repo)
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// The locks of a repository by id after `after` (exclusive), at most `limit`; `path` narrows to one path.
pub async fn locks<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    path: Option<&str>,
    after: i64,
    limit: u32,
) -> Result<Vec<LfsLockRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(concat!(
        "SELECT ",
        lock_columns!(),
        " FROM lfs_locks WHERE repository_id = "
    ));
    query.push_bind(repo).push(" AND id > ").push_bind(after);
    if let Some(path) = path {
        query.push(" AND path = ").push_bind(path.to_owned());
    }
    query.push(" ORDER BY id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Removes a lock. Returns whether there was one.
pub async fn unlock(tx: &mut WriteTx, repo: RepoId, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM lfs_locks WHERE repository_id = $1 AND id = $2")
        .bind(repo)
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The locks that hold one of `paths` (for the check of a push), at most `limit`.
pub async fn locks_on_paths<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    paths: &[String],
    limit: u32,
) -> Result<Vec<LfsLockRow>, StoreError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Sqlite>::new(concat!(
        "SELECT ",
        lock_columns!(),
        " FROM lfs_locks WHERE repository_id = "
    ));
    query.push_bind(repo).push(" AND path IN (");
    let mut separated = query.separated(", ");
    for path in paths {
        separated.push_bind(path.as_str());
    }
    query.push(") ORDER BY id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// How many locks a repository has.
pub async fn lock_count<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM lfs_locks WHERE repository_id = $1")
            .bind(repo)
            .fetch_one(executor)
            .await?,
    )
}

/// The repositories that hold at least one object.
pub async fn repositories<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
) -> Result<Vec<RepoId>, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT DISTINCT repository_id FROM lfs_objects ORDER BY repository_id")
            .fetch_all(executor)
            .await?,
    )
}
