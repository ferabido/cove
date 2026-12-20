//! The jobs of webhooks: cutting deliveries from feed entries (`hooks.dispatch`) and sending them
//! (`hooks.deliver`).

use std::time::Instant;

use cove_store::ids::DeliveryId;
use cove_store::jobs::NewJob;
use cove_store::webhooks::{self as store, Attempt, HookRow, NewDelivery};
use cove_store::{StoreError, Timestamp, WriteTx};
use serde::Deserialize;
use serde_json::json;

use super::events::{EventSelection, HookEvent, branch_matches};
use super::sender::{WebhookRequest, WebhookResponse};
use super::{ContentType, RESPONSE_BODY_KEPT, payload, signature};
use crate::actor::{Actor, ActorRef};
use crate::auth_sources::secrets;
use crate::ctx::Ctx;
use crate::events::Event;
use crate::last_commits::JobFailure;
use crate::uow::UnitOfWork;

/// Name of the job that cuts the deliveries of a feed entry.
pub const DISPATCH_JOB: &str = "hooks.dispatch";
/// Name of the job that sends one delivery.
pub const DELIVER_JOB: &str = "hooks.deliver";

/// A new random identifier in the shape of a version 4 UUID.
pub(crate) fn new_uuid() -> Result<String, crate::error::Error> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|_| crate::error::Error::Internal)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

/// Records the events of a committing command in the feed and queues the dispatch of those a hook could
/// apply to, in the same transaction.
pub(crate) async fn outbox(
    tx: &mut WriteTx,
    actor: ActorRef,
    now: Timestamp,
    events: &[Event],
) -> Result<(), StoreError> {
    for event in events {
        crate::activity::record(tx, actor, now, event).await?;
        let Some(recorded) = crate::feed::record(tx, actor, now, event).await? else {
            continue;
        };
        if !payload::may_fire(event.kind()) {
            continue;
        }
        let any = recorded.hooked;
        if any {
            let job = NewJob::new(DISPATCH_JOB)
                .payload_value(&json!({ "seq": recorded.seq }))
                .unique(format!("{DISPATCH_JOB}:{}", recorded.seq))
                .max_attempts(5);
            cove_store::jobs::enqueue(tx, &job, now).await?;
        }
    }
    Ok(())
}

/// Queues the job that sends a delivery.
pub(crate) async fn enqueue_delivery(
    uow: &mut UnitOfWork,
    ctx: &Ctx,
    id: DeliveryId,
) -> Result<(), StoreError> {
    let job = NewJob::new(DELIVER_JOB)
        .payload_value(&json!({ "delivery": id.get() }))
        .unique(format!("{DELIVER_JOB}:{}", id.get()))
        .max_attempts(ctx.hook_policy().max_attempts.max(1));
    uow.enqueue(&job).await?;
    Ok(())
}

fn temporary(message: impl Into<String>) -> JobFailure {
    JobFailure {
        retryable: true,
        message: message.into(),
    }
}

fn failure_of(error: impl std::fmt::Debug) -> JobFailure {
    temporary(format!("{error:?}"))
}

#[derive(Deserialize)]
struct DispatchPayload {
    seq: i64,
}

#[derive(Deserialize)]
struct DeliverPayload {
    delivery: i64,
}

/// Runs the job `hooks.dispatch`: makes a delivery for every matching hook and event of a feed entry.
pub async fn run_dispatch_job(ctx: &Ctx, payload_text: &str) -> Result<(), JobFailure> {
    let input: DispatchPayload = serde_json::from_str(payload_text).map_err(|e| JobFailure {
        retryable: false,
        message: format!("bad payload: {e}"),
    })?;
    let reader = ctx.store().reader();
    let Some(row) = cove_store::feed::get(reader, input.seq)
        .await
        .map_err(|e| temporary(e.to_string()))?
    else {
        return Ok(());
    };
    let hooks = store::active_for_repository(reader, row.repository_id)
        .await
        .map_err(|e| temporary(e.to_string()))?;
    if hooks.is_empty() {
        return Ok(());
    }
    let built = payload::build(ctx, &row).await.map_err(failure_of)?;
    if built.is_empty() {
        return Ok(());
    }
    let mut uow = ctx.write(&Actor::System).await.map_err(failure_of)?;
    let now = uow.now();
    for hook in &hooks {
        let selection = EventSelection::from_db(hook.send_everything, &hook.events);
        for (index, item) in built.iter().enumerate() {
            if !selection.wants(item.event) {
                continue;
            }
            let format =
                super::formats::HookFormat::parse(&hook.format).unwrap_or(super::formats::HookFormat::Gitea);
            if !format.accepts(item.event.as_str()) {
                continue;
            }
            if let Some(branch) = &item.branch
                && !branch_matches(&hook.branch_filter, branch)
            {
                continue;
            }
            let text = serde_json::to_string(&item.body).map_err(|e| temporary(e.to_string()))?;
            let uuid = new_uuid().map_err(failure_of)?;
            let id = store::insert_delivery(
                uow.tx(),
                &NewDelivery {
                    webhook: hook.id,
                    uuid: &uuid,
                    event: item.event.as_str(),
                    payload: &text,
                    source: Some((input.seq, i64::try_from(index).unwrap_or(0))),
                    redelivery_of: None,
                    is_test: false,
                    now,
                },
            )
            .await
            .map_err(|e| temporary(e.to_string()))?;
            if let Some(id) = id {
                enqueue_delivery(&mut uow, ctx, id)
                    .await
                    .map_err(|e| temporary(e.to_string()))?;
            }
        }
    }
    uow.commit().await.map_err(|e| temporary(e.to_string()))?;
    Ok(())
}

fn hook_target_type(hook: &HookRow) -> &'static str {
    match hook.scope.as_str() {
        "repository" => "repository",
        "owner" => "organization",
        _ => "system",
    }
}

fn headers_object(headers: &[(String, String)]) -> String {
    let mut map = serde_json::Map::new();
    for (name, value) in headers {
        map.insert(name.clone(), serde_json::Value::String(value.clone()));
    }
    serde_json::Value::Object(map).to_string()
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Whether an answer calls for another attempt.
fn retry_status(status: u16) -> bool {
    status >= 500 || status == 429 || status == 408
}

/// Runs the job `hooks.deliver`: one attempt to send a delivery; a retryable failure returns `Err` with
/// `retryable`, so the job system tries again with its backoff. `last` is the final attempt.
pub async fn run_deliver_job(ctx: &Ctx, payload_text: &str, last: bool) -> Result<(), JobFailure> {
    let input: DeliverPayload = serde_json::from_str(payload_text).map_err(|e| JobFailure {
        retryable: false,
        message: format!("bad payload: {e}"),
    })?;
    let id = DeliveryId::new(input.delivery);
    let reader = ctx.store().reader();
    let Some(delivery) = store::get_delivery(reader, id)
        .await
        .map_err(|e| temporary(e.to_string()))?
    else {
        return Ok(());
    };
    if delivery.state != "pending" {
        return Ok(());
    }
    let hook = store::get(reader, delivery.webhook_id)
        .await
        .map_err(|e| temporary(e.to_string()))?;
    let Some(hook) = hook.filter(|h| h.active || delivery.is_test || delivery.redelivery_of.is_some()) else {
        let mut uow = ctx.write(&Actor::System).await.map_err(failure_of)?;
        store::mark_failed(uow.tx(), id, "the hook was removed or switched off")
            .await
            .map_err(|e| temporary(e.to_string()))?;
        uow.commit().await.map_err(|e| temporary(e.to_string()))?;
        return Ok(());
    };
    let key = secrets::instance_key(ctx).await.map_err(failure_of)?;
    let open = |sealed: &str| -> Result<String, JobFailure> {
        if sealed.is_empty() {
            Ok(String::new())
        } else {
            secrets::open(&key, sealed).map_err(failure_of)
        }
    };
    let secret = open(&hook.secret)?;
    let authorization = open(&hook.authorization_header)?;

    let format = super::formats::HookFormat::parse(&hook.format).unwrap_or(super::formats::HookFormat::Gitea);
    let content_type = if format == super::formats::HookFormat::Gitea {
        ContentType::parse(&hook.content_type).unwrap_or(ContentType::Json)
    } else {
        ContentType::Json
    };
    let payload_text = if format == super::formats::HookFormat::Gitea {
        delivery.payload.clone()
    } else {
        let value: serde_json::Value =
            serde_json::from_str(&delivery.payload).unwrap_or(serde_json::Value::Null);
        match super::formats::render(format, &delivery.event, &value) {
            Some(body) => body.to_string(),
            None => delivery.payload.clone(),
        }
    };
    let (type_header, body) = match content_type {
        ContentType::Json => ("application/json", payload_text.into_bytes()),
        ContentType::Form => (
            "application/x-www-form-urlencoded",
            format!(
                "payload={}",
                url::form_urlencoded::byte_serialize(delivery.payload.as_bytes()).collect::<String>()
            )
            .into_bytes(),
        ),
    };
    let family = HookEvent::parse(&delivery.event)
        .map(HookEvent::family)
        .unwrap_or("push");
    let target = hook_target_type(&hook);
    let mut headers: Vec<(String, String)> = vec![("Content-Type".to_owned(), type_header.to_owned())];
    for prefix in ["X-Gitea", "X-Gogs", "X-GitHub"] {
        headers.push((format!("{prefix}-Delivery"), delivery.uuid.clone()));
        headers.push((format!("{prefix}-Event"), family.to_owned()));
        headers.push((format!("{prefix}-Event-Type"), delivery.event.clone()));
        headers.push((
            format!("{prefix}-Hook-Installation-Target-Type"),
            target.to_owned(),
        ));
    }
    headers.push(("User-Agent".to_owned(), "ferabido-cove-hookshot".to_owned()));
    headers.extend(signature::headers(&secret, &body));
    let mut recorded_headers = headers.clone();
    if !authorization.is_empty() {
        headers.push(("Authorization".to_owned(), authorization));
        recorded_headers.push(("Authorization".to_owned(), "******".to_owned()));
    }

    let policy = ctx.hook_policy();
    // Matrix: `PUT .../send/m.room.message/<transaction id>`; the delivery id is the transaction id.
    let (method, send_url) = if format == super::formats::HookFormat::Matrix {
        let base = hook.url.trim_end_matches('/');
        let url = if base.ends_with("m.room.message") {
            format!("{base}/{}", delivery.uuid)
        } else {
            hook.url.clone()
        };
        ("PUT", url)
    } else {
        ("POST", hook.url.clone())
    };
    let request = WebhookRequest {
        url: send_url,
        method,
        headers,
        body,
        timeout: policy.timeout,
        max_response_bytes: RESPONSE_BODY_KEPT,
    };
    let started = Instant::now();
    let outcome = match ctx.webhook_sender() {
        Some(sender) => sender.send(request).await,
        None => Err(super::sender::WebhookError::permanent(
            "no webhook sender is configured",
        )),
    };
    let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);

    // (state, response, error text, retry)
    let (state, response, error, retry): (&str, Option<WebhookResponse>, String, bool) = match outcome {
        Ok(resp) if (200..300).contains(&resp.status) => ("succeeded", Some(resp), String::new(), false),
        Ok(resp) => {
            let retry = retry_status(resp.status) && !last;
            let message = format!("the receiver answered with status {}", resp.status);
            (
                if retry { "pending" } else { "failed" },
                Some(resp),
                message,
                retry,
            )
        }
        Err(error) => {
            let retry = !error.permanent && !last;
            (
                if retry { "pending" } else { "failed" },
                None,
                error.message,
                retry,
            )
        }
    };
    let now = ctx.now();
    let response_headers = response
        .as_ref()
        .map(|r| headers_object(&r.headers))
        .unwrap_or_default();
    let response_body = response
        .as_ref()
        .map(|r| truncate(&r.body, RESPONSE_BODY_KEPT))
        .unwrap_or_default();
    let mut uow = ctx.write(&Actor::System).await.map_err(failure_of)?;
    store::record_attempt(
        uow.tx(),
        id,
        &Attempt {
            state,
            at: now,
            duration_ms,
            request_url: &hook.url,
            request_headers: &headers_object(&recorded_headers),
            response_status: response.as_ref().map(|r| i64::from(r.status)),
            response_headers: &response_headers,
            response_body: &response_body,
            error: &error,
        },
    )
    .await
    .map_err(|e| temporary(e.to_string()))?;
    uow.commit().await.map_err(|e| temporary(e.to_string()))?;
    match state {
        "succeeded" => Ok(()),
        _ => Err(JobFailure {
            retryable: retry,
            message: error,
        }),
    }
}
