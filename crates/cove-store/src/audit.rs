//! The `tool_calls` table (migration `0006_tool_calls.sql`): the audit trail of tool calls.
//!
//! Rules (who may write, who may read, what is redacted) live in `cove-core`; this module only stores and
//! finds rows. Rows are never changed, only inserted and purged by age.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A tool call to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewToolCall<'a> {
    /// When the call ended.
    pub at: Timestamp,
    /// `anonymous`, `system`, `user` or `token`.
    pub actor_kind: &'a str,
    /// The user behind the actor, if any.
    pub user_id: Option<i64>,
    /// The token, if the actor was one.
    pub token_id: Option<i64>,
    /// The tool's name.
    pub tool: &'a str,
    /// What the call was about.
    pub target: Option<&'a str>,
    /// `ok` or an error code.
    pub outcome: &'a str,
    /// How long the call took.
    pub duration_ms: i64,
    /// The redacted arguments as JSON text.
    pub arguments: &'a str,
}

/// A stored tool call.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ToolCallRow {
    /// The id; ids grow with time.
    pub id: i64,
    /// When the call ended.
    pub at: Timestamp,
    /// `anonymous`, `system`, `user` or `token`.
    pub actor_kind: String,
    /// The user behind the actor, if any.
    pub user_id: Option<i64>,
    /// The token, if the actor was one.
    pub token_id: Option<i64>,
    /// The tool's name.
    pub tool: String,
    /// What the call was about.
    pub target: Option<String>,
    /// `ok` or an error code.
    pub outcome: String,
    /// How long the call took.
    pub duration_ms: i64,
    /// The redacted arguments as JSON text.
    pub arguments: String,
}

/// Inserts a tool call and returns its id.
pub async fn insert(tx: &mut WriteTx, call: &NewToolCall<'_>) -> Result<i64, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO tool_calls (at, actor_kind, user_id, token_id, tool, target, outcome, duration_ms, \
         arguments) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
    )
    .bind(call.at)
    .bind(call.actor_kind)
    .bind(call.user_id)
    .bind(call.token_id)
    .bind(call.tool)
    .bind(call.target)
    .bind(call.outcome)
    .bind(call.duration_ms)
    .bind(call.arguments)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The filter and position of [`list`]; every field narrows the result.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListToolCalls<'a> {
    /// Only calls of this user (also through their tokens).
    pub user_id: Option<i64>,
    /// Only this tool.
    pub tool: Option<&'a str>,
    /// Only this outcome (`ok` or an error code).
    pub outcome: Option<&'a str>,
    /// Only calls at or after this time.
    pub since: Option<Timestamp>,
    /// Only calls before this time.
    pub until: Option<Timestamp>,
    /// Only calls with a smaller id (the cursor).
    pub before_id: Option<i64>,
    /// At most this many rows.
    pub limit: u32,
}

/// Tool calls, newest first.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListToolCalls<'_>,
) -> Result<Vec<ToolCallRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT id, at, actor_kind, user_id, token_id, tool, target, outcome, duration_ms, arguments \
         FROM tool_calls WHERE 1 = 1",
    );
    if let Some(user) = filter.user_id {
        query.push(" AND user_id = ").push_bind(user);
    }
    if let Some(tool) = filter.tool {
        query.push(" AND tool = ").push_bind(tool);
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

/// Deletes the calls that ended before `cutoff`; returns how many.
pub async fn purge_before(tx: &mut WriteTx, cutoff: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM tool_calls WHERE at < $1")
        .bind(cutoff)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}
