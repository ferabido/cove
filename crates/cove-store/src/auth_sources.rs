//! Authentication sources and external identities (migrations 0055 and 0056).
//!
//! Rules (validation, secrets, the sign-in flow, registration) live in `cove_core::auth_sources`; this
//! module only stores and finds rows. `config` is opaque JSON text here.

use crate::db::Db;
use crate::flag::{Flag, OptFlag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// An authentication source as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SourceRow {
    /// The id.
    pub id: i64,
    /// `oidc`, `ldap` or `smtp`.
    pub kind: String,
    /// The name as given (shown on the sign-in button).
    pub name: String,
    /// The name in lowercase (unique).
    pub lower_name: String,
    /// The order, smaller first.
    pub position: i64,
    /// Whether people may sign in with it.
    #[sqlx(try_from = "Flag")]
    pub enabled: bool,
    /// The settings as JSON text, secret members sealed.
    pub config: String,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// When the connection was last tested.
    pub tested_at: Option<Timestamp>,
    /// Whether that test worked.
    #[sqlx(try_from = "OptFlag")]
    pub test_ok: Option<bool>,
    /// What the test said.
    pub test_message: Option<String>,
}

/// A source to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewSource<'a> {
    /// The kind.
    pub kind: &'a str,
    /// The name.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// Whether it is enabled.
    pub enabled: bool,
    /// The settings as JSON text.
    pub config: &'a str,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a source at the end of the order and returns its id.
pub async fn insert_source(tx: &mut WriteTx, source: &NewSource<'_>) -> Result<i64, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO auth_sources (kind, name, lower_name, position, enabled, config, created_at, updated_at) \
         VALUES ($1, $2, $3, COALESCE((SELECT MAX(position) FROM auth_sources), 0) + 1, $4, $5, $6, $6) \
         RETURNING id",
    )
    .bind(source.kind)
    .bind(source.name)
    .bind(source.lower_name)
    .bind(flag(source.enabled))
    .bind(source.config)
    .bind(source.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Replaces name, enabled flag and settings of a source.
pub async fn update_source(
    tx: &mut WriteTx,
    id: i64,
    name: &str,
    lower_name: &str,
    enabled: bool,
    config: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE auth_sources SET name = $2, lower_name = $3, enabled = $4, config = $5, updated_at = $6 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(name)
    .bind(lower_name)
    .bind(flag(enabled))
    .bind(config)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Sets the position of a source.
pub async fn set_position(tx: &mut WriteTx, id: i64, position: i64) -> Result<(), StoreError> {
    sqlx::query("UPDATE auth_sources SET position = $2 WHERE id = $1")
        .bind(id)
        .bind(position)
        .execute(tx)
        .await?;
    Ok(())
}

/// Records the outcome of a connection test.
pub async fn record_test(
    tx: &mut WriteTx,
    id: i64,
    ok: bool,
    message: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE auth_sources SET tested_at = $2, test_ok = $3, test_message = $4 WHERE id = $1")
        .bind(id)
        .bind(now)
        .bind(flag(ok))
        .bind(message)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes a source (its identities and pending states go with it).
pub async fn delete_source(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM auth_sources WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// A source by id.
pub async fn get_source<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: i64,
) -> Result<Option<SourceRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, kind, name, lower_name, position, enabled, config, created_at, updated_at, tested_at, \
         test_ok, test_message FROM auth_sources WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// A source by lowercase name.
pub async fn get_source_by_lower_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_name: &str,
) -> Result<Option<SourceRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, kind, name, lower_name, position, enabled, config, created_at, updated_at, tested_at, \
         test_ok, test_message FROM auth_sources WHERE lower_name = $1",
    )
    .bind(lower_name)
    .fetch_optional(executor)
    .await?)
}

/// Every source in order (there are few: at most a few dozen).
pub async fn list_sources<'e>(
    executor: impl Executor<'e, Database = Db>,
) -> Result<Vec<SourceRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, kind, name, lower_name, position, enabled, config, created_at, updated_at, tested_at, \
         test_ok, test_message FROM auth_sources ORDER BY position, id LIMIT 500",
    )
    .fetch_all(executor)
    .await?)
}

/// The enabled sources of one kind or all kinds (`None`), in order.
pub async fn list_enabled<'e>(
    executor: impl Executor<'e, Database = Db>,
    kind: Option<&str>,
) -> Result<Vec<SourceRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, kind, name, lower_name, position, enabled, config, created_at, updated_at, tested_at, \
         test_ok, test_message FROM auth_sources WHERE enabled = 1 AND ($1 IS NULL OR kind = $1) \
         ORDER BY position, id LIMIT 500",
    )
    .bind(kind)
    .fetch_all(executor)
    .await?)
}

/// How many sources of the given kinds (at most three) are enabled.
pub async fn count_enabled<'e>(
    executor: impl Executor<'e, Database = Db>,
    kinds: &[&str],
) -> Result<i64, StoreError> {
    let (a, b, c) = (
        kinds.first().copied(),
        kinds.get(1).copied(),
        kinds.get(2).copied(),
    );
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM auth_sources WHERE enabled = 1 AND kind IN ($1, $2, $3)")
            .bind(a)
            .bind(b)
            .bind(c)
            .fetch_one(executor)
            .await?,
    )
}

// ---- Identities ----------------------------------------------------------------------------------------

/// A user's account at a source.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct IdentityRow {
    /// The id.
    pub id: i64,
    /// The source.
    pub source_id: i64,
    /// The source's stable identifier of the user.
    pub subject: String,
    /// The local user.
    pub user_id: UserId,
    /// The login name the source reported.
    pub login_name: String,
    /// The e-mail address the source reported.
    pub email: String,
    /// When the link was made.
    pub created_at: Timestamp,
    /// The last sign-in through it.
    pub last_sign_in_at: Option<Timestamp>,
}

/// The identity of `subject` at a source.
pub async fn find_identity<'e>(
    executor: impl Executor<'e, Database = Db>,
    source: i64,
    subject: &str,
) -> Result<Option<IdentityRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, source_id, subject, user_id, login_name, email, created_at, last_sign_in_at \
         FROM external_identities WHERE source_id = $1 AND subject = $2",
    )
    .bind(source)
    .bind(subject)
    .fetch_optional(executor)
    .await?)
}

/// An identity by id.
pub async fn get_identity<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: i64,
) -> Result<Option<IdentityRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, source_id, subject, user_id, login_name, email, created_at, last_sign_in_at \
         FROM external_identities WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// The identities of a user, oldest first.
pub async fn list_identities<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<Vec<IdentityRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, source_id, subject, user_id, login_name, email, created_at, last_sign_in_at \
         FROM external_identities WHERE user_id = $1 ORDER BY id LIMIT 100",
    )
    .bind(user)
    .fetch_all(executor)
    .await?)
}

/// The identity of a user at one source.
pub async fn identity_of_user<'e>(
    executor: impl Executor<'e, Database = Db>,
    source: i64,
    user: UserId,
) -> Result<Option<IdentityRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, source_id, subject, user_id, login_name, email, created_at, last_sign_in_at \
         FROM external_identities WHERE source_id = $1 AND user_id = $2",
    )
    .bind(source)
    .bind(user)
    .fetch_optional(executor)
    .await?)
}

/// How many identities a source has.
pub async fn count_identities<'e>(
    executor: impl Executor<'e, Database = Db>,
    source: i64,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM external_identities WHERE source_id = $1")
            .bind(source)
            .fetch_one(executor)
            .await?,
    )
}

/// How many users would have no password and no other identity if `source` went away.
pub async fn count_only_through_source<'e>(
    executor: impl Executor<'e, Database = Db>,
    source: i64,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM external_identities i JOIN users u ON u.id = i.user_id \
         WHERE i.source_id = $1 AND u.password_hash IS NULL AND u.is_admin = 0 \
         AND NOT EXISTS (SELECT 1 FROM external_identities o WHERE o.user_id = i.user_id AND o.source_id <> $1) \
         AND NOT EXISTS (SELECT 1 FROM webauthn_credentials w WHERE w.user_id = i.user_id)",
    )
    .bind(source)
    .fetch_one(executor)
    .await?)
}

/// Links a user to a source's subject. A conflict means the subject or the user is already linked there.
pub async fn insert_identity(
    tx: &mut WriteTx,
    source: i64,
    subject: &str,
    user: UserId,
    login_name: &str,
    email: &str,
    now: Timestamp,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO external_identities (source_id, subject, user_id, login_name, email, created_at, \
         last_sign_in_at) VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING id",
    )
    .bind(source)
    .bind(subject)
    .bind(user)
    .bind(login_name)
    .bind(email)
    .bind(now)
    .fetch_one(tx)
    .await?)
}

/// Records a sign-in through an identity and what the source reported.
pub async fn touch_identity(
    tx: &mut WriteTx,
    id: i64,
    login_name: &str,
    email: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE external_identities SET login_name = $2, email = $3, last_sign_in_at = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(login_name)
    .bind(email)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Removes an identity.
pub async fn delete_identity(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM external_identities WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether the user has a password, and how many passkeys they registered.
pub async fn sign_in_methods<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<(bool, i64), StoreError> {
    let row: (Flag, i64) = sqlx::query_as(
        "SELECT (u.password_hash IS NOT NULL), \
         (SELECT COUNT(*) FROM webauthn_credentials w WHERE w.user_id = u.id AND w.kind = 'passkey') \
         FROM users u WHERE u.id = $1",
    )
    .bind(user)
    .fetch_optional(executor)
    .await?
    .ok_or(StoreError::NotFound)?;
    Ok((row.0.0, row.1))
}

// ---- Pending sign-ins ----------------------------------------------------------------------------------

/// A redirect to a provider in progress.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct StateRow {
    /// The id.
    pub id: i64,
    /// The hash of the browser binding.
    pub binding_hash: String,
    /// The source.
    pub source_id: i64,
    /// The nonce sent to the provider.
    pub nonce: String,
    /// The PKCE code verifier.
    pub code_verifier: String,
    /// `sign_in` or `link`.
    pub purpose: String,
    /// The user who links (purpose `link`).
    pub user_id: Option<UserId>,
    /// Where to go afterwards.
    pub redirect_to: String,
    /// When the redirect was made.
    pub created_at: Timestamp,
    /// When it ends.
    pub expires_at: Timestamp,
}

/// A state to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewState<'a> {
    /// The hash of the `state` value.
    pub state_hash: &'a str,
    /// The hash of the browser binding.
    pub binding_hash: &'a str,
    /// The source.
    pub source_id: i64,
    /// The nonce.
    pub nonce: &'a str,
    /// The PKCE verifier.
    pub code_verifier: &'a str,
    /// `sign_in` or `link`.
    pub purpose: &'a str,
    /// The linking user.
    pub user_id: Option<UserId>,
    /// Where to go afterwards.
    pub redirect_to: &'a str,
    /// Now.
    pub now: Timestamp,
    /// When it ends.
    pub expires_at: Timestamp,
}

/// Stores a pending redirect.
pub async fn insert_state(tx: &mut WriteTx, state: &NewState<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO external_login_states (state_hash, binding_hash, source_id, nonce, code_verifier, \
         purpose, user_id, redirect_to, created_at, expires_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(state.state_hash)
    .bind(state.binding_hash)
    .bind(state.source_id)
    .bind(state.nonce)
    .bind(state.code_verifier)
    .bind(state.purpose)
    .bind(state.user_id)
    .bind(state.redirect_to)
    .bind(state.now)
    .bind(state.expires_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Takes the pending redirect with this state hash: returns it and deletes it, so a callback works once.
pub async fn take_state(tx: &mut WriteTx, state_hash: &str) -> Result<Option<StateRow>, StoreError> {
    Ok(sqlx::query_as(
        "DELETE FROM external_login_states WHERE state_hash = $1 RETURNING id, binding_hash, source_id, \
         nonce, code_verifier, purpose, user_id, redirect_to, created_at, expires_at",
    )
    .bind(state_hash)
    .fetch_optional(tx)
    .await?)
}

/// Deletes the pending redirects that ended by `now`.
pub async fn delete_expired_states(tx: &mut WriteTx, now: Timestamp) -> Result<u64, StoreError> {
    Ok(
        sqlx::query("DELETE FROM external_login_states WHERE expires_at <= $1")
            .bind(now)
            .execute(tx)
            .await?
            .rows_affected(),
    )
}

// ---- Synchronisation (migration 0057, E04.13) ----------------------------------------------------------

/// The last synchronisation run of a source.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SyncRow {
    /// The source.
    pub source_id: i64,
    /// When the run ended.
    pub synced_at: Timestamp,
    /// Whether it worked.
    #[sqlx(try_from = "Flag")]
    pub ok: bool,
    /// A short text, never a secret.
    pub message: String,
}

/// The last synchronisation run of a source, if there was one.
pub async fn get_sync<'e>(
    executor: impl Executor<'e, Database = Db>,
    source: i64,
) -> Result<Option<SyncRow>, StoreError> {
    Ok(
        sqlx::query_as(
            "SELECT source_id, synced_at, ok, message FROM auth_source_syncs WHERE source_id = $1",
        )
        .bind(source)
        .fetch_optional(executor)
        .await?,
    )
}

/// Records a synchronisation run.
pub async fn record_sync(
    tx: &mut WriteTx,
    source: i64,
    ok: bool,
    message: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO auth_source_syncs (source_id, synced_at, ok, message) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (source_id) DO UPDATE SET synced_at = $2, ok = $3, message = $4",
    )
    .bind(source)
    .bind(now)
    .bind(flag(ok))
    .bind(message)
    .execute(tx)
    .await?;
    Ok(())
}

/// The identities of a source with an id above `after`, oldest first, at most `limit`.
pub async fn list_identities_of_source<'e>(
    executor: impl Executor<'e, Database = Db>,
    source: i64,
    after: i64,
    limit: i64,
) -> Result<Vec<IdentityRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, source_id, subject, user_id, login_name, email, created_at, last_sign_in_at \
         FROM external_identities WHERE source_id = $1 AND id > $2 ORDER BY id LIMIT $3",
    )
    .bind(source)
    .bind(after)
    .bind(limit)
    .fetch_all(executor)
    .await?)
}

/// Remembers that the synchronisation of `source` disabled the account.
pub async fn mark_sync_disabled(
    tx: &mut WriteTx,
    user: UserId,
    source: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("INSERT OR IGNORE INTO auth_sync_disabled (user_id, source_id, since) VALUES ($1, $2, $3)")
        .bind(user)
        .bind(source)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Forgets the mark; returns whether it was there.
pub async fn take_sync_disabled(tx: &mut WriteTx, user: UserId, source: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM auth_sync_disabled WHERE user_id = $1 AND source_id = $2")
        .bind(user)
        .bind(source)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether the synchronisation of `source` disabled the account.
pub async fn is_sync_disabled<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    source: i64,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth_sync_disabled WHERE user_id = $1 AND source_id = $2)",
    )
    .bind(user)
    .bind(source)
    .fetch_one(executor)
    .await?)
}

/// Updates what the source reported about an identity (the synchronisation; not a sign-in).
pub async fn update_identity_attributes(
    tx: &mut WriteTx,
    id: i64,
    login_name: &str,
    email: &str,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE external_identities SET login_name = $2, email = $3 WHERE id = $1")
        .bind(id)
        .bind(login_name)
        .bind(email)
        .execute(tx)
        .await?;
    Ok(())
}
