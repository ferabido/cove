//! The tables of signing keys and of cached signature verifications (migrations `0150_signing_keys.sql`,
//! `0151_signature_cache.sql`). What the keys and results mean is in `cove_core::signing`; this module
//! stores and finds rows.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{SigningKeyId, SshKeyId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The `meta` key of the version of the set of keys, addresses and trust model.
pub const KEY_SET_VERSION: &str = "signing.key_set_version";

macro_rules! select {
    ($rest:literal) => {
        concat!(
            "SELECT id, user_id, kind, title, fingerprint, key_type, bits, public_key, ssh_key_id, created_at \
             FROM signing_keys ",
            $rest
        )
    };
}

/// A signing key as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SigningKeyRow {
    /// The id.
    pub id: SigningKeyId,
    /// The owner.
    pub user_id: UserId,
    /// `openpgp` or `ssh`.
    pub kind: String,
    /// The title.
    pub title: String,
    /// The fingerprint.
    pub fingerprint: String,
    /// The key type (`rsa`, `ed25519`, `ecdsa-p256`, ...).
    pub key_type: String,
    /// The size in bits.
    pub bits: i64,
    /// The armored key (OpenPGP) or the canonical line (SSH).
    pub public_key: String,
    /// The key of the SSH key store this one was made from.
    pub ssh_key_id: Option<SshKeyId>,
    /// Creation time.
    pub created_at: Timestamp,
}

/// A signing key to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewSigningKey<'a> {
    /// The owner.
    pub user_id: UserId,
    /// `openpgp` or `ssh`.
    pub kind: &'a str,
    /// The title.
    pub title: &'a str,
    /// The fingerprint.
    pub fingerprint: &'a str,
    /// The key type.
    pub key_type: &'a str,
    /// The size in bits.
    pub bits: i64,
    /// The armored key or the canonical line.
    pub public_key: &'a str,
    /// The key of the key store it was made from.
    pub ssh_key_id: Option<SshKeyId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a key; a fingerprint that exists already is [`StoreError::Conflict`].
pub async fn insert(tx: &mut WriteTx, key: &NewSigningKey<'_>) -> Result<SigningKeyId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO signing_keys (user_id, kind, title, fingerprint, key_type, bits, public_key, ssh_key_id, \
         created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
    )
    .bind(key.user_id)
    .bind(key.kind)
    .bind(key.title)
    .bind(key.fingerprint)
    .bind(key.key_type)
    .bind(key.bits)
    .bind(key.public_key)
    .bind(key.ssh_key_id)
    .bind(key.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Replaces the armored key and the title of a key, and drops its key ids and addresses (the caller
/// inserts them again).
pub async fn replace_material(
    tx: &mut WriteTx,
    id: SigningKeyId,
    key_type: &str,
    bits: i64,
    public_key: &str,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE signing_keys SET key_type = $2, bits = $3, public_key = $4 WHERE id = $1")
        .bind(id)
        .bind(key_type)
        .bind(bits)
        .bind(public_key)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM signing_key_ids WHERE signing_key_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM signing_key_emails WHERE signing_key_id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Adds a key id (the last 16 hexadecimal digits of a fingerprint, lower case; the fingerprint of an SSH
/// key) a signature may name.
pub async fn add_key_id(tx: &mut WriteTx, id: SigningKeyId, key_id: &str) -> Result<(), StoreError> {
    sqlx::query("INSERT OR IGNORE INTO signing_key_ids (signing_key_id, key_id) VALUES ($1, $2)")
        .bind(id)
        .bind(key_id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Adds an address of a user ID of a key.
pub async fn add_email(
    tx: &mut WriteTx,
    id: SigningKeyId,
    email: &str,
    verified: bool,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO signing_key_emails (signing_key_id, email, verified) VALUES ($1, $2, $3) \
         ON CONFLICT (signing_key_id, email) DO UPDATE SET verified = excluded.verified",
    )
    .bind(id)
    .bind(email)
    .bind(flag(verified))
    .execute(tx)
    .await?;
    Ok(())
}

/// The key with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: SigningKeyId,
) -> Result<Option<SigningKeyRow>, StoreError> {
    Ok(sqlx::query_as(select!("WHERE id = $1"))
        .bind(id)
        .fetch_optional(executor)
        .await?)
}

/// The key with this fingerprint.
pub async fn find_by_fingerprint<'e>(
    executor: impl Executor<'e, Database = Db>,
    fingerprint: &str,
) -> Result<Option<SigningKeyRow>, StoreError> {
    Ok(sqlx::query_as(select!("WHERE fingerprint = $1"))
        .bind(fingerprint)
        .fetch_optional(executor)
        .await?)
}

/// The number of signing keys of a user.
pub async fn count_of_user<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM signing_keys WHERE user_id = $1")
            .bind(user)
            .fetch_one(executor)
            .await?,
    )
}

/// A user's keys after `after`, ordered by id.
pub async fn list_of_user<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    after: Option<SigningKeyId>,
    limit: u32,
) -> Result<Vec<SigningKeyRow>, StoreError> {
    Ok(
        sqlx::query_as(select!("WHERE user_id = $1 AND id > $2 ORDER BY id LIMIT $3"))
            .bind(user)
            .bind(after.map_or(0, |id| id.get()))
            .bind(i64::from(limit))
            .fetch_all(executor)
            .await?,
    )
}

/// Deletes a key; whether it existed.
pub async fn delete(tx: &mut WriteTx, id: SigningKeyId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM signing_keys WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// The signing key made from an SSH key of the key store.
pub async fn find_of_ssh_key<'e>(
    executor: impl Executor<'e, Database = Db>,
    ssh_key: SshKeyId,
) -> Result<Option<SigningKeyRow>, StoreError> {
    Ok(sqlx::query_as(select!("WHERE ssh_key_id = $1"))
        .bind(ssh_key)
        .fetch_optional(executor)
        .await?)
}

/// An address of a key with whether it is verified.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct KeyEmail {
    /// The address, lower case.
    pub email: String,
    /// The owner has this address verified.
    #[sqlx(try_from = "Flag")]
    pub verified: bool,
}

/// The addresses of a key.
pub async fn emails_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: SigningKeyId,
) -> Result<Vec<KeyEmail>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT email, verified FROM signing_key_emails WHERE signing_key_id = $1 ORDER BY email LIMIT 100",
    )
    .bind(id)
    .fetch_all(executor)
    .await?)
}

/// A key a signature may name, with its owner's state.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Candidate {
    /// The key.
    #[sqlx(flatten)]
    pub key: SigningKeyRow,
    /// The owner's login.
    pub owner_name: String,
    /// The owner's state (`active` or `disabled`).
    pub owner_state: String,
}

/// The keys that carry this key id, with their owners (at most 20).
pub async fn candidates<'e>(
    executor: impl Executor<'e, Database = Db>,
    key_id: &str,
) -> Result<Vec<Candidate>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT k.id, k.user_id, k.kind, k.title, k.fingerprint, k.key_type, k.bits, k.public_key, \
         k.ssh_key_id, k.created_at, u.name AS owner_name, u.state AS owner_state \
         FROM signing_key_ids i JOIN signing_keys k ON k.id = i.signing_key_id \
         JOIN users u ON u.id = k.user_id WHERE i.key_id = $1 ORDER BY k.id LIMIT 20",
    )
    .bind(key_id)
    .fetch_all(executor)
    .await?)
}

/// The verified addresses of a user (lower case).
pub async fn verified_addresses<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<Vec<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT lower_email FROM user_emails WHERE user_id = $1 AND verified_at IS NOT NULL LIMIT 100",
    )
    .bind(user)
    .fetch_all(executor)
    .await?)
}

/// The current version of the key set (0 before the first change).
pub async fn key_set_version<'e>(executor: impl Executor<'e, Database = Db>) -> Result<i64, StoreError> {
    let value = crate::meta::get(executor, KEY_SET_VERSION).await?;
    Ok(value.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// Raises the version of the key set: every cached result is stale from now on.
pub async fn bump_key_set_version(tx: &mut WriteTx, now: Timestamp) -> Result<(), StoreError> {
    let current: Option<String> = sqlx::query_scalar("SELECT value FROM meta WHERE key = $1")
        .bind(KEY_SET_VERSION)
        .fetch_optional(&mut *tx)
        .await?;
    let next = current.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) + 1;
    crate::meta::set(tx, KEY_SET_VERSION, &next.to_string(), now).await
}

/// A cached verification result.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CachedResult {
    /// The object.
    pub object_id: String,
    /// The version of the key set it was computed for.
    pub key_set_version: i64,
    /// `verified`, `unverified` or `unsigned`.
    pub state: String,
    /// The reason code.
    pub reason: String,
    /// `openpgp`, `ssh` or `x509`.
    pub format: Option<String>,
    /// The user whose key signed.
    pub signer_user_id: Option<i64>,
    /// The fingerprint of the key.
    pub key_fingerprint: Option<String>,
    /// When the signature says it was made (Unix seconds).
    pub signed_at: Option<i64>,
    /// When the result was computed.
    pub checked_at: Timestamp,
}

/// The cached results for these objects at this version.
pub async fn cached<'e>(
    executor: impl Executor<'e, Database = Db>,
    ids: &[String],
    version: i64,
) -> Result<Vec<CachedResult>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = sqlx::QueryBuilder::<Db>::new(
        "SELECT object_id, key_set_version, state, reason, format, signer_user_id, key_fingerprint, \
         signed_at, checked_at FROM signature_cache WHERE key_set_version = ",
    );
    query.push_bind(version).push(" AND object_id IN (");
    let mut list = query.separated(", ");
    for id in ids.iter().take(500) {
        list.push_bind(id.clone());
    }
    query.push(")");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Stores a result, replacing an older one for the object.
pub async fn put_cached(tx: &mut WriteTx, row: &CachedResult) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO signature_cache (object_id, key_set_version, state, reason, format, signer_user_id, \
         key_fingerprint, signed_at, checked_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (object_id) DO UPDATE SET key_set_version = excluded.key_set_version, \
         state = excluded.state, reason = excluded.reason, format = excluded.format, \
         signer_user_id = excluded.signer_user_id, key_fingerprint = excluded.key_fingerprint, \
         signed_at = excluded.signed_at, checked_at = excluded.checked_at",
    )
    .bind(&row.object_id)
    .bind(row.key_set_version)
    .bind(&row.state)
    .bind(&row.reason)
    .bind(&row.format)
    .bind(row.signer_user_id)
    .bind(&row.key_fingerprint)
    .bind(row.signed_at)
    .bind(row.checked_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes results older than `before`; returns how many.
pub async fn purge_cached(tx: &mut WriteTx, before: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM signature_cache WHERE checked_at < $1")
        .bind(before)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}
