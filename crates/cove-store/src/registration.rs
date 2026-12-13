//! Sign-ups waiting for approval (migration `0022_pending_registrations.sql`).
//!
//! The registration policy and the e-mail domain allow-list are `meta` entries (see `crate::meta`); the
//! rules around them live in `cove-core`.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Marks a user as waiting for approval.
pub async fn add_pending(tx: &mut WriteTx, user: UserId, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO pending_registrations (user_id, created_at) VALUES ($1, $2) \
         ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Removes the mark; whether the user was waiting.
pub async fn remove_pending(tx: &mut WriteTx, user: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM pending_registrations WHERE user_id = $1")
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Whether the user is waiting for approval.
pub async fn is_pending<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<bool, StoreError> {
    let waiting =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pending_registrations WHERE user_id = $1)")
            .bind(user)
            .fetch_one(executor)
            .await?;
    Ok(waiting)
}

/// The users waiting for approval, oldest first, at most `limit`.
pub async fn list_pending<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    limit: u32,
) -> Result<Vec<UserId>, StoreError> {
    let ids =
        sqlx::query_scalar("SELECT user_id FROM pending_registrations ORDER BY created_at, user_id LIMIT $1")
            .bind(i64::from(limit))
            .fetch_all(executor)
            .await?;
    Ok(ids)
}
