//! The `user_blocks` table (migration `0195_user_blocks.sql`): who blocks whom.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Blocks `blocked` for `blocker`; whether the block is new (a repeated block keeps its first note).
pub async fn insert(
    tx: &mut WriteTx,
    blocker: UserId,
    blocked: UserId,
    note: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO user_blocks (blocker_id, blocked_id, note, created_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (blocker_id, blocked_id) DO NOTHING",
    )
    .bind(blocker)
    .bind(blocked)
    .bind(note)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Removes the block; whether there was one.
pub async fn delete(tx: &mut WriteTx, blocker: UserId, blocked: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM user_blocks WHERE blocker_id = $1 AND blocked_id = $2")
        .bind(blocker)
        .bind(blocked)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether `blocker` blocks `blocked`.
pub async fn is_blocked<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    blocker: UserId,
    blocked: UserId,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_blocks WHERE blocker_id = $1 AND blocked_id = $2)",
    )
    .bind(blocker)
    .bind(blocked)
    .fetch_one(executor)
    .await?)
}

/// A blocked user in a list.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct BlockRow {
    /// The blocked user.
    pub user_id: UserId,
    /// Their name.
    pub name: String,
    /// Their display name.
    pub display_name: String,
    /// Why, as the blocker wrote it.
    pub note: String,
    /// Since when.
    pub created_at: Timestamp,
}

/// The users `blocker` blocks, newest first; a page starts after `(time, user id)` of the last row.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    blocker: UserId,
    after: Option<(Timestamp, i64)>,
    limit: u32,
) -> Result<Vec<BlockRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new(
        "SELECT u.id AS user_id, u.name, u.display_name, b.note, b.created_at \
         FROM user_blocks b JOIN users u ON u.id = b.blocked_id WHERE b.blocker_id = ",
    );
    query.push_bind(blocker);
    if let Some((time, id)) = after {
        query
            .push(" AND (b.created_at, b.blocked_id) < (")
            .push_bind(time)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY b.created_at DESC, b.blocked_id DESC LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
