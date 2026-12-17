//! Watching repositories and subscribing to issues (migration `0049_watching.sql`).
//!
//! Rules (the levels, who is notified, who may watch what) live in `cove_core::notifications`; this module
//! stores and finds rows. Lists are keyset-paginated and bounded.

use crate::db::Db;
use crate::flag::{Flag, OptFlag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::grants::TeamUnit;
use crate::ids::{IssueId, RepoId, UserId};
use crate::repos::{Visible, push_visibility_for};
use crate::store::WriteTx;
use crate::time::Timestamp;

// ---------------------------------------------------------------------------------------------------
// Repository watches

/// A watched repository, with its names.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct WatchRow {
    /// The repository.
    pub repository_id: RepoId,
    /// The owner's name.
    pub owner_name: String,
    /// The repository's name.
    pub name: String,
    /// `all` or `ignoring`.
    pub level: String,
    /// When the user chose it.
    pub created_at: Timestamp,
}

/// The stored level of a user on a repository (`all` or `ignoring`); `None`: the default.
pub async fn watch_level<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    user: UserId,
) -> Result<Option<String>, StoreError> {
    let level =
        sqlx::query_scalar("SELECT level FROM repository_watches WHERE repository_id = $1 AND user_id = $2")
            .bind(repo)
            .bind(user)
            .fetch_optional(executor)
            .await?;
    Ok(level)
}

/// Sets the level of a user on a repository: `Some("all")` or `Some("ignoring")`, or `None` for the default
/// (the row goes). Returns the level it was before.
pub async fn set_watch(
    tx: &mut WriteTx,
    repo: RepoId,
    user: UserId,
    level: Option<&str>,
    now: Timestamp,
) -> Result<Option<String>, StoreError> {
    let before = watch_level(&mut *tx, repo, user).await?;
    match level {
        Some(level) => {
            sqlx::query(
                "INSERT INTO repository_watches (repository_id, user_id, level, created_at) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT (repository_id, user_id) DO UPDATE SET level = excluded.level",
            )
            .bind(repo)
            .bind(user)
            .bind(level)
            .bind(now)
            .execute(tx)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM repository_watches WHERE repository_id = $1 AND user_id = $2")
                .bind(repo)
                .bind(user)
                .execute(tx)
                .await?;
        }
    }
    Ok(before)
}

/// Makes the user watch the repository at `level` unless they have chosen a level already (automatic
/// watching: the owner of a new repository, a new collaborator). Returns whether a row was made.
pub async fn watch_unless_chosen(
    tx: &mut WriteTx,
    repo: RepoId,
    user: UserId,
    level: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO repository_watches (repository_id, user_id, level, created_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (repository_id, user_id) DO NOTHING",
    )
    .bind(repo)
    .bind(user)
    .bind(level)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The repositories a user has a stored level on, after `after` (a repository id), in id order. The
/// caller filters what the viewer may see.
pub async fn list_watches<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    visible: Visible,
    only: Option<&[RepoId]>,
    level: Option<&str>,
    after: Option<RepoId>,
    limit: u32,
) -> Result<Vec<WatchRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(
        "SELECT w.repository_id, u.name AS owner_name, r.name, w.level, w.created_at \
         FROM repository_watches w JOIN repositories r ON r.id = w.repository_id \
         JOIN users u ON u.id = r.owner_id WHERE w.user_id = ",
    );
    query.push_bind(user);
    push_visibility_for(&mut query, visible, only, TeamUnit::Code);
    if let Some(level) = level {
        query.push(" AND w.level = ").push_bind(level.to_owned());
    }
    if let Some(after) = after {
        query.push(" AND w.repository_id > ").push_bind(after);
    }
    query
        .push(" ORDER BY w.repository_id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The users who watch everything of a repository, or ignore it, at most `limit`, in id order.
pub async fn repository_watchers<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    limit: u32,
) -> Result<Vec<(UserId, String)>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT user_id, level FROM repository_watches WHERE repository_id = $1 ORDER BY user_id LIMIT $2",
    )
    .bind(repo)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// How many users watch a repository at the level `all`.
pub async fn count_watchers<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<i64, StoreError> {
    let count = sqlx::query_scalar(
        "SELECT count(*) FROM repository_watches WHERE repository_id = $1 AND level = 'all'",
    )
    .bind(repo)
    .fetch_one(executor)
    .await?;
    Ok(count)
}

// ---------------------------------------------------------------------------------------------------
// Subscriptions

/// A user's subscription to an issue.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SubscriptionRow {
    /// The user.
    pub user_id: UserId,
    /// Following (`true`) or muted (`false`).
    #[sqlx(try_from = "Flag")]
    pub subscribed: bool,
    /// Why the row exists: `manual`, `author`, `commenter`, `mentioned`, `assigned` or `reviewer`.
    pub source: String,
}

/// The subscription of one user to one issue.
pub async fn subscription<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    user: UserId,
) -> Result<Option<SubscriptionRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT user_id, subscribed, source FROM issue_subscriptions WHERE issue_id = $1 AND user_id = $2",
    )
    .bind(issue)
    .bind(user)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The subscriptions (following and muted) of an issue, at most `limit`, in user order.
pub async fn subscriptions_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<SubscriptionRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT user_id, subscribed, source FROM issue_subscriptions WHERE issue_id = $1 \
         ORDER BY user_id LIMIT $2",
    )
    .bind(issue)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// What one user chose about one thread and its repository, in one query.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ThreadChoice {
    /// Following (`Some(true)`), muted (`Some(false)`) or no subscription (`None`).
    #[sqlx(try_from = "OptFlag")]
    pub subscribed: Option<bool>,
    /// Why the subscription exists.
    pub source: Option<String>,
    /// The stored level on the repository (`all` or `ignoring`); `None`: the default.
    pub level: Option<String>,
}

/// The choices of `user` about the thread `issue` of `repo`, in one query.
pub async fn thread_choice<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    issue: IssueId,
    user: UserId,
) -> Result<ThreadChoice, StoreError> {
    let row = sqlx::query_as(
        "SELECT (SELECT subscribed FROM issue_subscriptions WHERE issue_id = $2 AND user_id = $3) AS subscribed, \
         (SELECT source FROM issue_subscriptions WHERE issue_id = $2 AND user_id = $3) AS source, \
         (SELECT level FROM repository_watches WHERE repository_id = $1 AND user_id = $3) AS level",
    )
    .bind(repo)
    .bind(issue)
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(row)
}

/// How many users follow an issue.
pub async fn count_subscribers<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<i64, StoreError> {
    let count =
        sqlx::query_scalar("SELECT count(*) FROM issue_subscriptions WHERE issue_id = $1 AND subscribed = 1")
            .bind(issue)
            .fetch_one(executor)
            .await?;
    Ok(count)
}

/// Sets a subscription whatever it was (an explicit choice, or a direct mention or assignment).
pub async fn set_subscription(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    subscribed: bool,
    source: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO issue_subscriptions (issue_id, user_id, subscribed, source, created_at) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (issue_id, user_id) \
         DO UPDATE SET subscribed = excluded.subscribed, source = excluded.source",
    )
    .bind(issue)
    .bind(user)
    .bind(flag(subscribed))
    .bind(source)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Subscribes automatically: only when the user has no subscription yet (a user who muted an issue stays
/// muted). Returns whether a row was made.
pub async fn subscribe_unless_chosen(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    source: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO issue_subscriptions (issue_id, user_id, subscribed, source, created_at) \
         VALUES ($1, $2, 1, $3, $4) ON CONFLICT (issue_id, user_id) DO NOTHING",
    )
    .bind(issue)
    .bind(user)
    .bind(source)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}
