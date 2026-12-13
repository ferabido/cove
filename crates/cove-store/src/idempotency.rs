//! The `idempotency_keys` table (migration `0007_idempotency_keys.sql`): keys of the create tools and a
//! reference to what they created. The rules live in `cove-core`.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A key to remember.
#[derive(Clone, Copy, Debug)]
pub struct NewKey<'a> {
    /// Who (`user:<id>` or `system`).
    pub actor: &'a str,
    /// The tool.
    pub tool: &'a str,
    /// The client's key.
    pub key: &'a str,
    /// The id of what was created.
    pub result_id: i64,
    /// When it was created.
    pub now: Timestamp,
    /// When the key stops counting.
    pub expires_at: Timestamp,
}

/// The id a still valid key refers to.
pub async fn find<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    actor: &str,
    tool: &str,
    key: &str,
    now: Timestamp,
) -> Result<Option<i64>, StoreError> {
    let id = sqlx::query_scalar(
        "SELECT result_id FROM idempotency_keys \
         WHERE actor = $1 AND tool = $2 AND key = $3 AND expires_at > $4",
    )
    .bind(actor)
    .bind(tool)
    .bind(key)
    .bind(now)
    .fetch_optional(executor)
    .await?;
    Ok(id)
}

/// Removes the keys that expired, and stores `key`, replacing an expired one with the same name.
pub async fn remember(tx: &mut WriteTx, key: &NewKey<'_>) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM idempotency_keys WHERE expires_at <= $1")
        .bind(key.now)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO idempotency_keys (actor, tool, key, result_id, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (actor, tool, key) DO NOTHING",
    )
    .bind(key.actor)
    .bind(key.tool)
    .bind(key.key)
    .bind(key.result_id)
    .bind(key.now)
    .bind(key.expires_at)
    .execute(tx)
    .await?;
    Ok(())
}
