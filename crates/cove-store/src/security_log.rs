//! The `security_events` table (migrations `0032`, `0033`): the security log.
//!
//! Rules (what is recorded, who may read which view, what is kept) live in `cove-core`; this module only
//! stores and finds rows. Rows are never changed, only inserted and purged by age.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// An event to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewSecurityEvent<'a> {
    /// When it happened.
    pub at: Timestamp,
    /// The stable dotted name.
    pub kind: &'a str,
    /// `ok`, `failed` or `blocked`.
    pub outcome: &'a str,
    /// `anonymous`, `system`, `user` or `token`.
    pub actor_kind: &'a str,
    /// The user behind the actor, if any.
    pub actor_user_id: Option<i64>,
    /// The token, if the actor was one.
    pub token_id: Option<i64>,
    /// The account the event is about.
    pub subject_user_id: Option<i64>,
    /// The organization it happened in.
    pub organization_id: Option<i64>,
    /// The repository it is about.
    pub repository_id: Option<i64>,
    /// The client address as text.
    pub address: Option<&'a str>,
    /// JSON text with the facts.
    pub details: &'a str,
}

/// A stored event.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SecurityEventRow {
    /// The id; ids grow with time.
    pub id: i64,
    /// When it happened.
    pub at: Timestamp,
    /// The stable dotted name.
    pub kind: String,
    /// `ok`, `failed` or `blocked`.
    pub outcome: String,
    /// `anonymous`, `system`, `user` or `token`.
    pub actor_kind: String,
    /// The user behind the actor, if any.
    pub actor_user_id: Option<i64>,
    /// The token, if the actor was one.
    pub token_id: Option<i64>,
    /// The account the event is about.
    pub subject_user_id: Option<i64>,
    /// The organization it happened in.
    pub organization_id: Option<i64>,
    /// The repository it is about.
    pub repository_id: Option<i64>,
    /// The client address as text.
    pub address: Option<String>,
    /// JSON text with the facts.
    pub details: String,
}

/// Inserts an event and returns its id.
pub async fn insert(tx: &mut WriteTx, event: &NewSecurityEvent<'_>) -> Result<i64, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO security_events (at, kind, outcome, actor_kind, actor_user_id, token_id, \
         subject_user_id, organization_id, repository_id, address, details) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING id",
    )
    .bind(event.at)
    .bind(event.kind)
    .bind(event.outcome)
    .bind(event.actor_kind)
    .bind(event.actor_user_id)
    .bind(event.token_id)
    .bind(event.subject_user_id)
    .bind(event.organization_id)
    .bind(event.repository_id)
    .bind(event.address)
    .bind(event.details)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Which events [`list`] returns; every field set narrows the list.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListSecurityEvents<'a> {
    /// Only events this user did or that are about this user.
    pub involving_user: Option<i64>,
    /// Only events of this organization.
    pub organization_id: Option<i64>,
    /// Only this kind.
    pub kind: Option<&'a str>,
    /// Only this outcome.
    pub outcome: Option<&'a str>,
    /// Only events at or after this time.
    pub since: Option<Timestamp>,
    /// Only events before this time.
    pub until: Option<Timestamp>,
    /// Only events with a smaller id (the cursor).
    pub before_id: Option<i64>,
    /// At most this many rows.
    pub limit: u32,
}

/// Events, newest first.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListSecurityEvents<'_>,
) -> Result<Vec<SecurityEventRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT id, at, kind, outcome, actor_kind, actor_user_id, token_id, subject_user_id, \
         organization_id, repository_id, address, details FROM security_events WHERE 1 = 1",
    );
    if let Some(user) = filter.involving_user {
        query
            .push(" AND (actor_user_id = ")
            .push_bind(user)
            .push(" OR subject_user_id = ")
            .push_bind(user)
            .push(")");
    }
    if let Some(org) = filter.organization_id {
        query.push(" AND organization_id = ").push_bind(org);
    }
    if let Some(kind) = filter.kind {
        query.push(" AND kind = ").push_bind(kind);
    }
    if let Some(outcome) = filter.outcome {
        query.push(" AND outcome = ").push_bind(outcome);
    }
    if let Some(since) = filter.since {
        query.push(" AND at >= ").push_bind(since);
    }
    if let Some(until) = filter.until {
        query.push(" AND at < ").push_bind(until);
    }
    if let Some(before) = filter.before_id {
        query.push(" AND id < ").push_bind(before);
    }
    query
        .push(" ORDER BY id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    let rows = query.build_query_as().fetch_all(executor).await?;
    Ok(rows)
}

/// Deletes the events older than `cutoff`; returns how many.
pub async fn purge_before(tx: &mut WriteTx, cutoff: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM security_events WHERE at < $1")
        .bind(cutoff)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}
