//! The webhooks of a repository (E05.20): `/{owner}/{repo}/settings/hooks` lists and creates them,
//! `/{owner}/{repo}/settings/hooks/{id}` changes one and shows its deliveries (with a test button, redelivery
//! and the request and response of each delivery). Secrets are never shown: an empty secret field keeps the
//! stored one.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::hooks::{
    self, ContentType, CreateHook, Delivery, DeliveryState, Hook, HookEvent, HookTarget, UpdateHook,
};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, DeliveryId, Error, WebhookId};

use super::form::{Fields, ListQuery, MAX_BODY_BYTES, next_link, page_request};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/settings/hooks", get(list).post(create))
        .route("/{owner}/{repo}/settings/hooks/{id}", get(edit_page).post(edit))
        .route("/{owner}/{repo}/settings/hooks/{id}/delete", post(delete))
        .route("/{owner}/{repo}/settings/hooks/{id}/test", post(test))
        .route(
            "/{owner}/{repo}/settings/hooks/{id}/deliveries/{delivery}",
            get(delivery_page),
        )
        .route(
            "/{owner}/{repo}/settings/hooks/{id}/deliveries/{delivery}/redeliver",
            post(redeliver),
        )
}

struct Row {
    id: i64,
    name: String,
    url: String,
    active: bool,
    events: String,
}

#[derive(Clone)]
struct EventBox {
    name: &'static str,
    checked: bool,
}

/// The values of the hook form.
#[derive(Clone)]
struct HookForm {
    name: String,
    url: String,
    content_type: &'static str,
    branch_filter: String,
    active: bool,
    everything: bool,
    events: Vec<EventBox>,
    has_secret: bool,
    has_authorization: bool,
}

impl HookForm {
    fn new() -> HookForm {
        Self::with(&[], true)
    }

    fn with(chosen: &[String], everything: bool) -> HookForm {
        HookForm {
            name: String::new(),
            url: String::new(),
            content_type: "json",
            branch_filter: String::new(),
            active: true,
            everything,
            events: HookEvent::ALL
                .iter()
                .map(|event| EventBox {
                    name: event.as_str(),
                    checked: chosen.iter().any(|name| name == event.as_str()),
                })
                .collect(),
            has_secret: false,
            has_authorization: false,
        }
    }

    fn of(hook: &Hook) -> HookForm {
        let everything = hook.events.iter().any(|name| name == "*");
        let mut form = Self::with(&hook.events, everything);
        form.name = hook.name.clone();
        form.url = hook.url.clone();
        form.content_type = hook.content_type.as_str();
        form.branch_filter = hook.branch_filter.clone();
        form.active = hook.active;
        form.has_secret = hook.has_secret;
        form.has_authorization = hook.has_authorization_header;
        form
    }

    fn read(fields: &Fields) -> HookForm {
        let chosen: Vec<String> = fields.all("event").iter().map(|e| (*e).to_owned()).collect();
        let mut form = Self::with(&chosen, fields.on("everything"));
        form.name = fields.get("name").to_owned();
        form.url = fields.get("url").to_owned();
        form.content_type = if fields.get("content_type") == "form" {
            "form"
        } else {
            "json"
        };
        form.branch_filter = fields.get("branch_filter").to_owned();
        form.active = fields.on("active");
        form
    }

    fn event_names(&self) -> Vec<String> {
        if self.everything {
            return vec!["*".to_owned()];
        }
        self.events
            .iter()
            .filter(|event| event.checked)
            .map(|event| event.name.to_owned())
            .collect()
    }

    fn content(&self) -> ContentType {
        ContentType::parse(self.content_type).unwrap_or(ContentType::Json)
    }
}

fn row(hook: &Hook) -> Row {
    Row {
        id: hook.id.get(),
        name: hook.name.clone(),
        url: hook.url.clone(),
        active: hook.active,
        events: if hook.events.iter().any(|name| name == "*") {
            i18n::t("hooks.all_events").into_owned()
        } else {
            i18n::tn("hooks.event_count", i64::try_from(hook.events.len()).unwrap_or(0))
        },
    }
}

struct DeliveryRow {
    id: i64,
    event: String,
    state: &'static str,
    state_label: String,
    status: String,
    when: String,
    is_test: bool,
}

fn delivery_row(delivery: &Delivery) -> DeliveryRow {
    let (state, key) = match delivery.state {
        DeliveryState::Pending => ("pending", "hooks.state_pending"),
        DeliveryState::Succeeded => ("succeeded", "hooks.state_succeeded"),
        DeliveryState::Failed => ("failed", "hooks.state_failed"),
    };
    DeliveryRow {
        id: delivery.id.get(),
        event: delivery.event.clone(),
        state,
        state_label: i18n::t(key).into_owned(),
        status: delivery
            .response_status
            .map(|s| s.to_string())
            .unwrap_or_default(),
        when: i18n::ago(delivery.created_at.as_unix_millis() / 1000),
        is_test: delivery.is_test,
    }
}

#[derive(Template)]
#[template(path = "pages/repo_settings/hooks.html")]
struct ListPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    rows: Vec<Row>,
    next_url: Option<String>,
    form: HookForm,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/hook_edit.html")]
struct EditPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    id: i64,
    form: HookForm,
    deliveries: Vec<DeliveryRow>,
    next_url: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/hook_delivery.html")]
struct DeliveryPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    hook_id: i64,
    id: i64,
    event: String,
    uuid: String,
    state: &'static str,
    state_label: String,
    status: String,
    error: String,
    duration: String,
    attempts: u32,
    request_url: String,
    request_headers: String,
    payload: String,
    response_headers: String,
    response_body: String,
}

fn target(owner: &str, name: &str) -> HookTarget {
    HookTarget::Repository(RepoRef::name(owner, name))
}

fn parse(body: &Bytes) -> Option<Fields> {
    (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(body))
        .flatten()
}

fn is_access_error(error: &Error) -> bool {
    matches!(error, Error::NotFound | Error::Forbidden | Error::Unauthenticated)
}

async fn list_page(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    saved: bool,
    cursor: &str,
    errors: FormErrors,
    form: HookForm,
) -> Response {
    let path = format!("/{owner}/{name}/settings/hooks");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let list = match hooks::list_hooks(ctx, user.actor(), target(owner, name), page_request(cursor)).await {
        Ok(list) => list,
        Err(error) => return failure(&error, &path),
    };
    let refused = errors.any();
    unprocessable(
        render(&ListPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "hooks",
            saved,
            errors,
            rows: list.items.iter().map(row).collect(),
            next_url: next_link(&path, list.next_cursor),
            form,
        }),
        refused,
    )
}

async fn list(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Response {
    list_page(
        &ctx,
        &user,
        (&owner, &name),
        !query.saved.is_empty(),
        &query.cursor,
        FormErrors::default(),
        HookForm::new(),
    )
    .await
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let form = HookForm::read(&fields);
    let input = CreateHook {
        target: target(&owner, &name),
        name: (!form.name.is_empty()).then(|| form.name.clone()),
        url: form.url.clone(),
        content_type: Some(form.content()),
        secret: Some(fields.raw("secret").to_owned()).filter(|s| !s.is_empty()),
        authorization_header: Some(fields.get("authorization_header").to_owned()).filter(|s| !s.is_empty()),
        events: form.event_names(),
        branch_filter: Some(form.branch_filter.clone()),
        active: Some(form.active),
        format: cove_core::hooks::HookFormat::parse(fields.get("format")),
    };
    match hooks::create_hook(&ctx, user.actor(), input).await {
        Ok(hook) => Redirect::to(&format!(
            "/{owner}/{name}/settings/hooks/{}?saved=1",
            hook.id.get()
        ))
        .into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/{owner}/{name}/settings/hooks")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "url");
            list_page(&ctx, &user, (&owner, &name), false, "", errors, form).await
        }
    }
}

async fn edit_view(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name, id): (&str, &str, i64),
    saved: bool,
    cursor: &str,
    errors: FormErrors,
    form: Option<HookForm>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/hooks/{id}");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let hook = match hooks::get_hook(ctx, user.actor(), target(owner, name), WebhookId::new(id)).await {
        Ok(hook) => hook,
        Err(error) => return failure(&error, &path),
    };
    let mut form = form.unwrap_or_else(|| HookForm::of(&hook));
    form.has_secret = hook.has_secret;
    form.has_authorization = hook.has_authorization_header;
    let list = match hooks::list_deliveries(
        ctx,
        user.actor(),
        target(owner, name),
        WebhookId::new(id),
        page_request(cursor),
    )
    .await
    {
        Ok(list) => list,
        Err(error) => return failure(&error, &path),
    };
    let refused = errors.any();
    unprocessable(
        render(&EditPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "hooks",
            saved,
            errors,
            id,
            form,
            deliveries: list.items.iter().map(delivery_row).collect(),
            next_url: next_link(&path, list.next_cursor),
        }),
        refused,
    )
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
    Query(query): Query<ListQuery>,
) -> Response {
    edit_view(
        &ctx,
        &user,
        (&owner, &name, id),
        !query.saved.is_empty(),
        &query.cursor,
        FormErrors::default(),
        None,
    )
    .await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let form = HookForm::read(&fields);
    let input = UpdateHook {
        target: target(&owner, &name),
        hook: WebhookId::new(id),
        name: Some(form.name.clone()),
        url: Some(form.url.clone()),
        content_type: Some(form.content()),
        // An empty field keeps the stored secret and header.
        secret: Some(fields.raw("secret").to_owned()).filter(|s| !s.is_empty()),
        authorization_header: Some(fields.get("authorization_header").to_owned()).filter(|s| !s.is_empty()),
        events: Some(form.event_names()),
        branch_filter: Some(form.branch_filter.clone()),
        active: Some(form.active),
        format: cove_core::hooks::HookFormat::parse(fields.get("format")),
    };
    match hooks::update_hook(&ctx, user.actor(), input).await {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/hooks/{id}?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/{owner}/{name}/settings/hooks")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "url");
            edit_view(&ctx, &user, (&owner, &name, id), false, "", errors, Some(form)).await
        }
    }
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    match hooks::delete_hook(&ctx, user.actor(), target(&owner, &name), WebhookId::new(id)).await {
        Ok(()) => Redirect::to(&format!("/{owner}/{name}/settings/hooks?saved=1")).into_response(),
        Err(error) => failure(&error, &format!("/{owner}/{name}/settings/hooks")),
    }
}

async fn test(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    match hooks::test_hook(&ctx, user.actor(), target(&owner, &name), WebhookId::new(id)).await {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/hooks/{id}?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/{owner}/{name}/settings/hooks")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "url");
            edit_view(&ctx, &user, (&owner, &name, id), false, "", errors, None).await
        }
    }
}

async fn redeliver(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id, delivery)): Path<(String, String, i64, i64)>,
) -> Response {
    match hooks::redeliver(
        &ctx,
        user.actor(),
        target(&owner, &name),
        WebhookId::new(id),
        DeliveryId::new(delivery),
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/hooks/{id}?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/{owner}/{name}/settings/hooks")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "url");
            edit_view(&ctx, &user, (&owner, &name, id), false, "", errors, None).await
        }
    }
}

fn pretty(value: &Option<serde_json::Value>) -> String {
    value
        .as_ref()
        .and_then(|value| serde_json::to_string_pretty(value).ok())
        .unwrap_or_default()
}

async fn delivery_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id, delivery)): Path<(String, String, i64, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/hooks/{id}/deliveries/{delivery}");
    let header = match settings_header(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let found = match hooks::get_delivery(
        &ctx,
        user.actor(),
        target(&owner, &name),
        WebhookId::new(id),
        DeliveryId::new(delivery),
    )
    .await
    {
        Ok(found) => found,
        Err(error) => return failure(&error, &path),
    };
    let summary = delivery_row(&found);
    render(&DeliveryPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "dashboard").await,
        repo: header,
        section: "hooks",
        saved: false,
        errors: FormErrors::default(),
        hook_id: id,
        id: delivery,
        event: found.event.clone(),
        uuid: found.uuid.clone(),
        state: summary.state,
        state_label: summary.state_label,
        status: summary.status,
        error: found.error.clone(),
        duration: found.duration_ms.map(|ms| format!("{ms} ms")).unwrap_or_default(),
        attempts: found.attempts,
        request_url: found.request_url.clone(),
        request_headers: pretty(&found.request_headers),
        payload: found.payload.clone(),
        response_headers: pretty(&found.response_headers),
        response_body: found.response_body.clone(),
    })
}
