//! The `action_runners` and `action_registration_tokens` tables (migration `0140_action_runners.sql`).

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use super::Scope;
use crate::error::StoreError;
use crate::ids::{RepoId, RunnerId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

const COLUMNS: &str = "id, uuid, token_hash, name, scope, owner_id, repository_id, version, labels, \
     capabilities, ephemeral, disabled, last_online_at, last_active_at, created_at, updated_at";

/// A runner as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RunnerRow {
    /// The id.
    pub id: RunnerId,
    /// The public identity.
    pub uuid: String,
    /// The SHA-256 (hexadecimal) of the secret.
    pub token_hash: String,
    /// The name the runner gave itself.
    pub name: String,
    /// `instance`, `owner` or `repository`.
    pub scope: String,
    /// The owner of an `owner` runner.
    pub owner_id: Option<UserId>,
    /// The repository of a `repository` runner.
    pub repository_id: Option<RepoId>,
    /// The runner's version.
    pub version: String,
    /// JSON array of the labels.
    pub labels: String,
    /// JSON array of the capability flags.
    pub capabilities: String,
    /// The runner takes one job and goes.
    #[sqlx(try_from = "Flag")]
    pub ephemeral: bool,
    /// The runner gets no jobs.
    #[sqlx(try_from = "Flag")]
    pub disabled: bool,
    /// The last call of the runner.
    pub last_online_at: Option<Timestamp>,
    /// The last time it got a task or reported on one.
    pub last_active_at: Option<Timestamp>,
    /// Registered.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
}

impl RunnerRow {
    /// The scope of the runner.
    pub fn scope(&self) -> Option<Scope> {
        Scope::from_columns(&self.scope, self.owner_id, self.repository_id)
    }
}

/// A runner to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewRunner<'a> {
    /// The public identity.
    pub uuid: &'a str,
    /// The SHA-256 (hexadecimal) of the secret.
    pub token_hash: &'a str,
    /// The name.
    pub name: &'a str,
    /// What it is for.
    pub scope: Scope,
    /// Its version.
    pub version: &'a str,
    /// JSON array of the labels.
    pub labels: &'a str,
    /// JSON array of the capability flags.
    pub capabilities: &'a str,
    /// One job only.
    pub ephemeral: bool,
    /// The time.
    pub now: Timestamp,
}

/// Stores a runner.
pub async fn insert(tx: &mut WriteTx, runner: &NewRunner<'_>) -> Result<RunnerId, StoreError> {
    let (scope, owner, repository) = runner.scope.columns();
    Ok(sqlx::query_scalar(
        "INSERT INTO action_runners (uuid, token_hash, name, scope, owner_id, repository_id, version, labels, \
         capabilities, ephemeral, last_online_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11, $11) RETURNING id",
    )
    .bind(runner.uuid)
    .bind(runner.token_hash)
    .bind(runner.name)
    .bind(scope)
    .bind(owner)
    .bind(repository)
    .bind(runner.version)
    .bind(runner.labels)
    .bind(runner.capabilities)
    .bind(flag(runner.ephemeral))
    .bind(runner.now)
    .fetch_one(tx)
    .await?)
}

/// The runner with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: RunnerId,
) -> Result<Option<RunnerRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_runners WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The runner with this public identity.
pub async fn get_by_uuid<'e>(
    executor: impl Executor<'e, Database = Db>,
    uuid: &str,
) -> Result<Option<RunnerRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_runners WHERE uuid = ")
        .push_bind(uuid.to_owned());
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The runners of a scope (only that scope, not the ones above it), by id after `after`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    scope: Scope,
    after: Option<RunnerId>,
    limit: u32,
) -> Result<Vec<RunnerRow>, StoreError> {
    let (kind, owner, repository) = scope.columns();
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_runners WHERE scope = ")
        .push_bind(kind);
    if let Some(owner) = owner {
        query.push(" AND owner_id = ").push_bind(owner);
    }
    if let Some(repository) = repository {
        query.push(" AND repository_id = ").push_bind(repository);
    }
    if let Some(after) = after {
        query.push(" AND id > ").push_bind(after);
    }
    query.push(" ORDER BY id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The runners that may take jobs of a repository: instance runners, runners of its owner and runners of
/// the repository itself. Disabled ones are included.
pub async fn list_for_repository<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    owner: UserId,
    limit: u32,
) -> Result<Vec<RunnerRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM action_runners WHERE scope = 'instance' OR (scope = 'owner' AND owner_id = ")
        .push_bind(owner)
        .push(") OR (scope = 'repository' AND repository_id = ")
        .push_bind(repository)
        .push(") ORDER BY id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Records a call of the runner.
pub async fn touch(tx: &mut WriteTx, id: RunnerId, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_runners SET last_online_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Records that the runner got a task or reported on one.
pub async fn touch_active(tx: &mut WriteTx, id: RunnerId, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_runners SET last_online_at = $2, last_active_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Stores what the runner declares: version, labels and capabilities.
pub async fn declare(
    tx: &mut WriteTx,
    id: RunnerId,
    version: &str,
    labels: &str,
    capabilities: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_runners SET version = $2, labels = $3, capabilities = $4, last_online_at = $5, \
         updated_at = $5 WHERE id = $1",
    )
    .bind(id)
    .bind(version)
    .bind(labels)
    .bind(capabilities)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Switches the runner on or off.
pub async fn set_disabled(
    tx: &mut WriteTx,
    id: RunnerId,
    disabled: bool,
    now: Timestamp,
) -> Result<bool, StoreError> {
    Ok(
        sqlx::query("UPDATE action_runners SET disabled = $2, updated_at = $3 WHERE id = $1")
            .bind(id)
            .bind(flag(disabled))
            .bind(now)
            .execute(tx)
            .await?
            .rows_affected()
            > 0,
    )
}

/// Deletes the runner (its tasks keep their rows without a runner).
pub async fn delete(tx: &mut WriteTx, id: RunnerId) -> Result<bool, StoreError> {
    Ok(sqlx::query("DELETE FROM action_runners WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?
        .rows_affected()
        > 0)
}

/// A registration token as stored (never its value).
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RegistrationTokenRow {
    /// The id.
    pub id: i64,
    /// `instance`, `owner` or `repository`.
    pub scope: String,
    /// The owner of an `owner` token.
    pub owner_id: Option<UserId>,
    /// The repository of a `repository` token.
    pub repository_id: Option<RepoId>,
    /// Who made it.
    pub created_by: Option<UserId>,
    /// When it was made.
    pub created_at: Timestamp,
}

impl RegistrationTokenRow {
    /// The scope the token registers runners for.
    pub fn scope(&self) -> Option<Scope> {
        Scope::from_columns(&self.scope, self.owner_id, self.repository_id)
    }
}

const TOKEN_COLUMNS: &str = "id, scope, owner_id, repository_id, created_by, created_at";

/// Makes `hash` the registration token of `scope`, replacing the one before.
pub async fn replace_registration_token(
    tx: &mut WriteTx,
    scope: Scope,
    hash: &str,
    created_by: Option<UserId>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let (kind, owner, repository) = scope.columns();
    sqlx::query(
        "DELETE FROM action_registration_tokens WHERE scope = $1 AND owner_id IS $2 AND repository_id IS $3",
    )
    .bind(kind)
    .bind(owner)
    .bind(repository)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO action_registration_tokens (scope, owner_id, repository_id, token_hash, created_by, \
         created_at) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(kind)
    .bind(owner)
    .bind(repository)
    .bind(hash)
    .bind(created_by)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The registration token with this hash.
pub async fn find_registration_token<'e>(
    executor: impl Executor<'e, Database = Db>,
    hash: &str,
) -> Result<Option<RegistrationTokenRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(TOKEN_COLUMNS)
        .push(" FROM action_registration_tokens WHERE token_hash = ")
        .push_bind(hash.to_owned());
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The registration token of a scope (not its value).
pub async fn registration_token_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    scope: Scope,
) -> Result<Option<RegistrationTokenRow>, StoreError> {
    let (kind, owner, repository) = scope.columns();
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(TOKEN_COLUMNS)
        .push(" FROM action_registration_tokens WHERE scope = ")
        .push_bind(kind)
        .push(" AND owner_id IS ")
        .push_bind(owner)
        .push(" AND repository_id IS ")
        .push_bind(repository);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}
