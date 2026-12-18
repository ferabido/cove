//! The `pull_mirrors` and `push_mirrors` tables (migration `0130_mirrors.sql`, E18.2, E18.3).
//!
//! The rules (who may set a mirror up, which URLs are allowed, what a synchronisation does) live in
//! `cove_core::mirrors`; this module stores and finds rows. Secrets arrive and leave sealed: the store never
//! sees a plain password or private key.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::store::WriteTx;
use crate::time::Timestamp;

macro_rules! pull_columns {
    () => {
        "repository_id, remote_url, username, secret, interval_seconds, enabled, next_sync_at, \
         last_synced_at, last_error, failures, created_at, updated_at"
    };
}

/// The pull mirror of a repository, as stored.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct PullMirrorRow {
    /// The mirror repository.
    pub repository_id: RepoId,
    /// The remote, without credentials.
    pub remote_url: String,
    /// The user name for the remote; empty: none.
    pub username: String,
    /// The sealed password or token; empty: none.
    pub secret: String,
    /// Seconds between synchronisations.
    pub interval_seconds: i64,
    /// Synchronised on schedule.
    #[sqlx(try_from = "Flag")]
    pub enabled: bool,
    /// When the next synchronisation is due.
    pub next_sync_at: Timestamp,
    /// When it last succeeded.
    pub last_synced_at: Option<Timestamp>,
    /// The error of the last attempt; empty when it succeeded.
    pub last_error: String,
    /// Failed attempts in a row.
    pub failures: i64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

impl std::fmt::Debug for PullMirrorRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullMirrorRow")
            .field("repository_id", &self.repository_id)
            .field("remote_url", &self.remote_url)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// A pull mirror to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewPullMirror<'a> {
    /// The mirror repository.
    pub repository: RepoId,
    /// The remote, without credentials.
    pub remote_url: &'a str,
    /// The user name; empty: none.
    pub username: &'a str,
    /// The sealed password; empty: none.
    pub secret: &'a str,
    /// Seconds between synchronisations.
    pub interval_seconds: i64,
    /// When the first synchronisation is due.
    pub next_sync_at: Timestamp,
    /// Now.
    pub now: Timestamp,
}

/// Makes `repository` a pull mirror.
pub async fn insert_pull(tx: &mut WriteTx, new: &NewPullMirror<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO pull_mirrors (repository_id, remote_url, username, secret, interval_seconds, next_sync_at, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7)",
    )
    .bind(new.repository)
    .bind(new.remote_url)
    .bind(new.username)
    .bind(new.secret)
    .bind(new.interval_seconds)
    .bind(new.next_sync_at)
    .bind(new.now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The pull mirror of a repository.
pub async fn get_pull<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<Option<PullMirrorRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        pull_columns!(),
        " FROM pull_mirrors WHERE repository_id = $1"
    ))
    .bind(repository)
    .fetch_optional(executor)
    .await?)
}

/// Rewrites the settings of a pull mirror.
pub async fn update_pull(tx: &mut WriteTx, row: &PullMirrorRow, now: Timestamp) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE pull_mirrors SET remote_url = $2, username = $3, secret = $4, interval_seconds = $5, \
         enabled = $6, next_sync_at = $7, updated_at = $8 WHERE repository_id = $1",
    )
    .bind(row.repository_id)
    .bind(&row.remote_url)
    .bind(&row.username)
    .bind(&row.secret)
    .bind(row.interval_seconds)
    .bind(flag(row.enabled))
    .bind(row.next_sync_at)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Stops mirroring: the repository is an ordinary one again.
pub async fn delete_pull(tx: &mut WriteTx, repository: RepoId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM pull_mirrors WHERE repository_id = $1")
        .bind(repository)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The repositories whose pull mirror is due at `now`, longest overdue first.
pub async fn due_pull<'e>(
    executor: impl Executor<'e, Database = Db>,
    now: Timestamp,
    limit: i64,
) -> Result<Vec<RepoId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT repository_id FROM pull_mirrors WHERE enabled = 1 AND next_sync_at <= $1 \
         ORDER BY next_sync_at, repository_id LIMIT $2",
    )
    .bind(now)
    .bind(limit)
    .fetch_all(executor)
    .await?)
}

/// Stores the outcome of a synchronisation: success (`error` empty) resets the failures.
pub async fn record_pull_result(
    tx: &mut WriteTx,
    repository: RepoId,
    error: &str,
    now: Timestamp,
    next_sync_at: Timestamp,
) -> Result<(), StoreError> {
    let ok = error.is_empty();
    sqlx::query(
        "UPDATE pull_mirrors SET last_error = $2, failures = CASE WHEN $3 = 1 THEN 0 ELSE failures + 1 END, \
         last_synced_at = CASE WHEN $3 = 1 THEN $4 ELSE last_synced_at END, next_sync_at = $5 \
         WHERE repository_id = $1",
    )
    .bind(repository)
    .bind(error)
    .bind(flag(ok))
    .bind(now)
    .bind(next_sync_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Moves the due time of a pull mirror (a synchronisation was asked for).
pub async fn set_pull_due(tx: &mut WriteTx, repository: RepoId, at: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE pull_mirrors SET next_sync_at = $2 WHERE repository_id = $1")
        .bind(repository)
        .bind(at)
        .execute(tx)
        .await?;
    Ok(())
}

macro_rules! push_columns {
    () => {
        "id, repository_id, remote_url, username, secret, ssh_private_key, ssh_public_key, ssh_host_key, \
         sync_on_push, dirty_since, interval_seconds, next_sync_at, last_synced_at, last_error, failures, created_at, \
         updated_at"
    };
}

/// A push mirror, as stored.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct PushMirrorRow {
    /// The id.
    pub id: i64,
    /// The repository that is copied.
    pub repository_id: RepoId,
    /// The remote, without credentials.
    pub remote_url: String,
    /// The user name; empty: none.
    pub username: String,
    /// The sealed password or token; empty: none.
    pub secret: String,
    /// The sealed private key of the key pair made for the mirror; empty: none.
    pub ssh_private_key: String,
    /// The public key (`authorized_keys` form); empty: none.
    pub ssh_public_key: String,
    /// The host key fingerprint seen at the first connection; empty: not seen yet.
    pub ssh_host_key: String,
    /// Pushed after every push to the repository.
    #[sqlx(try_from = "Flag")]
    pub sync_on_push: bool,
    /// The repository's references changed at this time and the mirror has not been pushed since.
    pub dirty_since: Option<Timestamp>,
    /// Seconds between pushes; 0: only after pushes and on request.
    pub interval_seconds: i64,
    /// When the next interval push is due.
    pub next_sync_at: Option<Timestamp>,
    /// When it last succeeded.
    pub last_synced_at: Option<Timestamp>,
    /// The error of the last attempt; empty when it succeeded.
    pub last_error: String,
    /// Failed attempts in a row.
    pub failures: i64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

impl std::fmt::Debug for PushMirrorRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushMirrorRow")
            .field("id", &self.id)
            .field("repository_id", &self.repository_id)
            .field("remote_url", &self.remote_url)
            .finish_non_exhaustive()
    }
}

/// A push mirror to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewPushMirror<'a> {
    /// The repository.
    pub repository: RepoId,
    /// The remote, without credentials.
    pub remote_url: &'a str,
    /// The user name.
    pub username: &'a str,
    /// The sealed password.
    pub secret: &'a str,
    /// The sealed private key.
    pub ssh_private_key: &'a str,
    /// The public key.
    pub ssh_public_key: &'a str,
    /// Pushed after every push.
    pub sync_on_push: bool,
    /// Seconds between pushes; 0: none.
    pub interval_seconds: i64,
    /// When the first interval push is due.
    pub next_sync_at: Option<Timestamp>,
    /// Now.
    pub now: Timestamp,
}

/// Adds a push mirror and returns its id.
pub async fn insert_push(tx: &mut WriteTx, new: &NewPushMirror<'_>) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO push_mirrors (repository_id, remote_url, username, secret, ssh_private_key, ssh_public_key, \
         sync_on_push, interval_seconds, next_sync_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10) RETURNING id",
    )
    .bind(new.repository)
    .bind(new.remote_url)
    .bind(new.username)
    .bind(new.secret)
    .bind(new.ssh_private_key)
    .bind(new.ssh_public_key)
    .bind(flag(new.sync_on_push))
    .bind(new.interval_seconds)
    .bind(new.next_sync_at)
    .bind(new.now)
    .fetch_one(tx)
    .await?)
}

/// One push mirror.
pub async fn get_push<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: i64,
) -> Result<Option<PushMirrorRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        push_columns!(),
        " FROM push_mirrors WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// The push mirrors of a repository, oldest first.
pub async fn list_push<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<Vec<PushMirrorRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        push_columns!(),
        " FROM push_mirrors WHERE repository_id = $1 ORDER BY id"
    ))
    .bind(repository)
    .fetch_all(executor)
    .await?)
}

/// How many push mirrors a repository has.
pub async fn count_push<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM push_mirrors WHERE repository_id = $1")
            .bind(repository)
            .fetch_one(executor)
            .await?,
    )
}

/// Marks the push mirrors of `repository` that push after every push as dirty at `now` and returns their ids.
pub async fn mark_dirty(
    tx: &mut WriteTx,
    repository: RepoId,
    now: Timestamp,
) -> Result<Vec<i64>, StoreError> {
    Ok(sqlx::query_scalar(
        "UPDATE push_mirrors SET dirty_since = $2 WHERE repository_id = $1 AND sync_on_push = 1 RETURNING id",
    )
    .bind(repository)
    .bind(now)
    .fetch_all(tx)
    .await?)
}

/// Clears the dirty mark of a mirror that was pushed after `started` (a change that came later keeps it).
pub async fn clear_dirty(tx: &mut WriteTx, id: i64, started: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE push_mirrors SET dirty_since = NULL WHERE id = $1 AND dirty_since <= $2")
        .bind(id)
        .bind(started)
        .execute(tx)
        .await?;
    Ok(())
}

/// Removes a push mirror.
pub async fn delete_push(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM push_mirrors WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The push mirrors whose interval push is due at `now`.
pub async fn due_push<'e>(
    executor: impl Executor<'e, Database = Db>,
    now: Timestamp,
    limit: i64,
) -> Result<Vec<i64>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM push_mirrors WHERE interval_seconds > 0 AND next_sync_at IS NOT NULL AND next_sync_at <= $1 \
         ORDER BY next_sync_at, id LIMIT $2",
    )
    .bind(now)
    .bind(limit)
    .fetch_all(executor)
    .await?)
}

/// Stores the outcome of a push: success (`error` empty) resets the failures. `host_key` is stored when the
/// mirror has none yet.
pub async fn record_push_result(
    tx: &mut WriteTx,
    id: i64,
    error: &str,
    host_key: Option<&str>,
    now: Timestamp,
    next_sync_at: Option<Timestamp>,
) -> Result<(), StoreError> {
    let ok = error.is_empty();
    sqlx::query(
        "UPDATE push_mirrors SET last_error = $2, failures = CASE WHEN $3 = 1 THEN 0 ELSE failures + 1 END, \
         last_synced_at = CASE WHEN $3 = 1 THEN $4 ELSE last_synced_at END, next_sync_at = $5, \
         ssh_host_key = CASE WHEN ssh_host_key = '' AND $6 IS NOT NULL THEN $6 ELSE ssh_host_key END \
         WHERE id = $1",
    )
    .bind(id)
    .bind(error)
    .bind(flag(ok))
    .bind(now)
    .bind(next_sync_at)
    .bind(host_key)
    .execute(tx)
    .await?;
    Ok(())
}
