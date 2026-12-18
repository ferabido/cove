//! The tables behind e-mail: the notification mail preferences (migration `0051_mail_preferences.sql`), the
//! addresses of users (`0053_user_emails.sql`) and the mailed tokens (`0054_email_tokens.sql`).
//! The rules are in `cove-core`.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The explicit choices of a user as `(class, enabled)`.
pub async fn preferences<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<Vec<(String, bool)>, StoreError> {
    let rows: Vec<(String, Flag)> =
        sqlx::query_as("SELECT class, enabled FROM mail_preferences WHERE user_id = $1 ORDER BY class")
            .bind(user)
            .fetch_all(executor)
            .await?;
    Ok(rows.into_iter().map(|(class, on)| (class, on.0)).collect())
}

/// Stores one choice, replacing an earlier one.
pub async fn set_preference(
    tx: &mut WriteTx,
    user: UserId,
    class: &str,
    enabled: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO mail_preferences (user_id, class, enabled, updated_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (user_id, class) DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at",
    )
    .bind(user)
    .bind(class)
    .bind(flag(enabled))
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Addresses

/// One address of a user.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct EmailRow {
    /// The id.
    pub id: i64,
    /// The owner.
    pub user_id: UserId,
    /// The address as given.
    pub email: String,
    /// The address in lowercase (unique).
    pub lower_email: String,
    /// The primary address (the one in `users.email`).
    #[sqlx(try_from = "Flag")]
    pub is_primary: bool,
    /// When it was verified; `None` while it is not.
    pub verified_at: Option<Timestamp>,
    /// Shown on the profile to others (only when verified).
    #[sqlx(try_from = "Flag")]
    pub public: bool,
    /// When it was added.
    pub created_at: Timestamp,
}

/// The addresses of a user, the primary one first.
pub async fn emails<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<Vec<EmailRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT id, user_id, email, lower_email, is_primary, verified_at, public, created_at \
         FROM user_emails WHERE user_id = $1 ORDER BY is_primary DESC, id",
    )
    .bind(user)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// One address by id.
pub async fn email<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: i64,
) -> Result<Option<EmailRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, user_id, email, lower_email, is_primary, verified_at, public, created_at \
         FROM user_emails WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The address with this lowercase text, whoever has it.
pub async fn email_by_lower<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_email: &str,
) -> Result<Option<EmailRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, user_id, email, lower_email, is_primary, verified_at, public, created_at \
         FROM user_emails WHERE lower_email = $1",
    )
    .bind(lower_email)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Adds a non-primary address; `verified_at` is `None` until it is confirmed.
pub async fn insert_email(
    tx: &mut WriteTx,
    user: UserId,
    email: &str,
    lower_email: &str,
    verified_at: Option<Timestamp>,
    now: Timestamp,
) -> Result<i64, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO user_emails (user_id, email, lower_email, is_primary, verified_at, public, created_at) \
         VALUES ($1, $2, $3, 0, $4, 0, $5) RETURNING id",
    )
    .bind(user)
    .bind(email)
    .bind(lower_email)
    .bind(verified_at)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Deletes a non-primary address (its tokens go with it).
pub async fn delete_email(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM user_emails WHERE id = $1 AND is_primary = 0")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Marks an address verified (keeps an earlier verification time).
pub async fn set_email_verified(tx: &mut WriteTx, id: i64, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE user_emails SET verified_at = COALESCE(verified_at, $2) WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Sets whether others see an address.
pub async fn set_email_public(tx: &mut WriteTx, id: i64, public: bool) -> Result<(), StoreError> {
    sqlx::query("UPDATE user_emails SET public = $2 WHERE id = $1")
        .bind(id)
        .bind(flag(public))
        .execute(tx)
        .await?;
    Ok(())
}

/// Makes the address `id` of `user` the primary one: `users.email` follows.
pub async fn make_primary(tx: &mut WriteTx, user: UserId, id: i64, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE user_emails SET is_primary = 0 WHERE user_id = $1 AND is_primary = 1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE user_emails SET is_primary = 1 WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE users SET email = (SELECT email FROM user_emails WHERE id = $1), \
         lower_email = (SELECT lower_email FROM user_emails WHERE id = $1), updated_at = $3 WHERE id = $2",
    )
    .bind(id)
    .bind(user)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Replaces the primary address after `users.email` was changed (by the user or an administrator): the
/// old primary row goes, the new address is the primary one, verified or not.
pub async fn replace_primary(
    tx: &mut WriteTx,
    user: UserId,
    email: &str,
    lower_email: &str,
    verified_at: Option<Timestamp>,
    now: Timestamp,
) -> Result<i64, StoreError> {
    sqlx::query("DELETE FROM user_emails WHERE user_id = $1 AND is_primary = 1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    // The new address may have been one of the user's own other addresses.
    sqlx::query("DELETE FROM user_emails WHERE lower_email = $1 AND user_id = $2")
        .bind(lower_email)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let id = sqlx::query_scalar(
        "INSERT INTO user_emails (user_id, email, lower_email, is_primary, verified_at, public, created_at) \
         VALUES ($1, $2, $3, 1, $4, 0, $5) RETURNING id",
    )
    .bind(user)
    .bind(email)
    .bind(lower_email)
    .bind(verified_at)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Takes back the verification of the primary address (a sign-up that still has to confirm).
pub async fn unverify_primary(tx: &mut WriteTx, user: UserId) -> Result<(), StoreError> {
    sqlx::query("UPDATE user_emails SET verified_at = NULL WHERE user_id = $1 AND is_primary = 1")
        .bind(user)
        .execute(tx)
        .await?;
    Ok(())
}

/// How many addresses a user has.
pub async fn email_count<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar("SELECT COUNT(*) FROM user_emails WHERE user_id = $1")
        .bind(user)
        .fetch_one(executor)
        .await?;
    Ok(n)
}

/// The verified address a message to `lower_email` may go to, with the account state: `(user, address id,
/// address as given, state)`. `None` when no user has this address verified.
pub async fn verified_owner<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_email: &str,
) -> Result<Option<(UserId, i64, String, String)>, StoreError> {
    let row = sqlx::query_as(
        "SELECT e.user_id, e.id, e.email, u.state FROM user_emails e JOIN users u ON u.id = e.user_id \
         WHERE e.lower_email = $1 AND e.verified_at IS NOT NULL AND u.kind = 'user'",
    )
    .bind(lower_email)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The accounts that own the given addresses as **verified** addresses, in one query per 200 addresses:
/// `(lower address, user name, display name)`. Disabled accounts and organizations are left out; an address
/// that nobody owns (or has verified) has no row.
pub async fn verified_names<'e, E>(
    executor: E,
    lower_emails: &[String],
) -> Result<Vec<(String, String, String)>, StoreError>
where
    E: Executor<'e, Database = Db> + Copy,
{
    let mut found = Vec::new();
    for chunk in lower_emails.chunks(200) {
        let mut query = sqlx::QueryBuilder::<Db>::new(
            "SELECT e.lower_email, u.name, u.display_name FROM user_emails e JOIN users u ON u.id = e.user_id \
             WHERE e.verified_at IS NOT NULL AND u.kind = 'user' AND u.state = 'active' AND e.lower_email IN (",
        );
        let mut separated = query.separated(", ");
        for email in chunk {
            separated.push_bind(email);
        }
        separated.push_unseparated(")");
        let rows: Vec<(String, String, String)> = query.build_query_as().fetch_all(executor).await?;
        found.extend(rows);
    }
    Ok(found)
}

// ---------------------------------------------------------------------------------------------------
// Tokens

/// A mailed token as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TokenRow {
    /// The id.
    pub id: i64,
    /// `verify` or `reset`.
    pub purpose: String,
    /// The user it is for.
    pub user_id: UserId,
    /// The address to verify (`verify`).
    pub email_id: Option<i64>,
    /// When it stops working.
    pub expires_at: Timestamp,
    /// When it was used; `None` while it can still be.
    pub used_at: Option<Timestamp>,
}

/// Stores a token by the hash of its value.
pub async fn insert_token(
    tx: &mut WriteTx,
    purpose: &str,
    user: UserId,
    email_id: Option<i64>,
    token_hash: &str,
    now: Timestamp,
    expires_at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO email_tokens (purpose, user_id, email_id, token_hash, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(purpose)
    .bind(user)
    .bind(email_id)
    .bind(token_hash)
    .bind(now)
    .bind(expires_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// The token with this hash, used or expired too.
pub async fn token<'e>(
    executor: impl Executor<'e, Database = Db>,
    token_hash: &str,
) -> Result<Option<TokenRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, purpose, user_id, email_id, expires_at, used_at FROM email_tokens WHERE token_hash = $1",
    )
    .bind(token_hash)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Uses a token up: `true` only for the one call that finds it unused and not expired.
pub async fn use_token(tx: &mut WriteTx, id: i64, now: Timestamp) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE email_tokens SET used_at = $2 WHERE id = $1 AND used_at IS NULL AND expires_at > $2",
    )
    .bind(id)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Makes every unused token of a purpose of the user unusable (a new reset link replaces the old ones; a
/// password change ends them all).
pub async fn expire_tokens(
    tx: &mut WriteTx,
    user: UserId,
    purpose: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE email_tokens SET used_at = $3 WHERE user_id = $1 AND purpose = $2 AND used_at IS NULL",
    )
    .bind(user)
    .bind(purpose)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes tokens that expired before `before` or were used before it; returns how many.
pub async fn purge_tokens(tx: &mut WriteTx, before: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM email_tokens WHERE expires_at < $1 OR used_at < $1")
        .bind(before)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}

/// An address with the name of its owner, for the administrators' list.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct OwnedEmailRow {
    /// The id of the address.
    pub id: i64,
    /// The owner.
    pub user_id: UserId,
    /// The owner's name.
    pub name: String,
    /// The address as given.
    pub email: String,
    /// The primary address.
    #[sqlx(try_from = "Flag")]
    pub is_primary: bool,
    /// When it was verified; `None` while it is not.
    pub verified_at: Option<Timestamp>,
}

/// Every address of every active or disabled person, by id; `needle` (already lowercase, no wildcards)
/// keeps those whose address or owner's name contains it. A page starts after the id `after`.
pub async fn all_emails<'e>(
    executor: impl Executor<'e, Database = Db>,
    needle: Option<&str>,
    after: Option<i64>,
    limit: u32,
) -> Result<Vec<OwnedEmailRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new(
        "SELECT e.id, e.user_id, u.name, e.email, e.is_primary, e.verified_at \
         FROM user_emails e JOIN users u ON u.id = e.user_id WHERE u.kind = 'user'",
    );
    if let Some(needle) = needle {
        let escaped = needle
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        query
            .push(" AND (e.lower_email LIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR u.lower_name LIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\')");
    }
    if let Some(after) = after {
        query.push(" AND e.id > ").push_bind(after);
    }
    query.push(" ORDER BY e.id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
