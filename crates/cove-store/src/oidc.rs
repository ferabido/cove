//! The OpenID Connect tables (migration `0027_oidc.sql`): the signing keys, and the queries that gather
//! what ID tokens and the userinfo endpoint say about a user.
//!
//! Rules (key generation, signing, claims, rotation, overlap) live in `cove_core::oauth::oidc`; this module
//! only stores and finds rows. Key rows hold the private key: [`KeyRow`] does not print it.

use std::fmt;

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, Row};

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A signing key as stored.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct KeyRow {
    /// The id.
    pub id: i64,
    /// The key id (`kid`): the RFC 7638 thumbprint of the public key.
    pub kid: String,
    /// The JWS algorithm (`ES256`).
    pub algorithm: String,
    /// The public key as a JWK (JSON text).
    pub public_jwk: String,
    /// The private key: the raw secret scalar. Never printed, never sent anywhere.
    pub private_key: Vec<u8>,
    /// When the key was made.
    pub created_at: Timestamp,
    /// When it was replaced; `None` for the active key.
    pub retired_at: Option<Timestamp>,
}

impl fmt::Debug for KeyRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyRow")
            .field("id", &self.id)
            .field("kid", &self.kid)
            .field("algorithm", &self.algorithm)
            .field("private_key", &"***")
            .field("created_at", &self.created_at)
            .field("retired_at", &self.retired_at)
            .finish_non_exhaustive()
    }
}

/// A key to insert (as the active one).
pub struct NewKey<'a> {
    /// The key id.
    pub kid: &'a str,
    /// The JWS algorithm.
    pub algorithm: &'a str,
    /// The public key as a JWK (JSON text).
    pub public_jwk: &'a str,
    /// The raw secret scalar.
    pub private_key: &'a [u8],
    /// Creation time.
    pub now: Timestamp,
}

macro_rules! key_columns {
    () => {
        "id, kid, algorithm, public_jwk, private_key, created_at, retired_at"
    };
}

/// The active key of `algorithm`, if there is one.
pub async fn active_key<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    algorithm: &str,
) -> Result<Option<KeyRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        key_columns!(),
        " FROM oidc_keys WHERE algorithm = $1 AND retired_at IS NULL"
    ))
    .bind(algorithm)
    .fetch_optional(executor)
    .await?)
}

/// Every key, the active one first, then the retired ones, the most recently retired first.
pub async fn list_keys<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
) -> Result<Vec<KeyRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        key_columns!(),
        " FROM oidc_keys ORDER BY retired_at IS NOT NULL, retired_at DESC, id DESC"
    ))
    .fetch_all(executor)
    .await?)
}

/// Inserts a key as the active one.
pub async fn insert_key(tx: &mut WriteTx, key: &NewKey<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO oidc_keys (kid, algorithm, public_jwk, private_key, created_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(key.kid)
    .bind(key.algorithm)
    .bind(key.public_jwk)
    .bind(key.private_key)
    .bind(key.now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Retires the active key of `algorithm`. Returns whether there was one.
pub async fn retire_active_key(
    tx: &mut WriteTx,
    algorithm: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done =
        sqlx::query("UPDATE oidc_keys SET retired_at = $2 WHERE algorithm = $1 AND retired_at IS NULL")
            .bind(algorithm)
            .bind(now)
            .execute(tx)
            .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes the keys retired at or before `cutoff`.
pub async fn delete_retired_keys(tx: &mut WriteTx, cutoff: Timestamp) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM oidc_keys WHERE retired_at IS NOT NULL AND retired_at <= $1")
        .bind(cutoff)
        .execute(tx)
        .await?;
    Ok(())
}

/// Active key and retired keys retired after `cutoff`: what the key set publishes. The active key first.
pub async fn published_keys<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    cutoff: Timestamp,
) -> Result<Vec<KeyRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        key_columns!(),
        " FROM oidc_keys WHERE retired_at IS NULL OR retired_at > $1 \
         ORDER BY retired_at IS NOT NULL, retired_at DESC, id DESC"
    ))
    .bind(cutoff)
    .fetch_all(executor)
    .await?)
}

/// The organization and team names of a user's memberships: one `(organization, team)` pair per team the
/// user is in, ordered by organization and team name.
pub async fn memberships<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Vec<(String, String)>, StoreError> {
    let rows = sqlx::query(
        "SELECT o.name AS organization, t.name AS team FROM team_members m \
         JOIN teams t ON t.id = m.team_id JOIN users o ON o.id = t.organization_id \
         WHERE m.user_id = $1 ORDER BY o.lower_name, t.lower_name",
    )
    .bind(user)
    .fetch_all(executor)
    .await?;
    rows.iter()
        .map(|row| Ok((row.try_get("organization")?, row.try_get("team")?)))
        .collect()
}
