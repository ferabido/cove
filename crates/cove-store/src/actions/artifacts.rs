//! The `action_artifacts` and `action_artifact_chunks` tables (migration `0166_action_artifacts.sql`).

use crate::db::Db;
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{ActionRunId, ActionTaskId, RepoId};
use crate::store::WriteTx;
use crate::time::Timestamp;

const COLUMNS: &str = "id, repository_id, run_id, task_id, name, status, blob_sha256, size, block_list, \
     expires_at, created_at, updated_at";

/// An artifact as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ArtifactRow {
    /// The id.
    pub id: i64,
    /// The repository.
    pub repository_id: RepoId,
    /// The run it belongs to.
    pub run_id: ActionRunId,
    /// The task that uploads it.
    pub task_id: ActionTaskId,
    /// The name inside the run.
    pub name: String,
    /// `uploading` or `available`.
    pub status: String,
    /// The object of the content (when available).
    pub blob_sha256: Option<String>,
    /// The size in bytes.
    pub size: i64,
    /// JSON array of block ids in order.
    pub block_list: Option<String>,
    /// When it is removed.
    pub expires_at: Timestamp,
    /// Made.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
}

/// A piece of an upload.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ChunkRow {
    /// The id (the order of arrival).
    pub id: i64,
    /// The artifact.
    pub artifact_id: i64,
    /// The block id, empty for a plain append.
    pub block_id: String,
    /// The size in bytes.
    pub size: i64,
    /// The staging file.
    pub path: String,
}

/// Starts the upload of `name` for `run`: a new row, or the existing one reset (a rerun uploads again).
/// Returns the artifact's id and the chunk files of the earlier upload to remove.
pub async fn begin(
    tx: &mut WriteTx,
    repository: RepoId,
    run: ActionRunId,
    task: ActionTaskId,
    name: &str,
    expires_at: Timestamp,
    now: Timestamp,
) -> Result<(i64, Vec<String>), StoreError> {
    if let Some(old) = get_by_name(&mut *tx, run, name).await? {
        let paths = delete_chunks(tx, old.id).await?;
        sqlx::query(
            "UPDATE action_artifacts SET task_id = $2, status = 'uploading', blob_sha256 = NULL, size = 0, \
             block_list = NULL, expires_at = $3, created_at = $4, updated_at = $4 WHERE id = $1",
        )
        .bind(old.id)
        .bind(task)
        .bind(expires_at)
        .bind(now)
        .execute(tx)
        .await?;
        return Ok((old.id, paths));
    }
    let id = sqlx::query_scalar(
        "INSERT INTO action_artifacts (repository_id, run_id, task_id, name, status, expires_at, created_at, \
         updated_at) VALUES ($1, $2, $3, $4, 'uploading', $5, $6, $6) RETURNING id",
    )
    .bind(repository)
    .bind(run)
    .bind(task)
    .bind(name)
    .bind(expires_at)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok((id, Vec::new()))
}

/// One artifact of a run, by name.
pub async fn get_by_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    run: ActionRunId,
    name: &str,
) -> Result<Option<ArtifactRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_artifacts WHERE run_id = ")
        .push_bind(run)
        .push(" AND name = ")
        .push_bind(name.to_owned());
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// One artifact by id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: i64,
) -> Result<Option<ArtifactRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_artifacts WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The artifacts of a run, by name; only the finished ones when `available_only`.
pub async fn list_for_run<'e>(
    executor: impl Executor<'e, Database = Db>,
    run: ActionRunId,
    available_only: bool,
    limit: u32,
) -> Result<Vec<ArtifactRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_artifacts WHERE run_id = ")
        .push_bind(run);
    if available_only {
        query.push(" AND status = 'available'");
    }
    query.push(" ORDER BY name LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The finished artifacts of a repository, newest first (by id, below `before`).
pub async fn list_for_repository<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    name: Option<&str>,
    before: Option<i64>,
    limit: u32,
) -> Result<Vec<ArtifactRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_artifacts WHERE status = 'available' AND repository_id = ")
        .push_bind(repository);
    if let Some(name) = name {
        query.push(" AND name = ").push_bind(name.to_owned());
    }
    if let Some(before) = before {
        query.push(" AND id < ").push_bind(before);
    }
    query.push(" ORDER BY id DESC LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Stores the block list (JSON array of ids) of an upload.
pub async fn set_block_list(tx: &mut WriteTx, id: i64, list: &str, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_artifacts SET block_list = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(list)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Marks an upload as finished with its object and size.
pub async fn finish(
    tx: &mut WriteTx,
    id: i64,
    blob: &str,
    size: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_artifacts SET status = 'available', blob_sha256 = $2, size = $3, updated_at = $4 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(blob)
    .bind(size)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes an artifact (its chunk rows go with it). Returns the staging files to remove.
pub async fn delete(tx: &mut WriteTx, id: i64) -> Result<Vec<String>, StoreError> {
    let paths = delete_chunks(tx, id).await?;
    sqlx::query("DELETE FROM action_artifacts WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(paths)
}

/// Adds a piece to an upload.
pub async fn add_chunk(
    tx: &mut WriteTx,
    artifact: i64,
    block_id: &str,
    size: i64,
    path: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO action_artifact_chunks (artifact_id, block_id, size, path, created_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(artifact)
    .bind(block_id)
    .bind(size)
    .bind(path)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The pieces of an upload, in the order they arrived.
pub async fn chunks<'e>(
    executor: impl Executor<'e, Database = Db>,
    artifact: i64,
) -> Result<Vec<ChunkRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, artifact_id, block_id, size, path FROM action_artifact_chunks \
         WHERE artifact_id = $1 ORDER BY id",
    )
    .bind(artifact)
    .fetch_all(executor)
    .await?)
}

/// The number of pieces of an upload.
pub async fn chunk_count<'e>(
    executor: impl Executor<'e, Database = Db>,
    artifact: i64,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM action_artifact_chunks WHERE artifact_id = $1")
            .bind(artifact)
            .fetch_one(executor)
            .await?,
    )
}

/// The total size of the pieces of an upload.
pub async fn chunk_bytes<'e>(
    executor: impl Executor<'e, Database = Db>,
    artifact: i64,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar(
            "SELECT COALESCE(sum(size), 0) FROM action_artifact_chunks WHERE artifact_id = $1",
        )
        .bind(artifact)
        .fetch_one(executor)
        .await?,
    )
}

/// Deletes the pieces of an upload and returns their files.
pub async fn delete_chunks(tx: &mut WriteTx, artifact: i64) -> Result<Vec<String>, StoreError> {
    let paths: Vec<String> =
        sqlx::query_scalar("SELECT path FROM action_artifact_chunks WHERE artifact_id = $1")
            .bind(artifact)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM action_artifact_chunks WHERE artifact_id = $1")
        .bind(artifact)
        .execute(tx)
        .await?;
    Ok(paths)
}

/// The artifacts that expire before `now`, oldest first.
pub async fn expired<'e>(
    executor: impl Executor<'e, Database = Db>,
    now: Timestamp,
    limit: u32,
) -> Result<Vec<ArtifactRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_artifacts WHERE expires_at < ")
        .push_bind(now)
        .push(" ORDER BY expires_at LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Uploads that were never finished and have not been touched since `before`.
pub async fn stale_uploads<'e>(
    executor: impl Executor<'e, Database = Db>,
    before: Timestamp,
    limit: u32,
) -> Result<Vec<ArtifactRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_artifacts WHERE status = 'uploading' AND updated_at < ")
        .push_bind(before)
        .push(" LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The number and total size of the finished artifacts of a repository.
pub async fn usage<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: Option<RepoId>,
) -> Result<(i64, i64), StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new(
        "SELECT count(*), COALESCE(sum(size), 0) FROM action_artifacts WHERE status = 'available'",
    );
    if let Some(repository) = repository {
        query.push(" AND repository_id = ").push_bind(repository);
    }
    Ok(query.build_query_as().fetch_one(executor).await?)
}
