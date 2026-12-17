//! The tables of two-factor authentication (migrations `0028_two_factor.sql`, `0029_webauthn.sql`): TOTP
//! secrets, recovery codes, pending second-factor sign-ins, WebAuthn credentials and ceremonies.
//!
//! Rules (code checks, expiry, who may do what) live in `cove_core::twofa`; this module only stores and
//! finds rows. Secret values (challenge tokens, recovery codes) are seen here as hashes only.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

// ---------------------------------------------------------------------------------------------------
// TOTP

/// The TOTP secret of a user.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct TotpRow {
    /// The user.
    pub user_id: UserId,
    /// The secret as stored: sealed text (`enc:v1:...`), or 20 raw bytes in rows from before sealing.
    pub secret: Vec<u8>,
    /// When the enrolment was started.
    pub created_at: Timestamp,
    /// When a code confirmed it; `None`: the enrolment is not finished.
    pub confirmed_at: Option<Timestamp>,
    /// The newest time step a code was accepted for.
    pub last_step: i64,
}

impl std::fmt::Debug for TotpRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TotpRow")
            .field("user_id", &self.user_id)
            .field("confirmed_at", &self.confirmed_at)
            .finish_non_exhaustive()
    }
}

/// The TOTP row of a user.
pub async fn get_totp<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Option<TotpRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT user_id, secret, created_at, confirmed_at, last_step FROM user_totp WHERE user_id = $1",
    )
    .bind(user)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Stores a new, unconfirmed secret, replacing an unconfirmed one. A confirmed one is not touched; returns
/// whether the row was written.
pub async fn put_pending_totp(
    tx: &mut WriteTx,
    user: UserId,
    secret: &[u8],
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO user_totp (user_id, secret, created_at, confirmed_at, last_step) \
         VALUES ($1, $2, $3, NULL, 0) \
         ON CONFLICT (user_id) DO UPDATE SET secret = excluded.secret, created_at = excluded.created_at, \
         last_step = 0 WHERE user_totp.confirmed_at IS NULL",
    )
    .bind(user)
    .bind(secret)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Replaces the stored form of the secret of a confirmed or pending enrolment (sealing a legacy value).
pub async fn replace_totp_secret(tx: &mut WriteTx, user: UserId, secret: &[u8]) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE user_totp SET secret = $2 WHERE user_id = $1")
        .bind(user)
        .bind(secret)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Confirms the enrolment with a code of time step `step`. Returns whether a pending row was confirmed.
pub async fn confirm_totp(
    tx: &mut WriteTx,
    user: UserId,
    now: Timestamp,
    step: i64,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE user_totp SET confirmed_at = $2, last_step = $3 WHERE user_id = $1 AND confirmed_at IS NULL",
    )
    .bind(user)
    .bind(now)
    .bind(step)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Records that a code of time step `step` was accepted, unless a code of this or a later step was
/// accepted before. Returns whether it was recorded (`false`: replay).
pub async fn advance_totp_step(tx: &mut WriteTx, user: UserId, step: i64) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE user_totp SET last_step = $2 WHERE user_id = $1 AND confirmed_at IS NOT NULL AND last_step < $2",
    )
    .bind(user)
    .bind(step)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes the TOTP secret of a user. Returns whether there was one.
pub async fn delete_totp(tx: &mut WriteTx, user: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM user_totp WHERE user_id = $1")
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Replaces all recovery codes of a user by these hashes.
pub async fn replace_recovery_codes(
    tx: &mut WriteTx,
    user: UserId,
    hashes: &[String],
    now: Timestamp,
) -> Result<(), StoreError> {
    delete_recovery_codes(tx, user).await?;
    for hash in hashes {
        sqlx::query("INSERT INTO user_recovery_codes (user_id, code_hash, created_at) VALUES ($1, $2, $3)")
            .bind(user)
            .bind(hash)
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// Marks the recovery code with this hash as used. Returns whether an unused one was found.
pub async fn use_recovery_code(
    tx: &mut WriteTx,
    user: UserId,
    hash: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE user_recovery_codes SET used_at = $3 WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL",
    )
    .bind(user)
    .bind(hash)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// How many recovery codes of a user are unused.
pub async fn count_unused_recovery_codes<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<i64, StoreError> {
    let count =
        sqlx::query_scalar("SELECT COUNT(*) FROM user_recovery_codes WHERE user_id = $1 AND used_at IS NULL")
            .bind(user)
            .fetch_one(executor)
            .await?;
    Ok(count)
}

/// Deletes all recovery codes of a user.
pub async fn delete_recovery_codes(tx: &mut WriteTx, user: UserId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = $1")
        .bind(user)
        .execute(tx)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Pending second-factor sign-ins

/// A password-checked sign-in that waits for the second factor.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ChallengeRow {
    /// The id.
    pub id: i64,
    /// The user whose password was right.
    pub user_id: UserId,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it ends.
    pub expires_at: Timestamp,
    /// Wrong answers so far.
    pub failures: i64,
}

/// Stores a pending sign-in and returns its id.
pub async fn insert_challenge(
    tx: &mut WriteTx,
    token_hash: &str,
    user: UserId,
    now: Timestamp,
    expires_at: Timestamp,
) -> Result<i64, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO second_factor_challenges (token_hash, user_id, created_at, expires_at) \
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(token_hash)
    .bind(user)
    .bind(now)
    .bind(expires_at)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The pending sign-in whose token hashes to `token_hash`.
pub async fn find_challenge<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    token_hash: &str,
) -> Result<Option<ChallengeRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, user_id, created_at, expires_at, failures FROM second_factor_challenges WHERE token_hash = $1",
    )
    .bind(token_hash)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Counts a wrong answer and returns the number of failures now.
pub async fn add_challenge_failure(tx: &mut WriteTx, id: i64) -> Result<i64, StoreError> {
    let count = sqlx::query_scalar(
        "UPDATE second_factor_challenges SET failures = failures + 1 WHERE id = $1 RETURNING failures",
    )
    .bind(id)
    .fetch_optional(tx)
    .await?;
    Ok(count.unwrap_or(i64::MAX))
}

/// Deletes a pending sign-in.
pub async fn delete_challenge(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM second_factor_challenges WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes the pending sign-ins that ended by `now`, and the WebAuthn ceremonies that did. Returns how
/// many rows went.
pub async fn delete_expired(tx: &mut WriteTx, now: Timestamp) -> Result<u64, StoreError> {
    let a = sqlx::query("DELETE FROM second_factor_challenges WHERE expires_at <= $1")
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let b = sqlx::query("DELETE FROM webauthn_ceremonies WHERE expires_at <= $1")
        .bind(now)
        .execute(tx)
        .await?
        .rows_affected();
    Ok(a + b)
}

// ---------------------------------------------------------------------------------------------------
// WebAuthn credentials

/// A registered credential.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CredentialRow {
    /// The id (not the credential id of the authenticator).
    pub id: i64,
    /// The owner.
    pub user_id: UserId,
    /// The name the user gave.
    pub name: String,
    /// `passkey` or `security_key`.
    pub kind: String,
    /// The credential id the authenticator made.
    pub credential_id: Vec<u8>,
    /// The COSE_Key of the public key.
    pub public_key: Vec<u8>,
    /// The COSE algorithm.
    pub algorithm: i64,
    /// The last signature counter.
    pub sign_count: i64,
    /// When it was registered.
    pub created_at: Timestamp,
    /// When it was last used to sign in.
    pub last_used_at: Option<Timestamp>,
}

macro_rules! credential_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, user_id, name, kind, credential_id, public_key, algorithm, sign_count, created_at, \
             last_used_at FROM webauthn_credentials ",
            $tail
        )
    };
}

/// A credential to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewCredential<'a> {
    /// The owner.
    pub user_id: UserId,
    /// The name.
    pub name: &'a str,
    /// `passkey` or `security_key`.
    pub kind: &'a str,
    /// The credential id.
    pub credential_id: &'a [u8],
    /// The COSE_Key.
    pub public_key: &'a [u8],
    /// The COSE algorithm.
    pub algorithm: i64,
    /// The counter at registration.
    pub sign_count: i64,
    /// Registration time.
    pub now: Timestamp,
}

/// Inserts a credential and returns its id. A credential id already registered violates the unique
/// index.
pub async fn insert_credential(tx: &mut WriteTx, credential: &NewCredential<'_>) -> Result<i64, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO webauthn_credentials (user_id, name, kind, credential_id, public_key, algorithm, \
         sign_count, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(credential.user_id)
    .bind(credential.name)
    .bind(credential.kind)
    .bind(credential.credential_id)
    .bind(credential.public_key)
    .bind(credential.algorithm)
    .bind(credential.sign_count)
    .bind(credential.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The credentials of a user, oldest first.
pub async fn list_credentials<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Vec<CredentialRow>, StoreError> {
    let rows = sqlx::query_as(credential_select!("WHERE user_id = $1 ORDER BY id"))
        .bind(user)
        .fetch_all(executor)
        .await?;
    Ok(rows)
}

/// The credential an authenticator knows by this credential id.
pub async fn find_credential<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    credential_id: &[u8],
) -> Result<Option<CredentialRow>, StoreError> {
    let row = sqlx::query_as(credential_select!("WHERE credential_id = $1"))
        .bind(credential_id)
        .fetch_optional(executor)
        .await?;
    Ok(row)
}

/// The credential with this id.
pub async fn get_credential<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: i64,
) -> Result<Option<CredentialRow>, StoreError> {
    let row = sqlx::query_as(credential_select!("WHERE id = $1"))
        .bind(id)
        .fetch_optional(executor)
        .await?;
    Ok(row)
}

/// Records a use: the counter and the time.
pub async fn touch_credential(
    tx: &mut WriteTx,
    id: i64,
    sign_count: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE webauthn_credentials SET sign_count = $2, last_used_at = $3 WHERE id = $1")
        .bind(id)
        .bind(sign_count)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Renames a credential. Returns whether it exists.
pub async fn rename_credential(tx: &mut WriteTx, id: i64, name: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE webauthn_credentials SET name = $2 WHERE id = $1")
        .bind(id)
        .bind(name)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes a credential. Returns whether it existed.
pub async fn delete_credential(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM webauthn_credentials WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

// ---------------------------------------------------------------------------------------------------
// WebAuthn ceremonies

/// A started ceremony.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CeremonyRow {
    /// `register`, `passkey` or `second_factor`.
    pub purpose: String,
    /// The user it was started for; `None` for `passkey`.
    pub user_id: Option<UserId>,
    /// The kind to register (`passkey` or `security_key`) for `register`.
    pub kind: Option<String>,
    /// The challenge.
    pub challenge: Vec<u8>,
    /// When it ends.
    pub expires_at: Timestamp,
}

/// A ceremony to store.
#[derive(Clone, Copy, Debug)]
pub struct NewCeremony<'a> {
    /// The lowercase hex SHA-256 of the token the client sends back.
    pub token_hash: &'a str,
    /// `register`, `passkey` or `second_factor`.
    pub purpose: &'a str,
    /// The user it is for; `None` for `passkey`.
    pub user_id: Option<UserId>,
    /// The kind to register (`passkey` or `security_key`) for `register`.
    pub kind: Option<&'a str>,
    /// The challenge.
    pub challenge: &'a [u8],
    /// Start time.
    pub now: Timestamp,
    /// When it ends.
    pub expires_at: Timestamp,
}

/// Stores a started ceremony.
pub async fn insert_ceremony(tx: &mut WriteTx, ceremony: &NewCeremony<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO webauthn_ceremonies (token_hash, purpose, user_id, kind, challenge, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(ceremony.token_hash)
    .bind(ceremony.purpose)
    .bind(ceremony.user_id)
    .bind(ceremony.kind)
    .bind(ceremony.challenge)
    .bind(ceremony.now)
    .bind(ceremony.expires_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Takes the ceremony with this token out of the table (a challenge is single use): returns it and
/// deletes it.
pub async fn take_ceremony(tx: &mut WriteTx, token_hash: &str) -> Result<Option<CeremonyRow>, StoreError> {
    let row = sqlx::query_as(
        "DELETE FROM webauthn_ceremonies WHERE token_hash = $1 RETURNING purpose, user_id, kind, challenge, expires_at",
    )
    .bind(token_hash)
    .fetch_optional(tx)
    .await?;
    Ok(row)
}

// ---------------------------------------------------------------------------------------------------
// Summary

/// Whether the user has a second factor: a confirmed TOTP secret or a registered credential.
pub async fn has_second_factor<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<bool, StoreError> {
    let has = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_totp WHERE user_id = $1 AND confirmed_at IS NOT NULL) \
         OR EXISTS (SELECT 1 FROM webauthn_credentials WHERE user_id = $1)",
    )
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(has)
}
