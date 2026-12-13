//! The `meta` table: instance-wide facts as key/value pairs.
//!
//! Also the pattern for the query functions of later tables: reads take any executor of the store
//! ([`Reader`](crate::Reader), `&mut ReadTx`, `&mut WriteTx`), writes take `&mut WriteTx`.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The value stored under `key`, if any.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    key: &str,
) -> Result<Option<String>, StoreError> {
    let value = sqlx::query_scalar("SELECT value FROM meta WHERE key = $1")
        .bind(key)
        .fetch_optional(executor)
        .await?;
    Ok(value)
}

/// Stores `value` under `key`, replacing an earlier value.
pub async fn set(tx: &mut WriteTx, key: &str, value: &str, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO meta (key, value, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}
