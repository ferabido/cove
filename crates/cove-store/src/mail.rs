//! The tables behind e-mail: the notification mail preferences (migration `0051_mail_preferences.sql`).
//! The rules are in `cove-core`.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The explicit choices of a user as `(class, enabled)`.
pub async fn preferences<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Vec<(String, bool)>, StoreError> {
    let rows =
        sqlx::query_as("SELECT class, enabled FROM mail_preferences WHERE user_id = $1 ORDER BY class")
            .bind(user)
            .fetch_all(executor)
            .await?;
    Ok(rows)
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
    .bind(enabled)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}
