//! The `sessions` table (migration `0020_sessions.sql`): browser sessions.
//!
//! Rules (the secret value, expiry, who may revoke what) live in `cove_core::sessions`; this module only
//! stores and finds rows. The secret value of a session is never seen here: only its hash.

use crate::db::Db;
use crate::flag::Flag;
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{SessionId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A session as stored, without its hash.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionRow {
    /// The id.
    pub id: SessionId,
    /// The signed-in user.
    pub user_id: UserId,
    /// When the session was created (the sign-in).
    pub created_at: Timestamp,
    /// When it was last used (at minute resolution).
    pub last_seen_at: Timestamp,
    /// When it ends at the latest.
    pub expires_at: Timestamp,
    /// A short summary of the user agent at sign-in; empty when unknown.
    pub device: String,
    /// The client address at sign-in; empty when unknown.
    pub address: String,
    /// How the user signed in: `local`, `password_source`, `provider` or `reverse_proxy` (E04.17).
    pub sign_in_kind: String,
}

/// A session to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewSession<'a> {
    /// The signed-in user.
    pub user_id: UserId,
    /// The lowercase hex SHA-256 of the secret value.
    pub session_hash: &'a str,
    /// Creation time, also the first use.
    pub now: Timestamp,
    /// When it ends at the latest.
    pub expires_at: Timestamp,
    /// A short summary of the user agent; empty when unknown.
    pub device: &'a str,
    /// The client address as text; empty when unknown.
    pub address: &'a str,
    /// How the user signed in (`local`, `password_source`, `provider`, `reverse_proxy`).
    pub sign_in_kind: &'a str,
}

/// Inserts a session and returns its id.
pub async fn insert(tx: &mut WriteTx, session: &NewSession<'_>) -> Result<SessionId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO sessions (user_id, session_hash, created_at, last_seen_at, expires_at, device, address, sign_in_kind) \
         VALUES ($1, $2, $3, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(session.user_id)
    .bind(session.session_hash)
    .bind(session.now)
    .bind(session.expires_at)
    .bind(session.device)
    .bind(session.address)
    .bind(session.sign_in_kind)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// A session found by its hash, with the state of its user.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionCandidate {
    /// The session.
    #[sqlx(flatten)]
    pub session: SessionRow,
    /// Whether the user is an administrator now.
    #[sqlx(try_from = "Flag")]
    pub owner_is_admin: bool,
    /// The user's state now (`active` or `disabled`).
    pub owner_state: String,
}

/// The session whose secret value hashes to `session_hash`, with its user.
pub async fn find_by_hash<'e>(
    executor: impl Executor<'e, Database = Db>,
    session_hash: &str,
) -> Result<Option<SessionCandidate>, StoreError> {
    let row = sqlx::query_as(
        "SELECT s.id, s.user_id, s.created_at, s.last_seen_at, s.expires_at, s.device, s.address, s.sign_in_kind, u.is_admin AS owner_is_admin, \
         u.state AS owner_state FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.session_hash = $1 AND u.kind = 'user'",
    )
    .bind(session_hash)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The session with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: SessionId,
) -> Result<Option<SessionRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, user_id, created_at, last_seen_at, expires_at, device, address, sign_in_kind FROM sessions WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Records a use at `now` unless the last recorded use is less than `min_gap_millis` ago. Returns
/// whether a row changed.
pub async fn touch(
    tx: &mut WriteTx,
    id: SessionId,
    now: Timestamp,
    min_gap_millis: i64,
) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE sessions SET last_seen_at = $2 WHERE id = $1 AND last_seen_at <= $3")
        .bind(id)
        .bind(now)
        .bind(Timestamp::from_unix_millis(
            now.as_unix_millis().saturating_sub(min_gap_millis),
        ))
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes a session. Returns whether it existed.
pub async fn delete(tx: &mut WriteTx, id: SessionId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes every session of a user. Returns how many there were.
pub async fn delete_of_user(tx: &mut WriteTx, user: UserId) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}

/// Deletes the sessions that ended: those expiring at or before `now` and those last used at or before
/// `idle_before`. With `user`, only that user's. Returns how many there were.
pub async fn delete_ended(
    tx: &mut WriteTx,
    now: Timestamp,
    idle_before: Timestamp,
    user: Option<UserId>,
) -> Result<u64, StoreError> {
    let done = match user {
        Some(user) => {
            sqlx::query(
                "DELETE FROM sessions WHERE user_id = $3 AND (expires_at <= $1 OR last_seen_at <= $2)",
            )
            .bind(now)
            .bind(idle_before)
            .bind(user)
            .execute(tx)
            .await?
        }
        None => {
            sqlx::query("DELETE FROM sessions WHERE expires_at <= $1 OR last_seen_at <= $2")
                .bind(now)
                .bind(idle_before)
                .execute(tx)
                .await?
        }
    };
    Ok(done.rows_affected())
}

/// The sessions of a user that have not ended at `now` (not expired, not idle since `idle_before`), most
/// recently used first, at most `limit`.
pub async fn list_of_user<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    now: Timestamp,
    idle_before: Timestamp,
    limit: u32,
) -> Result<Vec<SessionRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT id, user_id, created_at, last_seen_at, expires_at, device, address, sign_in_kind FROM sessions \
         WHERE user_id = $1 AND expires_at > $2 AND last_seen_at > $3 \
         ORDER BY last_seen_at DESC, id DESC LIMIT $4",
    )
    .bind(user)
    .bind(now)
    .bind(idle_before)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Whether the user has a session with this device summary.
pub async fn has_device<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    device: &str,
) -> Result<bool, StoreError> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM sessions WHERE user_id = $1 AND device = $2 LIMIT 1")
            .bind(user)
            .bind(device)
            .fetch_optional(executor)
            .await?;
    Ok(found.is_some())
}

/// Deletes every session of a user except `keep`. Returns how many there were.
pub async fn delete_of_user_except(
    tx: &mut WriteTx,
    user: UserId,
    keep: Option<SessionId>,
) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND id <> $2")
        .bind(user)
        .bind(keep.map_or(0, SessionId::get))
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}

/// Gives a session another value (its hash). Returns whether it existed.
pub async fn replace_hash(tx: &mut WriteTx, id: SessionId, session_hash: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE sessions SET session_hash = $2 WHERE id = $1")
        .bind(id)
        .bind(session_hash)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes the oldest sessions of a user beyond the `keep` most recently used. Returns how many.
pub async fn delete_beyond(tx: &mut WriteTx, user: UserId, keep: u32) -> Result<u64, StoreError> {
    let done = sqlx::query(
        "DELETE FROM sessions WHERE user_id = $1 AND id NOT IN \
         (SELECT id FROM sessions WHERE user_id = $1 ORDER BY last_seen_at DESC, id DESC LIMIT $2)",
    )
    .bind(user)
    .bind(i64::from(keep))
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}
