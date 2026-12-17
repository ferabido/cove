//! The `webhooks` and `webhook_deliveries` tables (migration `0084_webhooks.sql`).
//!
//! Rules (who may manage hooks, event selection, signatures, the payloads) live in `cove_core::hooks`; this
//! module stores and finds rows. Secrets arrive and leave sealed: the store never sees a plain secret.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{DeliveryId, RepoId, UserId, WebhookId};
use crate::store::WriteTx;
use crate::time::Timestamp;

const HOOK_COLUMNS: &str = "id, scope, repository_id, owner_id, name, url, content_type, secret, \
     authorization_header, send_everything, events, branch_filter, active, created_by, created_at, updated_at, format";

/// A hook as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct HookRow {
    /// The id.
    pub id: WebhookId,
    /// `repository`, `owner` or `system`.
    pub scope: String,
    /// The repository of a repository hook.
    pub repository_id: Option<RepoId>,
    /// The owner (organization or user) of an owner hook.
    pub owner_id: Option<UserId>,
    /// A name for people; may be empty.
    pub name: String,
    /// The target URL.
    pub url: String,
    /// `json` or `form`.
    pub content_type: String,
    /// The sealed secret; empty: none.
    pub secret: String,
    /// The sealed Authorization header value; empty: none.
    pub authorization_header: String,
    /// Every event.
    #[sqlx(try_from = "Flag")]
    pub send_everything: bool,
    /// The chosen events, comma separated.
    pub events: String,
    /// The branch filter glob; empty: all branches.
    pub branch_filter: String,
    /// Switched on.
    #[sqlx(try_from = "Flag")]
    pub active: bool,
    /// Who made it.
    pub created_by: Option<UserId>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
    /// The body format (`gitea`, `slack`, ...).
    pub format: String,
}

/// A hook to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewHook<'a> {
    /// `repository`, `owner` or `system`.
    pub scope: &'a str,
    /// For `repository`.
    pub repository: Option<RepoId>,
    /// For `owner`.
    pub owner: Option<UserId>,
    /// The name.
    pub name: &'a str,
    /// The URL.
    pub url: &'a str,
    /// `json` or `form`.
    pub content_type: &'a str,
    /// The sealed secret.
    pub secret: &'a str,
    /// The sealed header.
    pub authorization_header: &'a str,
    /// Every event.
    pub send_everything: bool,
    /// The events, comma separated.
    pub events: &'a str,
    /// The branch filter.
    pub branch_filter: &'a str,
    /// Switched on.
    pub active: bool,
    /// Who makes it.
    pub created_by: Option<UserId>,
    /// The time.
    pub now: Timestamp,
    /// The body format.
    pub format: &'a str,
}

/// Inserts a hook.
pub async fn insert(tx: &mut WriteTx, hook: &NewHook<'_>) -> Result<WebhookId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO webhooks (scope, repository_id, owner_id, name, url, content_type, secret, \
         authorization_header, send_everything, events, branch_filter, active, created_by, created_at, \
         updated_at, format) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $14, $15) RETURNING id",
    )
    .bind(hook.scope)
    .bind(hook.repository)
    .bind(hook.owner)
    .bind(&hook.name)
    .bind(hook.url)
    .bind(hook.content_type)
    .bind(hook.secret)
    .bind(hook.authorization_header)
    .bind(flag(hook.send_everything))
    .bind(hook.events)
    .bind(hook.branch_filter)
    .bind(flag(hook.active))
    .bind(hook.created_by)
    .bind(hook.now)
    .bind(hook.format)
    .fetch_one(tx)
    .await?)
}

/// Replaces the changeable fields of a hook. [`StoreError::NotFound`] when it is gone.
pub async fn update(tx: &mut WriteTx, hook: &HookRow, now: Timestamp) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE webhooks SET name = $2, url = $3, content_type = $4, secret = $5, authorization_header = $6, \
         send_everything = $7, events = $8, branch_filter = $9, active = $10, updated_at = $11, format = $12 WHERE id = $1",
    )
    .bind(hook.id)
    .bind(&hook.name)
    .bind(&hook.url)
    .bind(&hook.content_type)
    .bind(&hook.secret)
    .bind(&hook.authorization_header)
    .bind(flag(hook.send_everything))
    .bind(&hook.events)
    .bind(&hook.branch_filter)
    .bind(flag(hook.active))
    .bind(now)
    .bind(&hook.format)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes a hook with its deliveries; returns whether it existed.
pub async fn delete(tx: &mut WriteTx, id: WebhookId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM webhooks WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// One hook.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: WebhookId,
) -> Result<Option<HookRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(HOOK_COLUMNS)
        .push(" FROM webhooks WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Where a list of hooks looks.
#[derive(Clone, Copy, Debug)]
pub enum HookScope {
    /// The hooks of one repository.
    Repository(RepoId),
    /// The hooks of one owner.
    Owner(UserId),
    /// The hooks of the instance.
    System,
}

/// The hooks of a scope, oldest first, after `after`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    scope: HookScope,
    after: Option<WebhookId>,
    limit: u32,
) -> Result<Vec<HookRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query.push(HOOK_COLUMNS).push(" FROM webhooks WHERE ");
    match scope {
        HookScope::Repository(repo) => query
            .push("scope = 'repository' AND repository_id = ")
            .push_bind(repo),
        HookScope::Owner(owner) => query.push("scope = 'owner' AND owner_id = ").push_bind(owner),
        HookScope::System => query.push("scope = 'system'"),
    };
    if let Some(after) = after {
        query.push(" AND id > ").push_bind(after);
    }
    query.push(" ORDER BY id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The number of hooks of a scope.
pub async fn count<'e>(
    executor: impl Executor<'e, Database = Db>,
    scope: HookScope,
) -> Result<i64, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT COUNT(*) FROM webhooks WHERE ");
    match scope {
        HookScope::Repository(repo) => query
            .push("scope = 'repository' AND repository_id = ")
            .push_bind(repo),
        HookScope::Owner(owner) => query.push("scope = 'owner' AND owner_id = ").push_bind(owner),
        HookScope::System => query.push("scope = 'system'"),
    };
    Ok(query.build_query_scalar().fetch_one(executor).await?)
}

/// The active hooks that may apply to events of `repository`: its own, those of its owner and the
/// instance's. Whether an event matches is decided by the caller. At most 500.
pub async fn active_for_repository<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<Vec<HookRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(HOOK_COLUMNS)
        .push(
            " FROM webhooks WHERE active = 1 AND (scope = 'system' \
             OR (scope = 'repository' AND repository_id = ",
        )
        .push_bind(repository)
        .push(") OR (scope = 'owner' AND owner_id = (SELECT owner_id FROM repositories WHERE id = ")
        .push_bind(repository)
        .push("))) ORDER BY id LIMIT 500");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Whether any hook is active that could apply to `repository`: the cheap check of a commit.
pub async fn any_active_for_repository<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM webhooks WHERE active = 1 AND (scope = 'system' \
         OR (scope = 'repository' AND repository_id = $1) \
         OR (scope = 'owner' AND owner_id = (SELECT owner_id FROM repositories WHERE id = $1))))",
    )
    .bind(repository)
    .fetch_one(executor)
    .await?)
}

const DELIVERY_COLUMNS: &str = "id, webhook_id, uuid, event, payload, source_seq, source_index, redelivery_of, \
     is_test, state, attempts, created_at, delivered_at, duration_ms, request_url, request_headers, \
     response_status, response_headers, response_body, error";

/// A delivery as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct DeliveryRow {
    /// The id.
    pub id: DeliveryId,
    /// The hook.
    pub webhook_id: WebhookId,
    /// The delivery id sent to the receiver.
    pub uuid: String,
    /// The hook event name.
    pub event: String,
    /// The JSON payload.
    pub payload: String,
    /// The feed entry it was cut from.
    pub source_seq: Option<i64>,
    /// Which payload of that entry.
    pub source_index: i64,
    /// The delivery this one repeats.
    pub redelivery_of: Option<DeliveryId>,
    /// A test delivery.
    #[sqlx(try_from = "Flag")]
    pub is_test: bool,
    /// `pending`, `succeeded` or `failed`.
    pub state: String,
    /// The attempts made.
    pub attempts: i64,
    /// When it was made.
    pub created_at: Timestamp,
    /// When the last attempt ended.
    pub delivered_at: Option<Timestamp>,
    /// How long the last attempt took.
    pub duration_ms: Option<i64>,
    /// The URL of the last attempt.
    pub request_url: String,
    /// The headers of the last attempt (JSON object; the Authorization value is masked).
    pub request_headers: String,
    /// The answer's status.
    pub response_status: Option<i64>,
    /// The answer's headers (JSON object).
    pub response_headers: String,
    /// The answer's body, cut.
    pub response_body: String,
    /// Why the last attempt failed.
    pub error: String,
}

/// A delivery to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewDelivery<'a> {
    /// The hook.
    pub webhook: WebhookId,
    /// The id sent to the receiver.
    pub uuid: &'a str,
    /// The event name.
    pub event: &'a str,
    /// The JSON payload.
    pub payload: &'a str,
    /// The feed entry and the index of the payload in it.
    pub source: Option<(i64, i64)>,
    /// The delivery repeated.
    pub redelivery_of: Option<DeliveryId>,
    /// A test delivery.
    pub is_test: bool,
    /// The time.
    pub now: Timestamp,
}

/// The deliveries kept per hook.
pub const DELIVERIES_KEPT: i64 = 200;

/// Inserts a delivery. `None`: the same payload of the same feed entry was cut for this hook before
/// (a repeated dispatch). Older deliveries beyond [`DELIVERIES_KEPT`] are deleted.
pub async fn insert_delivery(
    tx: &mut WriteTx,
    delivery: &NewDelivery<'_>,
) -> Result<Option<DeliveryId>, StoreError> {
    let id: Option<DeliveryId> = sqlx::query_scalar(
        "INSERT INTO webhook_deliveries (webhook_id, uuid, event, payload, source_seq, source_index, \
         redelivery_of, is_test, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (webhook_id, source_seq, source_index) WHERE source_seq IS NOT NULL DO NOTHING RETURNING id",
    )
    .bind(delivery.webhook)
    .bind(delivery.uuid)
    .bind(delivery.event)
    .bind(delivery.payload)
    .bind(delivery.source.map(|(seq, _)| seq))
    .bind(delivery.source.map_or(0, |(_, index)| index))
    .bind(delivery.redelivery_of)
    .bind(flag(delivery.is_test))
    .bind(delivery.now)
    .fetch_optional(&mut *tx)
    .await?;
    if id.is_some() {
        sqlx::query(
            "DELETE FROM webhook_deliveries WHERE webhook_id = $1 AND id <= \
             (SELECT id FROM webhook_deliveries WHERE webhook_id = $1 ORDER BY id DESC LIMIT 1 OFFSET $2)",
        )
        .bind(delivery.webhook)
        .bind(DELIVERIES_KEPT)
        .execute(tx)
        .await?;
    }
    Ok(id)
}

/// One delivery.
pub async fn get_delivery<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: DeliveryId,
) -> Result<Option<DeliveryRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(DELIVERY_COLUMNS)
        .push(" FROM webhook_deliveries WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The deliveries of a hook, newest first, before `before`.
pub async fn list_deliveries<'e>(
    executor: impl Executor<'e, Database = Db>,
    webhook: WebhookId,
    before: Option<DeliveryId>,
    limit: u32,
) -> Result<Vec<DeliveryRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(DELIVERY_COLUMNS)
        .push(" FROM webhook_deliveries WHERE webhook_id = ")
        .push_bind(webhook);
    if let Some(before) = before {
        query.push(" AND id < ").push_bind(before);
    }
    query.push(" ORDER BY id DESC LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// What one attempt left.
#[derive(Clone, Copy, Debug)]
pub struct Attempt<'a> {
    /// `pending` (another attempt follows), `succeeded` or `failed`.
    pub state: &'a str,
    /// When it ended.
    pub at: Timestamp,
    /// How long it took.
    pub duration_ms: i64,
    /// The URL.
    pub request_url: &'a str,
    /// The headers sent, as a JSON object.
    pub request_headers: &'a str,
    /// The answer's status.
    pub response_status: Option<i64>,
    /// The answer's headers as a JSON object.
    pub response_headers: &'a str,
    /// The answer's body, cut.
    pub response_body: &'a str,
    /// The reason of a failure.
    pub error: &'a str,
}

/// Records an attempt of a delivery (the count rises by one; the last attempt's data replaces the older).
pub async fn record_attempt(
    tx: &mut WriteTx,
    id: DeliveryId,
    attempt: &Attempt<'_>,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE webhook_deliveries SET state = $2, attempts = attempts + 1, delivered_at = $3, duration_ms = $4, \
         request_url = $5, request_headers = $6, response_status = $7, response_headers = $8, \
         response_body = $9, error = $10 WHERE id = $1",
    )
    .bind(id)
    .bind(attempt.state)
    .bind(attempt.at)
    .bind(attempt.duration_ms)
    .bind(attempt.request_url)
    .bind(attempt.request_headers)
    .bind(attempt.response_status)
    .bind(attempt.response_headers)
    .bind(attempt.response_body)
    .bind(attempt.error)
    .execute(tx)
    .await?;
    Ok(())
}

/// Marks a pending delivery failed without an attempt (the hook was switched off or is gone).
pub async fn mark_failed(tx: &mut WriteTx, id: DeliveryId, error: &str) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE webhook_deliveries SET state = 'failed', error = $2 WHERE id = $1 AND state = 'pending'",
    )
    .bind(id)
    .bind(error)
    .execute(tx)
    .await?;
    Ok(())
}
