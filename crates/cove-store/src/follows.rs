//! The `user_follows` table (migration `0126_follows.sql`): who follows whom.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Makes `follower` follow `followed`; whether the follow is new.
pub async fn insert(
    tx: &mut WriteTx,
    follower: UserId,
    followed: UserId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO user_follows (follower_id, followed_id, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (follower_id, followed_id) DO NOTHING",
    )
    .bind(follower)
    .bind(followed)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Ends the follow; whether there was one.
pub async fn delete(tx: &mut WriteTx, follower: UserId, followed: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM user_follows WHERE follower_id = $1 AND followed_id = $2")
        .bind(follower)
        .bind(followed)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether `follower` follows `followed`.
pub async fn is_following<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    follower: UserId,
    followed: UserId,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_follows WHERE follower_id = $1 AND followed_id = $2)",
    )
    .bind(follower)
    .bind(followed)
    .fetch_one(executor)
    .await?)
}

/// A person in a follow list.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PersonRow {
    /// The user.
    pub user_id: UserId,
    /// Their name.
    pub name: String,
    /// Their display name.
    pub display_name: String,
    /// Since when the follow exists.
    pub followed_at: Timestamp,
}

/// The position after which a page starts: the time and the user id of the last row.
pub type After = (Timestamp, i64);

/// The active users who follow `user` (`followers`) or whom `user` follows, newest first.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
    followers: bool,
    after: Option<After>,
    limit: u32,
) -> Result<Vec<PersonRow>, StoreError> {
    let (join, other, own) = if followers {
        ("f.follower_id", "f.follower_id", "f.followed_id")
    } else {
        ("f.followed_id", "f.followed_id", "f.follower_id")
    };
    let mut query = sqlx::QueryBuilder::<Sqlite>::new(format!(
        "SELECT u.id AS user_id, u.name, u.display_name, f.created_at AS followed_at \
         FROM user_follows f JOIN users u ON u.id = {join} WHERE u.state = 'active' AND u.kind = 'user' \
         AND {own} = "
    ));
    query.push_bind(user);
    if let Some((time, id)) = after {
        query
            .push(format!(" AND (f.created_at, {other}) < ("))
            .push_bind(time)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(format!(" ORDER BY f.created_at DESC, {other} DESC LIMIT "))
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// How many active users follow `user` and how many `user` follows.
pub async fn counts<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<(i64, i64), StoreError> {
    Ok(sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM user_follows f JOIN users u ON u.id = f.follower_id \
         WHERE f.followed_id = $1 AND u.state = 'active'), \
         (SELECT COUNT(*) FROM user_follows f JOIN users u ON u.id = f.followed_id \
         WHERE f.follower_id = $1 AND u.state = 'active')",
    )
    .bind(user)
    .fetch_one(executor)
    .await?)
}
