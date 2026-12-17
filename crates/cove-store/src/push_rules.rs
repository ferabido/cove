//! The `push_rules` table (migration `0171_push_rules.sql`). The rules about it live in
//! `cove_core::push_rules`; this module stores and finds rows.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

const COLUMNS: &str = "id, repository_id, name, ref_glob, actions, require_push_option, message, active, created_by, created_at";

/// A rule as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PushRuleRow {
    /// The id.
    pub id: i64,
    /// The repository; `None`: every repository.
    pub repository_id: Option<RepoId>,
    /// A name for people.
    pub name: String,
    /// The reference glob.
    pub ref_glob: String,
    /// The actions, comma separated.
    pub actions: String,
    /// The push option that lets a push pass; empty: none.
    pub require_push_option: String,
    /// The sentence for the client.
    pub message: String,
    /// Switched on.
    #[sqlx(try_from = "Flag")]
    pub active: bool,
    /// Who made it.
    pub created_by: Option<UserId>,
    /// When.
    pub created_at: Timestamp,
}

/// A rule to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewPushRule<'a> {
    /// The repository, or `None` for all.
    pub repository: Option<RepoId>,
    /// The name.
    pub name: &'a str,
    /// The glob.
    pub ref_glob: &'a str,
    /// The actions, comma separated.
    pub actions: &'a str,
    /// The push option.
    pub require_push_option: &'a str,
    /// The message.
    pub message: &'a str,
    /// Switched on.
    pub active: bool,
    /// Who makes it.
    pub created_by: Option<UserId>,
    /// The time.
    pub now: Timestamp,
}

/// Inserts a rule.
pub async fn insert(tx: &mut WriteTx, rule: &NewPushRule<'_>) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO push_rules (repository_id, name, ref_glob, actions, require_push_option, message, active, \
         created_by, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
    )
    .bind(rule.repository)
    .bind(rule.name)
    .bind(rule.ref_glob)
    .bind(rule.actions)
    .bind(rule.require_push_option)
    .bind(rule.message)
    .bind(flag(rule.active))
    .bind(rule.created_by)
    .bind(rule.now)
    .fetch_one(tx)
    .await?)
}

/// Deletes a rule; whether it existed.
pub async fn delete(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM push_rules WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Switches a rule on or off; whether it existed.
pub async fn set_active(tx: &mut WriteTx, id: i64, active: bool) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE push_rules SET active = $2 WHERE id = $1")
        .bind(id)
        .bind(flag(active))
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// One rule.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: i64,
) -> Result<Option<PushRuleRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM push_rules WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Rules, oldest first, after `after`. `repository`: `Some(None)` the global ones, `Some(Some(id))` those of
/// one repository, `None` all.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: Option<Option<RepoId>>,
    after: Option<i64>,
    limit: u32,
) -> Result<Vec<PushRuleRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM push_rules WHERE id > ")
        .push_bind(after.unwrap_or(0));
    match repository {
        None => {}
        Some(None) => {
            query.push(" AND repository_id IS NULL");
        }
        Some(Some(id)) => {
            query.push(" AND repository_id = ").push_bind(id);
        }
    }
    query.push(" ORDER BY id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The active rules that apply to a repository: its own and the global ones.
pub async fn active_for<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<Vec<PushRuleRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM push_rules WHERE active = 1 AND (repository_id IS NULL OR repository_id = ")
        .push_bind(repository)
        .push(") ORDER BY id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The number of rules.
pub async fn count<'e>(executor: impl Executor<'e, Database = Db>) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM push_rules")
        .fetch_one(executor)
        .await?)
}
