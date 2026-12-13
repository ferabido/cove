//! The `repository_collaborators` table (migration `0008_permissions.sql`): the users who may work on a
//! repository besides its owner, each with a role (`read`, `write` or `admin`).
//!
//! Rules (who may add whom, what a role allows) live in `cove-core`; this module only stores and finds
//! rows. Rows are read together with the user's name.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A collaborator as stored, with the user's names and state.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CollaboratorRow {
    /// The repository.
    pub repository_id: RepoId,
    /// The user.
    pub user_id: UserId,
    /// The user's name.
    pub user_name: String,
    /// The user's name in lowercase (the sort key of lists).
    pub user_lower_name: String,
    /// The user's display name, empty when not given.
    pub display_name: String,
    /// `read`, `write` or `admin`.
    pub role: String,
    /// When the user was added.
    pub created_at: Timestamp,
    /// When the role last changed.
    pub updated_at: Timestamp,
}

/// Inserts a collaborator. One that exists is [`StoreError::Conflict`]; an unknown repository or user
/// [`StoreError::ForeignKey`].
pub async fn insert(
    tx: &mut WriteTx,
    repo: RepoId,
    user: UserId,
    role: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO repository_collaborators (repository_id, user_id, role, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $4)",
    )
    .bind(repo)
    .bind(user)
    .bind(role)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The collaborator `user` of `repo`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    user: UserId,
) -> Result<Option<CollaboratorRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT c.repository_id, c.user_id, u.name AS user_name, u.lower_name AS user_lower_name, \
         u.display_name, c.role, c.created_at, c.updated_at \
         FROM repository_collaborators c JOIN users u ON u.id = c.user_id \
         WHERE c.repository_id = $1 AND c.user_id = $2",
    )
    .bind(repo)
    .bind(user)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The role of `user` on `repo`, if they are a collaborator.
pub async fn role_of<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    user: UserId,
) -> Result<Option<String>, StoreError> {
    let role = sqlx::query_scalar(
        "SELECT role FROM repository_collaborators WHERE repository_id = $1 AND user_id = $2",
    )
    .bind(repo)
    .bind(user)
    .fetch_optional(executor)
    .await?;
    Ok(role)
}

/// Changes the role of a collaborator. [`StoreError::NotFound`] when `user` is no collaborator of `repo`.
pub async fn set_role(
    tx: &mut WriteTx,
    repo: RepoId,
    user: UserId,
    role: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repository_collaborators SET role = $3, updated_at = $4 \
         WHERE repository_id = $1 AND user_id = $2",
    )
    .bind(repo)
    .bind(user)
    .bind(role)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Removes a collaborator. [`StoreError::NotFound`] when `user` is no collaborator of `repo`.
pub async fn delete(tx: &mut WriteTx, repo: RepoId, user: UserId) -> Result<(), StoreError> {
    let done = sqlx::query("DELETE FROM repository_collaborators WHERE repository_id = $1 AND user_id = $2")
        .bind(repo)
        .bind(user)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListCollaborators<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// Only collaborators after this `(lowercase user name, user id)` (the cursor).
    pub after: Option<(&'a str, UserId)>,
    /// At most this many rows.
    pub limit: u32,
}

/// The collaborators of a repository, ordered by the users' lowercase names, then id.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListCollaborators<'_>,
) -> Result<Vec<CollaboratorRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT c.repository_id, c.user_id, u.name AS user_name, u.lower_name AS user_lower_name, \
         u.display_name, c.role, c.created_at, c.updated_at \
         FROM repository_collaborators c JOIN users u ON u.id = c.user_id WHERE c.repository_id = ",
    );
    query.push_bind(filter.repository_id);
    if let Some((name, id)) = filter.after {
        query
            .push(" AND (u.lower_name, u.id) > (")
            .push_bind(name)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY u.lower_name, u.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    let rows = query.build_query_as().fetch_all(executor).await?;
    Ok(rows)
}

/// Removes the collaborators of `repo` who are `owner` itself or members of the organization `owner`
/// (the new owner of a transferred repository: their access comes from the owner now) and returns them
/// with their roles, ordered by user id.
// Ported from Gitea (MIT), services/repository/transfer.go (`transferOwnership`), see THIRD-PARTY-NOTICES.md.
pub async fn remove_owner_side(
    tx: &mut WriteTx,
    repo: RepoId,
    owner: UserId,
) -> Result<Vec<(UserId, String)>, StoreError> {
    let mut removed: Vec<(UserId, String)> = sqlx::query_as(concat!(
        "DELETE FROM repository_collaborators WHERE repository_id = $1 AND (user_id = $2 OR ",
        org_member_sql!("$2", "repository_collaborators.user_id"),
        ") RETURNING user_id, role"
    ))
    .bind(repo)
    .bind(owner)
    .fetch_all(tx)
    .await?;
    removed.sort();
    Ok(removed)
}
