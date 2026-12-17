//! The `action_secrets` and `action_variables` tables (migration `0165_action_secrets_variables.sql`).
//!
//! Both have the same shape; `Kind` picks the table. A secret's `value` is sealed by the caller.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use super::Scope;
use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Which table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `action_secrets`.
    Secret,
    /// `action_variables`.
    Variable,
}

impl Kind {
    fn table(self) -> &'static str {
        match self {
            Kind::Secret => "action_secrets",
            Kind::Variable => "action_variables",
        }
    }
}

const COLUMNS: &str = "id, scope, owner_id, repository_id, name, value, description, created_at, updated_at";

/// A secret or variable as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ConfigRow {
    /// The id.
    pub id: i64,
    /// `instance`, `owner` or `repository`.
    pub scope: String,
    /// The owner of an `owner` entry.
    pub owner_id: Option<UserId>,
    /// The repository of a `repository` entry.
    pub repository_id: Option<RepoId>,
    /// The name (upper case).
    pub name: String,
    /// The value (sealed for a secret).
    pub value: String,
    /// A note.
    pub description: String,
    /// Made.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
}

impl ConfigRow {
    /// The scope of the entry.
    pub fn scope(&self) -> Option<Scope> {
        Scope::from_columns(&self.scope, self.owner_id, self.repository_id)
    }
}

fn scope_filter(query: &mut sqlx::QueryBuilder<Sqlite>, scope: Scope) {
    let (kind, owner, repository) = scope.columns();
    query.push(" WHERE scope = ").push_bind(kind);
    if let Some(owner) = owner {
        query.push(" AND owner_id = ").push_bind(owner);
    }
    if let Some(repository) = repository {
        query.push(" AND repository_id = ").push_bind(repository);
    }
}

/// The entries of exactly `scope`, by name, after `after`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    kind: Kind,
    scope: Scope,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<ConfigRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query.push(COLUMNS).push(" FROM ").push(kind.table());
    scope_filter(&mut query, scope);
    if let Some(after) = after {
        query.push(" AND name > ").push_bind(after.to_owned());
    }
    query.push(" ORDER BY name LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// One entry of exactly `scope`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    kind: Kind,
    scope: Scope,
    name: &str,
) -> Result<Option<ConfigRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query.push(COLUMNS).push(" FROM ").push(kind.table());
    scope_filter(&mut query, scope);
    query.push(" AND name = ").push_bind(name.to_owned());
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Makes the entry or replaces its value and description. Returns whether it was new.
pub async fn upsert(
    tx: &mut WriteTx,
    kind: Kind,
    scope: Scope,
    name: &str,
    value: &str,
    description: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let existing = get(&mut *tx, kind, scope, name).await?;
    if let Some(row) = existing {
        let mut query = sqlx::QueryBuilder::<Sqlite>::new("UPDATE ");
        query
            .push(kind.table())
            .push(" SET value = ")
            .push_bind(value.to_owned())
            .push(", description = ")
            .push_bind(description.to_owned())
            .push(", updated_at = ")
            .push_bind(now)
            .push(" WHERE id = ")
            .push_bind(row.id);
        query.build().execute(tx).await?;
        return Ok(false);
    }
    let (scope_name, owner, repository) = scope.columns();
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("INSERT INTO ");
    query
        .push(kind.table())
        .push(" (scope, owner_id, repository_id, name, value, description, created_at, updated_at) VALUES (")
        .push_bind(scope_name)
        .push(", ")
        .push_bind(owner)
        .push(", ")
        .push_bind(repository)
        .push(", ")
        .push_bind(name.to_owned())
        .push(", ")
        .push_bind(value.to_owned())
        .push(", ")
        .push_bind(description.to_owned())
        .push(", ")
        .push_bind(now)
        .push(", ")
        .push_bind(now)
        .push(")");
    query.build().execute(tx).await?;
    Ok(true)
}

/// Deletes an entry; returns whether there was one.
pub async fn delete(tx: &mut WriteTx, kind: Kind, scope: Scope, name: &str) -> Result<bool, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("DELETE FROM ");
    query.push(kind.table());
    scope_filter(&mut query, scope);
    query.push(" AND name = ").push_bind(name.to_owned());
    Ok(query.build().execute(tx).await?.rows_affected() > 0)
}

/// Every entry that applies to a repository (its own, its owner's and the instance's), the widest scope
/// first: a caller that inserts them in order lets the narrowest win.
pub async fn effective<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    kind: Kind,
    repository: RepoId,
    owner: UserId,
) -> Result<Vec<ConfigRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM ")
        .push(kind.table())
        .push(" WHERE scope = 'instance' OR (scope = 'owner' AND owner_id = ")
        .push_bind(owner)
        .push(") OR (scope = 'repository' AND repository_id = ")
        .push_bind(repository)
        .push(") ORDER BY CASE scope WHEN 'instance' THEN 0 WHEN 'owner' THEN 1 ELSE 2 END, name");
    Ok(query.build_query_as().fetch_all(executor).await?)
}
