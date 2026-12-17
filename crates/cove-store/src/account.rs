//! Account deletion and data export (migration `0031_account_deletion.sql`, E04.11): what blocks a
//! deletion, the pending-deletion mark, the final delete, and the queries behind the data export.
//!
//! The rules (who may delete, the grace period, what the export contains) live in `cove_core::users`;
//! this module only stores and finds rows.

use crate::db::Db;
use crate::flag::Flag;
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A repository, by id and name.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepositoryName {
    /// The id.
    pub id: RepoId,
    /// The name of the repository.
    pub name: String,
}

/// An organization, by id and name.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct OrganizationName {
    /// The id.
    pub id: UserId,
    /// The name of the organization.
    pub name: String,
}

/// The repositories `user` owns, by name, at most `limit`.
pub async fn owned_repositories<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    limit: u32,
) -> Result<Vec<RepositoryName>, StoreError> {
    let rows =
        sqlx::query_as("SELECT id, name FROM repositories WHERE owner_id = $1 ORDER BY lower_name LIMIT $2")
            .bind(user)
            .bind(i64::from(limit))
            .fetch_all(executor)
            .await?;
    Ok(rows)
}

/// The organizations of which `user` is the only owner (the only member of the owners team), at most
/// `limit`.
pub async fn organizations_with_only_owner<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    limit: u32,
) -> Result<Vec<OrganizationName>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT o.id AS id, o.name AS name FROM users o \
         JOIN teams t ON t.organization_id = o.id AND t.role = 'owner' \
         JOIN team_members m ON m.team_id = t.id AND m.user_id = $1 \
         WHERE NOT EXISTS (SELECT 1 FROM team_members m2 WHERE m2.team_id = t.id AND m2.user_id <> $1) \
         ORDER BY o.lower_name LIMIT $2",
    )
    .bind(user)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// When the deletion of `user` is due; `None` when none is pending (or the user does not exist).
pub async fn deletion_due<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<Option<Timestamp>, StoreError> {
    let due: Option<Option<Timestamp>> =
        sqlx::query_scalar("SELECT deletion_due_at FROM users WHERE id = $1 AND kind = 'user'")
            .bind(user)
            .fetch_optional(executor)
            .await?;
    Ok(due.flatten())
}

/// Sets or clears the pending deletion of `user`.
pub async fn set_deletion_due(
    tx: &mut WriteTx,
    user: UserId,
    due: Option<Timestamp>,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE users SET deletion_due_at = $2 WHERE id = $1 AND kind = 'user'")
        .bind(user)
        .bind(due)
        .execute(tx)
        .await?;
    Ok(())
}

/// The users whose deletion is due at `now`, oldest due first, at most `limit`.
pub async fn due_for_deletion<'e>(
    executor: impl Executor<'e, Database = Db>,
    now: Timestamp,
    limit: u32,
) -> Result<Vec<(UserId, String)>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT id, name FROM users WHERE kind = 'user' AND deletion_due_at IS NOT NULL \
         AND deletion_due_at <= $1 ORDER BY deletion_due_at, id LIMIT $2",
    )
    .bind(now)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Deletes a user and everything that hangs on the account: tokens (no cascade in their table), and by
/// cascade sessions, grants, applications, memberships, collaborations, stars (with the counters), profile and avatar. Issues,
/// comments and their versions stay with their author set to NULL (the ghost). Returns whether the user
/// existed. A user who owns repositories is refused by the database (`ON DELETE RESTRICT`).
pub async fn delete_user(tx: &mut WriteTx, user: UserId) -> Result<bool, StoreError> {
    // The stars go by cascade; their counters are kept by hand (0052_stars.sql).
    sqlx::query(
        "UPDATE repositories SET star_count = star_count - 1 \
         WHERE id IN (SELECT repository_id FROM repository_stars WHERE user_id = $1)",
    )
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM access_tokens WHERE user_id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query("DELETE FROM users WHERE id = $1 AND kind = 'user'")
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

// ---------------------------------------------------------------------------------------------------
// Export

/// An issue (or pull request) a user opened, for the export.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct AuthoredIssue {
    /// The row id (the keyset of the pages).
    pub id: i64,
    /// `owner/name` of the repository.
    pub repository: String,
    /// The number in the repository.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: String,
    /// The title.
    pub title: String,
    /// The latest body.
    pub body: String,
    /// Whether it is closed.
    #[sqlx(try_from = "Flag")]
    pub is_closed: bool,
    /// When it was opened.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// The issues `user` opened after the row id `after`, oldest first, at most `limit`.
pub async fn authored_issues<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    after: i64,
    limit: u32,
) -> Result<Vec<AuthoredIssue>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT i.id AS id, o.name || '/' || r.name AS repository, i.number AS number, i.kind AS kind, \
         i.title AS title, i.body AS body, i.is_closed AS is_closed, i.created_at AS created_at, \
         i.updated_at AS updated_at \
         FROM issues i JOIN repositories r ON r.id = i.repository_id JOIN users o ON o.id = r.owner_id \
         WHERE i.author_id = $1 AND i.id > $2 ORDER BY i.id LIMIT $3",
    )
    .bind(user)
    .bind(after)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// A comment a user wrote, for the export.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct AuthoredComment {
    /// The row id (the keyset of the pages).
    pub id: i64,
    /// `owner/name` of the repository.
    pub repository: String,
    /// The number of the issue in the repository.
    pub issue_number: i64,
    /// The latest text.
    pub body: String,
    /// When it was written.
    pub created_at: Timestamp,
    /// When it was last edited.
    pub edited_at: Option<Timestamp>,
}

/// The comments `user` wrote after the row id `after`, oldest first, at most `limit`.
pub async fn authored_comments<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    after: i64,
    limit: u32,
) -> Result<Vec<AuthoredComment>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT t.id AS id, o.name || '/' || r.name AS repository, i.number AS issue_number, \
         t.body AS body, t.created_at AS created_at, t.edited_at AS edited_at \
         FROM issue_timeline t JOIN issues i ON i.id = t.issue_id JOIN repositories r ON r.id = i.repository_id \
         JOIN users o ON o.id = r.owner_id \
         WHERE t.actor_id = $1 AND t.kind = 'comment' AND t.id > $2 ORDER BY t.id LIMIT $3",
    )
    .bind(user)
    .bind(after)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// A team membership, for the export.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TeamMembership {
    /// The organization's name.
    pub organization: String,
    /// The team's name.
    pub team: String,
    /// The team's role.
    pub role: String,
}

/// The teams `user` is in, by organization and team name, at most `limit`.
pub async fn team_memberships<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    limit: u32,
) -> Result<Vec<TeamMembership>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT o.name AS organization, t.name AS team, t.role AS role FROM team_members m \
         JOIN teams t ON t.id = m.team_id JOIN users o ON o.id = t.organization_id \
         WHERE m.user_id = $1 ORDER BY o.lower_name, t.lower_name LIMIT $2",
    )
    .bind(user)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// A collaboration on a repository, for the export.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Collaboration {
    /// `owner/name` of the repository.
    pub repository: String,
    /// The role.
    pub role: String,
}

/// The repositories `user` collaborates on, at most `limit`.
pub async fn collaborations<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    limit: u32,
) -> Result<Vec<Collaboration>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT o.name || '/' || r.name AS repository, c.role AS role FROM repository_collaborators c \
         JOIN repositories r ON r.id = c.repository_id JOIN users o ON o.id = r.owner_id \
         WHERE c.user_id = $1 ORDER BY r.lower_name, r.id LIMIT $2",
    )
    .bind(user)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}
