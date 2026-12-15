//! The security log pages (E20.2), read only, on `cove_core::security_log`:
//!
//! | Path | Who | What |
//! |---|---|---|
//! | `/user/settings/security-log` | every signed-in user | their own entries: sign-ins, password and token changes, what was done to their account |
//! | `/org/{name}/settings/security-log` | owners of the organization (and administrators) | the organization's entries |
//! | `/-/admin/security-log` | administrators | every entry of the instance |
//!
//! Each page filters by kind and outcome (a `GET` form) and pages with `?cursor=`.

use std::collections::HashMap;

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::orgs::OrgRef;
use cove_core::security_log::{self, Outcome, SecurityEntry, SecurityLogQuery};
use cove_core::users::{self, UserRef};
use cove_core::{Actor, ActorRef, Ctx, Cursor, Error, Page, PageRequest, UserId};
use serde::Deserialize;

use super::shell::Shell;
use crate::i18n;
use crate::render;

/// The entries on one page.
const PAGE_SIZE: u32 = 50;
/// The most characters of the facts of one entry on the page.
const DETAILS_MAX_CHARS: usize = 200;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/user/settings/security-log", get(own_page))
        .route("/org/{name}/settings/security-log", get(organization_page))
        .route("/-/admin/security-log", get(instance_page))
}

#[derive(Default, Deserialize)]
struct Filter {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    outcome: String,
    #[serde(default)]
    cursor: String,
}

struct Row {
    /// Unix seconds.
    at: i64,
    kind: String,
    label: String,
    outcome: &'static str,
    outcome_label: String,
    actor: String,
    subject: String,
    address: String,
    details: String,
}

#[derive(Template)]
#[template(path = "pages/settings/security_log.html")]
struct OwnPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    log: Log,
}

#[derive(Template)]
#[template(path = "pages/security_log/page.html")]
struct WidePage {
    shell: Shell,
    title_key: &'static str,
    log: Log,
}

/// What the table and the filter form need.
struct Log {
    path: String,
    rows: Vec<Row>,
    next_href: Option<String>,
    kind: String,
    outcome: String,
    kinds: Vec<(String, String)>,
    show_subject: bool,
}

fn outcome_filter(text: &str) -> Option<Outcome> {
    match text {
        "ok" => Some(Outcome::Ok),
        "failed" => Some(Outcome::Failed),
        "blocked" => Some(Outcome::Blocked),
        _ => None,
    }
}

fn kind_key(kind: &str) -> String {
    format!("security_log.k_{}", kind.replace('.', "_"))
}

fn kind_label(kind: &str) -> String {
    let key = kind_key(kind);
    if i18n::has(&key) {
        i18n::t(&key).into_owned()
    } else {
        kind.to_owned()
    }
}

/// Names of the users the entries mention; unknown ones show as `#id`.
async fn names(ctx: &Ctx, entries: &[SecurityEntry]) -> HashMap<UserId, String> {
    let mut ids: Vec<UserId> = entries
        .iter()
        .flat_map(|e| [e.actor.user(), e.subject])
        .flatten()
        .collect();
    ids.sort_by_key(|id| id.get());
    ids.dedup();
    let mut names = HashMap::new();
    for id in ids {
        if let Ok(user) = users::get_user(ctx, &Actor::System, UserRef::Id(id)).await {
            names.insert(id, user.name);
        }
    }
    names
}

fn who(names: &HashMap<UserId, String>, id: Option<UserId>) -> String {
    match id {
        Some(id) => names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("#{}", id.get())),
        None => String::new(),
    }
}

fn facts(entry: &SecurityEntry) -> String {
    let mut text = String::new();
    for (name, value) in &entry.details {
        if !text.is_empty() {
            text.push_str(", ");
        }
        let value = match value {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        text.push_str(name);
        text.push('=');
        text.push_str(&value);
    }
    if text.chars().count() > DETAILS_MAX_CHARS {
        text = text.chars().take(DETAILS_MAX_CHARS).collect::<String>() + "…";
    }
    text
}

async fn rows(ctx: &Ctx, page: &Page<SecurityEntry>) -> Vec<Row> {
    let names = names(ctx, &page.items).await;
    page.items
        .iter()
        .map(|e| {
            let actor = match e.actor {
                ActorRef::System => i18n::t("security_log.actor_system").into_owned(),
                ActorRef::Anonymous => i18n::t("security_log.actor_anonymous").into_owned(),
                other => who(&names, other.user()),
            };
            Row {
                at: e.at.as_unix_millis().div_euclid(1000),
                kind: e.kind.clone(),
                label: kind_label(&e.kind),
                outcome: e.outcome.as_str(),
                outcome_label: i18n::t(&format!("security_log.outcome_{}", e.outcome.as_str())).into_owned(),
                actor,
                subject: who(&names, e.subject),
                address: e.address.map(|a| a.to_string()).unwrap_or_default(),
                details: facts(e),
            }
        })
        .collect()
}

fn kinds() -> Vec<(String, String)> {
    let mut kinds: Vec<&str> = security_log::EVENT_KINDS.to_vec();
    kinds.extend([
        "auth.sign_in",
        "auth.sign_out",
        "auth.reverse_proxy_account_created",
        "auth.reverse_proxy_refused",
        "user.password_changed",
        "token.created",
        "token.revoked",
    ]);
    kinds.sort_unstable();
    kinds.dedup();
    kinds.into_iter().map(|k| (k.to_owned(), kind_label(k))).collect()
}

fn page_request(filter: &Filter) -> Result<PageRequest, Response> {
    let mut request = PageRequest::first().with_limit(PAGE_SIZE);
    if !filter.cursor.is_empty() {
        let cursor = filter
            .cursor
            .parse::<Cursor>()
            .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
        request = PageRequest::after(cursor).with_limit(PAGE_SIZE);
    }
    Ok(request)
}

fn query(filter: &Filter) -> SecurityLogQuery {
    SecurityLogQuery {
        kind: (!filter.kind.is_empty()).then(|| filter.kind.clone()),
        outcome: outcome_filter(&filter.outcome),
        ..Default::default()
    }
}

fn failure(error: Error) -> Response {
    match error {
        Error::NotFound => StatusCode::NOT_FOUND.into_response(),
        Error::Forbidden => StatusCode::FORBIDDEN.into_response(),
        Error::Unauthenticated => StatusCode::UNAUTHORIZED.into_response(),
        Error::Invalid { .. } => StatusCode::BAD_REQUEST.into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn log(
    ctx: &Ctx,
    path: String,
    filter: &Filter,
    page: &Page<SecurityEntry>,
    show_subject: bool,
) -> Log {
    Log {
        rows: rows(ctx, page).await,
        next_href: page.next_cursor.as_ref().and_then(|cursor| {
            let query = serde_urlencoded::to_string([
                ("kind", filter.kind.as_str()),
                ("outcome", filter.outcome.as_str()),
                ("cursor", cursor.to_string().as_str()),
            ])
            .ok()?;
            Some(format!("{}?{query}", path))
        }),
        kind: filter.kind.clone(),
        outcome: filter.outcome.clone(),
        kinds: kinds(),
        show_subject,
        path,
    }
}

async fn own_page(State(ctx): State<Ctx>, user: SignedInUser, Query(filter): Query<Filter>) -> Response {
    let request = match page_request(&filter) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let page = match security_log::list_own_security_log(&ctx, user.actor(), query(&filter), request).await {
        Ok(page) => page,
        Err(error) => return failure(error),
    };
    let path = "/user/settings/security-log";
    render(&OwnPage {
        shell: Shell::new(&ctx, user.viewer(), path, "settings").await,
        saved: false,
        general_error: None,
        section: "security-log",
        log: log(&ctx, path.to_owned(), &filter, &page, true).await,
    })
}

async fn organization_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    Query(filter): Query<Filter>,
) -> Response {
    let request = match page_request(&filter) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let page = match security_log::list_organization_security_log(
        &ctx,
        user.actor(),
        OrgRef::Name(name.clone()),
        query(&filter),
        request,
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return failure(error),
    };
    let path = format!("/org/{name}/settings/security-log");
    render(&WidePage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        title_key: "security_log.org_title",
        log: log(&ctx, path, &filter, &page, true).await,
    })
}

async fn instance_page(State(ctx): State<Ctx>, user: SignedInUser, Query(filter): Query<Filter>) -> Response {
    let request = match page_request(&filter) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let page =
        match security_log::list_instance_security_log(&ctx, user.actor(), query(&filter), request).await {
            Ok(page) => page,
            Err(error) => return failure(error),
        };
    let path = "/-/admin/security-log";
    render(&WidePage {
        shell: Shell::new(&ctx, user.viewer(), path, "").await,
        title_key: "security_log.instance_title",
        log: log(&ctx, path.to_owned(), &filter, &page, true).await,
    })
}
