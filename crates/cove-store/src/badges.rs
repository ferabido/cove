//! The `user_badges` table (migration `0196_user_badges.sql`): the badges administrators award.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A badge of a user.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct BadgeRow {
    /// The id.
    pub id: i64,
    /// The slug.
    pub slug: String,
    /// What it stands for; may be empty.
    pub description: String,
    /// The address of its image; may be empty.
    pub image_url: String,
}

/// The badges of a user, oldest first.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Vec<BadgeRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, slug, description, image_url FROM user_badges WHERE user_id = $1 ORDER BY id",
    )
    .bind(user)
    .fetch_all(executor)
    .await?)
}

/// How many badges a user has.
pub async fn count<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM user_badges WHERE user_id = $1")
            .bind(user)
            .fetch_one(executor)
            .await?,
    )
}

/// Awards a badge; whether it is new.
pub async fn insert(tx: &mut WriteTx, user: UserId, slug: &str, now: Timestamp) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO user_badges (user_id, slug, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id, slug) DO NOTHING",
    )
    .bind(user)
    .bind(slug)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Takes a badge away; whether the user had it.
pub async fn delete(tx: &mut WriteTx, user: UserId, slug: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM user_badges WHERE user_id = $1 AND slug = $2")
        .bind(user)
        .bind(slug)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}
