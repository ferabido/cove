//! The `repository_stars` table and the counter `repositories.star_count` (migration `0052_stars.sql`).
//!
//! The counter changes in the same transaction as the row, and only when the row did: starring twice
//! counts once. Which stars a viewer may see is decided in `cove-core` and passed in as [`Visible`];
//! this module only turns it into SQL.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::repos::{RepoWithGrants, Visible, push_visibility, select_starred};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Stars `repo` for `user` at `now`. Returns whether the star is new (an existing one stays as it is and
/// the counter does not move). An unknown repository or user is [`StoreError::ForeignKey`].
pub async fn insert(
    tx: &mut WriteTx,
    repo: RepoId,
    user: UserId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO repository_stars (repository_id, user_id, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (repository_id, user_id) DO NOTHING",
    )
    .bind(repo)
    .bind(user)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query("UPDATE repositories SET star_count = star_count + 1 WHERE id = $1")
        .bind(repo)
        .execute(tx)
        .await?;
    Ok(true)
}

/// Removes the star of `user` on `repo`. Returns whether there was one.
pub async fn delete(tx: &mut WriteTx, repo: RepoId, user: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM repository_stars WHERE repository_id = $1 AND user_id = $2")
        .bind(repo)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query("UPDATE repositories SET star_count = star_count - 1 WHERE id = $1")
        .bind(repo)
        .execute(tx)
        .await?;
    Ok(true)
}

/// Whether `user` starred `repo`.
pub async fn is_starred<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    user: UserId,
) -> Result<bool, StoreError> {
    let found = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM repository_stars WHERE repository_id = $1 AND user_id = $2)",
    )
    .bind(repo)
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(found)
}

/// The star count of `repo`, as the counter holds it.
pub async fn count<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<i64, StoreError> {
    let count = sqlx::query_scalar("SELECT star_count FROM repositories WHERE id = $1")
        .bind(repo)
        .fetch_optional(executor)
        .await?;
    count.ok_or(StoreError::NotFound)
}

/// The number of star rows of `repo` (what the counter must equal; for tests and checks).
pub async fn count_rows<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<i64, StoreError> {
    let count = sqlx::query_scalar("SELECT COUNT(*) FROM repository_stars WHERE repository_id = $1")
        .bind(repo)
        .fetch_one(executor)
        .await?;
    Ok(count)
}

/// A user who starred a repository.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct StargazerRow {
    /// The user.
    pub user_id: UserId,
    /// The user's name.
    pub user_name: String,
    /// The user's display name, empty when not given.
    pub display_name: String,
    /// When they starred.
    pub starred_at: Timestamp,
}

/// The position after which a page starts: the time and the id (user or repository) of the last row.
pub type After = (Timestamp, i64);

/// The stargazers of `repo`, newest star first (then the larger user id first), after `after`; at most
/// `limit`. One query.
pub async fn list_stargazers<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    after: Option<After>,
    limit: u32,
) -> Result<Vec<StargazerRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new(
        "SELECT s.user_id, u.name AS user_name, u.display_name, s.created_at AS starred_at \
         FROM repository_stars s JOIN users u ON u.id = s.user_id WHERE s.repository_id = ",
    );
    query.push_bind(repo);
    if let Some((time, id)) = after {
        query
            .push(" AND (s.created_at, s.user_id) < (")
            .push_bind(time)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY s.created_at DESC, s.user_id DESC LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// A starred repository with the viewer's grants on it and the time of the star.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct StarredRow {
    /// The repository with the grants of the viewer.
    #[sqlx(flatten)]
    pub repo: RepoWithGrants,
    /// When the user starred it.
    pub starred_at: Timestamp,
}

/// The filter and position of [`list_starred`].
#[derive(Clone, Copy, Debug)]
pub struct ListStarred<'a> {
    /// Whose stars.
    pub user: UserId,
    /// The repositories the viewer may see.
    pub visible: Visible,
    /// Only these repositories (a token's restriction).
    pub only: Option<&'a [RepoId]>,
    /// The viewer whose grants are read with each row.
    pub viewer: Option<UserId>,
    /// Only rows after this position.
    pub after: Option<After>,
    /// At most this many rows.
    pub limit: u32,
}

/// The repositories `filter.user` starred and the viewer may see, newest star first. One query.
pub async fn list_starred<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListStarred<'_>,
) -> Result<Vec<StarredRow>, StoreError> {
    let mut query = select_starred(filter.viewer, filter.user);
    push_visibility(&mut query, filter.visible, filter.only);
    if let Some((time, id)) = filter.after {
        query
            .push(" AND (s.created_at, s.repository_id) < (")
            .push_bind(time)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY s.created_at DESC, s.repository_id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
