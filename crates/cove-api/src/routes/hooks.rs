//! Webhooks of a repository, of an organization and of the system: `/repos/{owner}/{repo}/hooks`,
//! `/orgs/{org}/hooks` and `/admin/hooks`. The three sets share their handlers: the path says whose hooks
//! they are (`HookScope`).

use std::collections::HashMap;

use axum::extract::{FromRequestParts, Path, State};
use cove_core::WebhookId;
use cove_core::hooks::{self, ContentType, CreateHook, Hook, HookFormat, HookTarget, UpdateHook};
use cove_core::orgs::OrgRef;
use http::request::Parts;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::time;
use crate::paging::PageCx;
use crate::params::json_body;
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/hooks", list);
    routes.post("/repos/{owner}/{repo}/hooks", create);
    routes.get("/repos/{owner}/{repo}/hooks/{id}", get_one);
    routes.patch("/repos/{owner}/{repo}/hooks/{id}", edit);
    routes.delete("/repos/{owner}/{repo}/hooks/{id}", delete_one);
    routes.post("/repos/{owner}/{repo}/hooks/{id}/tests", test);
    routes.get("/orgs/{org}/hooks", list);
    routes.post("/orgs/{org}/hooks", create);
    routes.get("/orgs/{org}/hooks/{id}", get_one);
    routes.patch("/orgs/{org}/hooks/{id}", edit);
    routes.delete("/orgs/{org}/hooks/{id}", delete_one);
    routes.get("/user/hooks", list);
    routes.post("/user/hooks", create);
    routes.get("/user/hooks/{id}", get_one);
    routes.patch("/user/hooks/{id}", edit);
    routes.delete("/user/hooks/{id}", delete_one);
    routes.get("/admin/hooks", list);
    routes.post("/admin/hooks", create);
    routes.get("/admin/hooks/{id}", get_one);
    routes.patch("/admin/hooks/{id}", edit);
    routes.delete("/admin/hooks/{id}", delete_one);
}

/// Whose hooks the path names.
struct HookScope(HookTarget);

impl FromRequestParts<Api> for HookScope {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Api) -> Result<Self, Self::Rejection> {
        let Path(vars) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::bad_request("the path is malformed"))?;
        let target = match (vars.get("owner"), vars.get("repo"), vars.get("org")) {
            _ if parts.uri.path().contains("/user/hooks") => HookTarget::User,
            (Some(owner), Some(repo), _) => HookTarget::Repository(repo_ref(owner.clone(), repo.clone())),
            (_, _, Some(org)) => HookTarget::Organization(OrgRef::Name(org.clone())),
            _ => HookTarget::System,
        };
        Ok(Self(target))
    }
}

/// The `{id}` of the path.
struct HookId(WebhookId);

impl FromRequestParts<Api> for HookId {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Api) -> Result<Self, Self::Rejection> {
        let Path(vars) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::bad_request("the path is malformed"))?;
        vars.get("id")
            .and_then(|id| id.parse::<i64>().ok())
            .map(|id| Self(WebhookId::new(id)))
            .ok_or_else(|| ApiError::bad_request("id: not a number"))
    }
}

/// Gitea's `Hook`. The secret and the authorization header are never shown.
fn hook_json(hook: &Hook) -> Value {
    let mut config = Map::new();
    config.insert("url".to_owned(), json!(hook.url));
    config.insert("content_type".to_owned(), json!(hook.content_type.as_str()));
    json!({
        "id": hook.id.get(),
        "type": hook.format.as_str(),
        "config": config,
        "events": hook.events,
        "active": hook.active,
        "authorization_header": "",
        "branch_filter": hook.branch_filter,
        "created_at": time(hook.created_at),
        "updated_at": time(hook.updated_at),
    })
}

fn content_type(config: &Map<String, Value>) -> ApiResult<Option<ContentType>> {
    match config.get("content_type").and_then(Value::as_str) {
        None | Some("") => Ok(None),
        Some(text) => ContentType::parse(text)
            .map(Some)
            .ok_or_else(|| ApiError::invalid("config.content_type", "invalid")),
    }
}

fn config_text(config: &Map<String, Value>, name: &str) -> Option<String> {
    config.get(name).and_then(Value::as_str).map(str::to_owned)
}

/// `GET .../hooks`.
async fn list(
    State(api): State<Api>,
    Caller(actor): Caller,
    HookScope(target): HookScope,
    cx: PageCx,
) -> ApiResult {
    let listed = cx
        .collect(|page| hooks::list_hooks(&api.ctx, &actor, target.clone(), page))
        .await?;
    cx.respond(listed.map(|h| hook_json(&h)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateHookOption {
    r#type: String,
    config: Map<String, Value>,
    events: Vec<String>,
    active: Option<bool>,
    branch_filter: Option<String>,
    authorization_header: Option<String>,
}

/// `POST .../hooks`: `type` is `gitea`, `forgejo` or `gogs` (the payload is Gitea's) or one of the chat and
/// service formats (`slack`, `discord`, `msteams`, `telegram`, `matrix`, `feishu`, `dingtalk`, `wechatwork`,
/// `packagist`, E12.8). `config.url` is required; `content_type` and `secret` are read from the config.
async fn create(
    State(api): State<Api>,
    Caller(actor): Caller,
    HookScope(target): HookScope,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreateHookOption = json_body(&body)?;
    let format = if input.r#type == "forgejo" {
        HookFormat::Gitea
    } else {
        HookFormat::parse(&input.r#type).ok_or_else(|| ApiError::invalid("type", "unsupported"))?
    };
    let made = hooks::create_hook(
        &api.ctx,
        &actor,
        CreateHook {
            target,
            name: None,
            url: config_text(&input.config, "url").unwrap_or_default(),
            content_type: content_type(&input.config)?,
            secret: config_text(&input.config, "secret").filter(|s| !s.is_empty()),
            authorization_header: input.authorization_header.filter(|s| !s.is_empty()),
            events: input.events,
            branch_filter: input.branch_filter.filter(|s| !s.is_empty()),
            active: input.active,
            format: Some(format),
        },
    )
    .await?;
    Ok(created(&hook_json(&made)))
}

/// `GET .../hooks/{id}`.
async fn get_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    HookScope(target): HookScope,
    HookId(id): HookId,
) -> ApiResult {
    Ok(json(&hook_json(
        &hooks::get_hook(&api.ctx, &actor, target, id).await?,
    )))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditHookOption {
    config: Option<Map<String, Value>>,
    events: Option<Vec<String>>,
    active: Option<bool>,
    branch_filter: Option<String>,
    authorization_header: Option<String>,
}

/// `PATCH .../hooks/{id}`: what is absent stays.
async fn edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    HookScope(target): HookScope,
    HookId(id): HookId,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditHookOption = json_body(&body)?;
    let config = input.config.unwrap_or_default();
    let changed = hooks::update_hook(
        &api.ctx,
        &actor,
        UpdateHook {
            target,
            hook: id,
            name: None,
            url: config_text(&config, "url"),
            content_type: content_type(&config)?,
            secret: config_text(&config, "secret"),
            authorization_header: input.authorization_header,
            events: input.events,
            branch_filter: input.branch_filter,
            active: input.active,
            format: None,
        },
    )
    .await?;
    Ok(json(&hook_json(&changed)))
}

/// `DELETE .../hooks/{id}`.
async fn delete_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    HookScope(target): HookScope,
    HookId(id): HookId,
) -> ApiResult {
    hooks::delete_hook(&api.ctx, &actor, target, id).await?;
    Ok(no_content())
}

/// `POST /repos/{owner}/{repo}/hooks/{id}/tests`: queues a test delivery; the `ref` is ignored.
async fn test(
    State(api): State<Api>,
    Caller(actor): Caller,
    HookScope(target): HookScope,
    HookId(id): HookId,
) -> ApiResult {
    hooks::test_hook(&api.ctx, &actor, target, id).await?;
    Ok(no_content())
}
