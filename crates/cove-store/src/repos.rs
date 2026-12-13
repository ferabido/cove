//! The `repositories` table (migration `0004_repositories.sql`).
//!
//! Rules (name forms, who may see or change what, the order of database and disk work) live in
//! `cove-core`; this module only stores and finds rows. Rows are read together with their owner's name.
//! Names are looked up by their lowercase form, which the caller computes.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;
use crate::users::like_prefix;

/// The columns of [`RepoRow`], in its order, for `FROM repositories r JOIN users u ON u.id = r.owner_id`.
const REPO_COLUMNS: &str = "r.id, r.owner_id, u.name AS owner_name, r.name, r.lower_name, r.description, \
     r.is_private, r.default_branch, r.object_format, r.is_empty, r.git_size, r.created_at, r.updated_at";

/// A repository as stored, with its owner's name.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepoRow {
    /// The id; also names the directory.
    pub id: RepoId,
    /// The owner.
    pub owner_id: UserId,
    /// The owner's name.
    pub owner_name: String,
    /// The name as given.
    pub name: String,
    /// The name in lowercase (unique per owner).
    pub lower_name: String,
    /// The description, empty when not given.
    pub description: String,
    /// Private (visible to the owner and administrators only) or public.
    pub is_private: bool,
    /// The short name of the default branch.
    pub default_branch: String,
    /// `sha1` or `sha256`.
    pub object_format: String,
    /// No references yet.
    pub is_empty: bool,
    /// Bytes of the object storage, as last measured.
    pub git_size: i64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

/// A repository to insert. It starts empty, with no objects.
#[derive(Clone, Copy, Debug)]
pub struct NewRepo<'a> {
    /// The owner.
    pub owner_id: UserId,
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The description.
    pub description: &'a str,
    /// Private or public.
    pub is_private: bool,
    /// The short name of the default branch.
    pub default_branch: &'a str,
    /// `sha1` or `sha256`.
    pub object_format: &'a str,
    /// Creation time (also the first `updated_at`).
    pub now: Timestamp,
}

/// Inserts a repository and returns its id. A name taken by the same owner is [`StoreError::Conflict`];
/// check with [`name_taken`] first.
pub async fn insert(tx: &mut WriteTx, repo: &NewRepo<'_>) -> Result<RepoId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO repositories (owner_id, name, lower_name, description, is_private, default_branch, \
         object_format, is_empty, git_size, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, 1, 0, $8, $8) RETURNING id",
    )
    .bind(repo.owner_id)
    .bind(repo.name)
    .bind(repo.lower_name)
    .bind(repo.description)
    .bind(repo.is_private)
    .bind(repo.default_branch)
    .bind(repo.object_format)
    .bind(repo.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Whether `owner` has a repository named `lower_name` other than `except`.
pub async fn name_taken<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner: UserId,
    lower_name: &str,
    except: Option<RepoId>,
) -> Result<bool, StoreError> {
    let taken = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM repositories WHERE owner_id = $1 AND lower_name = $2 \
         AND id <> COALESCE($3, 0))",
    )
    .bind(owner)
    .bind(lower_name)
    .bind(except)
    .fetch_one(executor)
    .await?;
    Ok(taken)
}

/// The repository with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: RepoId,
) -> Result<Option<RepoRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT r.id, r.owner_id, u.name AS owner_name, r.name, r.lower_name, r.description, r.is_private, \
         r.default_branch, r.object_format, r.is_empty, r.git_size, r.created_at, r.updated_at \
         FROM repositories r JOIN users u ON u.id = r.owner_id WHERE r.id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The repository `lower_name` of the user `owner_lower_name` (both lowercase).
pub async fn get_by_name<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner_lower_name: &str,
    lower_name: &str,
) -> Result<Option<RepoRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT r.id, r.owner_id, u.name AS owner_name, r.name, r.lower_name, r.description, r.is_private, \
         r.default_branch, r.object_format, r.is_empty, r.git_size, r.created_at, r.updated_at \
         FROM repositories r JOIN users u ON u.id = r.owner_id \
         WHERE u.lower_name = $1 AND r.lower_name = $2",
    )
    .bind(owner_lower_name)
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The changeable fields of a repository, written together by [`update`].
#[derive(Clone, Copy, Debug)]
pub struct RepoUpdate<'a> {
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The description.
    pub description: &'a str,
    /// Private or public.
    pub is_private: bool,
    /// The short name of the default branch.
    pub default_branch: &'a str,
    /// The time of the change.
    pub now: Timestamp,
}

/// Writes the changeable fields of a repository. [`StoreError::NotFound`] when there is no such
/// repository, [`StoreError::Conflict`] when the owner has another repository with the new name.
pub async fn update(tx: &mut WriteTx, id: RepoId, repo: &RepoUpdate<'_>) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET name = $2, lower_name = $3, description = $4, is_private = $5, \
         default_branch = $6, updated_at = $7 WHERE id = $1",
    )
    .bind(id)
    .bind(repo.name)
    .bind(repo.lower_name)
    .bind(repo.description)
    .bind(repo.is_private)
    .bind(repo.default_branch)
    .bind(repo.now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes a repository's row. [`StoreError::NotFound`] when there is no such repository.
///
/// Also deletes the rows of `access_token_repositories` naming it. That is safe: a token's restriction is
/// decided by its `restricted` flag, so a token restricted to this repository only admits nothing.
pub async fn delete(tx: &mut WriteTx, id: RepoId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM access_token_repositories WHERE repository_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query("DELETE FROM repositories WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Which repositories a list may show; decided by `cove-core`, applied here in SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visible {
    /// Every repository.
    All,
    /// Public repositories only.
    Public,
    /// Public repositories and the private ones of this owner.
    PublicOrOwnedBy(UserId),
}

/// The filter and position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListRepos<'a> {
    /// The repositories the actor may see.
    pub visible: Visible,
    /// Only these repositories (a token's restriction).
    pub only: Option<&'a [RepoId]>,
    /// Only repositories of the user with this lowercase name.
    pub owner_lower_name: Option<&'a str>,
    /// Only private (`true`) or only public (`false`) repositories.
    pub is_private: Option<bool>,
    /// Only names starting with this lowercase prefix.
    pub lower_name_prefix: Option<&'a str>,
    /// Only repositories after this `(lowercase name, id)` (the cursor).
    pub after: Option<(&'a str, RepoId)>,
    /// At most this many rows.
    pub limit: u32,
}

/// Repositories ordered by lowercase name, then id.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListRepos<'_>,
) -> Result<Vec<RepoRow>, StoreError> {
    // Only constants are formatted into the SQL; values are bound.
    let mut query = QueryBuilder::<Sqlite>::new(format!(
        "SELECT {REPO_COLUMNS} FROM repositories r JOIN users u ON u.id = r.owner_id WHERE 1 = 1"
    ));
    match filter.visible {
        Visible::All => {}
        Visible::Public => {
            query.push(" AND r.is_private = 0");
        }
        Visible::PublicOrOwnedBy(owner) => {
            query
                .push(" AND (r.is_private = 0 OR r.owner_id = ")
                .push_bind(owner)
                .push(")");
        }
    }
    if let Some(only) = filter.only {
        if only.is_empty() {
            query.push(" AND 1 = 0");
        } else {
            query.push(" AND r.id IN (");
            let mut ids = query.separated(", ");
            for id in only {
                ids.push_bind(*id);
            }
            query.push(")");
        }
    }
    if let Some(owner) = filter.owner_lower_name {
        query.push(" AND u.lower_name = ").push_bind(owner);
    }
    if let Some(is_private) = filter.is_private {
        query.push(" AND r.is_private = ").push_bind(is_private);
    }
    if let Some(prefix) = filter.lower_name_prefix {
        query
            .push(" AND r.lower_name LIKE ")
            .push_bind(like_prefix(prefix))
            .push(" ESCAPE '\\'");
    }
    if let Some((name, id)) = filter.after {
        query
            .push(" AND (r.lower_name, r.id) > (")
            .push_bind(name)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY r.lower_name, r.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    let rows = query.build_query_as().fetch_all(executor).await?;
    Ok(rows)
}
