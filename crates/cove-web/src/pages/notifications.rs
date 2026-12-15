//! The notification inbox and the watch and subscribe controls (E13.7).
//!
//! - `GET /notifications`: the inbox of the signed-in user grouped by repository, with the tabs unread
//!   (default), read and pinned (`?state=`), cursor pages (`?cursor=`). Anonymous visitors are sent to sign
//!   in. One list query and one counter query (`cove_core::notifications`).
//! - `POST /notifications/read` (`scope` = `all`, `repository` + `repository` id, or `id`) and
//!   `POST /notifications/{id}/pin` (`pinned` = `1` or `0`): plain forms that send the browser back to the
//!   tab (`state`).
//! - `POST /{owner}/{repo}/watch` (`level`, `back`): the watch menu of the repository header.
//! - `POST /{owner}/{repo}/issues/{number}/subscribe` (`action` = `subscribe` or `unsubscribe`): the
//!   sidebar control of the issue page.
//!
//! A visit of an issue marks its entry read: that is in `issue_page.rs` (`mark_thread_read`). Who may do
//! what is decided by the services; the pages hold no rule.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::issues::{IssueKind, IssueRef};
use cove_core::notifications::{
    self, MarkRead, Notification, NotificationFilter, NotificationState, Reason, WatchLevel,
};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Cursor, Error, NotificationId, PageRequest, RepoId};

use super::issue_page::{Loc, finish};
use super::repo_header;
use super::shell::Shell;
use crate::{i18n, render};

/// Entries per page.
const PAGE_SIZE: u32 = 50;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/notifications", get(inbox))
        .route("/notifications/read", post(read))
        .route("/notifications/{id}/pin", post(pin))
        .route("/{owner}/{repo}/watch", post(watch))
        .route("/{owner}/{repo}/issues/{number}/subscribe", post(subscribe))
}

// ---------------------------------------------------------------------------------------------------
// The inbox

struct RowView {
    id: i64,
    url: String,
    title: String,
    number: i64,
    pull_request: bool,
    open: bool,
    unread: bool,
    pinned: bool,
    what: String,
    reason: String,
    ago: String,
}

struct GroupView {
    id: i64,
    name: String,
    url: String,
    unread: usize,
    rows: Vec<RowView>,
}

#[derive(Template)]
#[template(path = "pages/notifications/inbox.html")]
struct InboxPage {
    shell: Shell,
    tab: &'static str,
    unread_count: i64,
    pinned_count: i64,
    groups: Vec<GroupView>,
    unread_url: String,
    read_url: String,
    pinned_url: String,
    next_url: Option<String>,
    first_url: Option<String>,
}

fn kind_key(kind: &str) -> &'static str {
    match kind {
        "issue.opened" => "notification.kind_opened",
        "issue.comment_created" => "notification.kind_commented",
        "issue.closed" => "notification.kind_closed",
        "issue.reopened" => "notification.kind_reopened",
        "issue.assigned" => "notification.kind_assigned",
        "user.mentioned" => "notification.kind_mentioned",
        _ => "notification.kind_updated",
    }
}

fn reason_key(reason: Reason) -> &'static str {
    match reason {
        Reason::Mentioned => "notification.reason_mentioned",
        Reason::Assigned => "notification.reason_assigned",
        Reason::Subscribed => "notification.reason_subscribed",
        Reason::Watching => "notification.reason_watching",
    }
}

fn row(n: Notification) -> RowView {
    let actor = n.actor.as_ref().map_or_else(
        || i18n::t("issues.ghost").into_owned(),
        |actor| actor.name.clone(),
    );
    let pull_request = n.thread == IssueKind::PullRequest;
    let (owner, name) = (&n.owner, &n.repository_name);
    RowView {
        id: n.id.get(),
        url: format!("/{owner}/{name}/issues/{}", n.number),
        title: n.title,
        number: n.number,
        pull_request,
        open: !n.closed,
        unread: n.unread,
        pinned: n.pinned,
        what: i18n::tf(kind_key(&n.kind), "who", &actor),
        reason: i18n::t(reason_key(n.reason)).into_owned(),
        ago: i18n::ago(n.updated_at.as_unix_millis() / 1000),
    }
}

/// The page's own query: `state` and `cursor`.
fn query(raw: Option<&str>) -> (&'static str, String) {
    let pairs: Vec<(String, String)> = raw
        .and_then(|raw| serde_urlencoded::from_str(raw).ok())
        .unwrap_or_default();
    let get = |key: &str| {
        pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let tab = match get("state").as_str() {
        "read" => "read",
        "pinned" => "pinned",
        _ => "unread",
    };
    (tab, get("cursor"))
}

fn tab_url(tab: &str, cursor: Option<&str>) -> String {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if tab != "unread" {
        pairs.push(("state", tab));
    }
    if let Some(cursor) = cursor {
        pairs.push(("cursor", cursor));
    }
    if pairs.is_empty() {
        "/notifications".to_owned()
    } else {
        format!(
            "/notifications?{}",
            serde_urlencoded::to_string(pairs).unwrap_or_default()
        )
    }
}

async fn inbox(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri
        .path_and_query()
        .map_or("/notifications", |p| p.as_str())
        .to_owned();
    let (tab, cursor) = query(raw.as_deref());
    let state = match tab {
        "read" => NotificationState::Read,
        "pinned" => NotificationState::Pinned,
        _ => NotificationState::Unread,
    };
    let request = |cursor: &str| match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let filter = NotificationFilter {
        state,
        ..Default::default()
    };
    let mut cursor = cursor;
    let mut found =
        notifications::list_notifications(&ctx, user.actor(), filter.clone(), request(&cursor)).await;
    if matches!(found, Err(Error::Invalid { .. })) && !cursor.is_empty() {
        cursor.clear();
        found = notifications::list_notifications(&ctx, user.actor(), filter, request("")).await;
    }
    let page = match found {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let counts = match notifications::get_notification_counts(&ctx, user.actor(), false).await {
        Ok(counts) => counts,
        Err(error) => return repo_header::failure(&error, &path),
    };
    // Grouped by repository, in the order the repositories first appear (the newest event first).
    let mut groups: Vec<GroupView> = Vec::new();
    for n in page.items {
        let id = n.repository.get();
        let index = match groups.iter().position(|g| g.id == id) {
            Some(index) => index,
            None => {
                groups.push(GroupView {
                    id,
                    name: format!("{}/{}", n.owner, n.repository_name),
                    url: format!("/{}/{}", n.owner, n.repository_name),
                    unread: 0,
                    rows: Vec::new(),
                });
                groups.len() - 1
            }
        };
        groups[index].unread += usize::from(n.unread);
        groups[index].rows.push(row(n));
    }
    let mut shell = Shell::new(&ctx, user.viewer(), &path, "notifications").await;
    // The counter in the header is what the page just counted.
    shell.unread = counts.unread;
    render(&InboxPage {
        shell,
        tab,
        unread_count: counts.unread,
        pinned_count: counts.pinned,
        groups,
        unread_url: tab_url("unread", None),
        read_url: tab_url("read", None),
        pinned_url: tab_url("pinned", None),
        next_url: page.next_cursor.map(|c| tab_url(tab, Some(c.as_str()))),
        first_url: (!cursor.is_empty()).then(|| tab_url(tab, None)),
    })
}

// ---------------------------------------------------------------------------------------------------
// Forms

fn form(body: &Bytes) -> Option<Vec<(String, String)>> {
    if body.len() > 4096 {
        return None;
    }
    serde_urlencoded::from_bytes(body).ok()
}

fn field<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

/// A same-site path to return to: it starts with a single `/` and holds no scheme tricks.
fn safe_back(back: &str, fallback: &str) -> String {
    let ok = back.starts_with('/')
        && !back.starts_with("//")
        && !back.contains('\\')
        && !back.contains(['\r', '\n'])
        && back.len() <= 500;
    if ok { back.to_owned() } else { fallback.to_owned() }
}

fn tab_of(fields: &[(String, String)]) -> &'static str {
    match field(fields, "state") {
        "read" => "read",
        "pinned" => "pinned",
        _ => "unread",
    }
}

async fn read(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let Some(fields) = form(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let what = match field(&fields, "scope") {
        "all" => MarkRead::Before(ctx.now()),
        "repository" => match field(&fields, "repository").parse::<i64>() {
            Ok(id) if id > 0 => MarkRead::Repository(RepoRef::Id(RepoId::new(id))),
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
        "id" => match field(&fields, "id").parse::<i64>() {
            Ok(id) if id > 0 => MarkRead::Ids(vec![NotificationId::new(id)]),
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let back = tab_url(tab_of(&fields), None);
    match notifications::mark_notifications_read(&ctx, user.actor(), what).await {
        Ok(_) => Redirect::to(&back).into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

async fn pin(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<String>, body: Bytes) -> Response {
    let (Some(fields), Ok(id)) = (form(&body), id.parse::<i64>()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let back = tab_url(tab_of(&fields), None);
    let pinned = field(&fields, "pinned") == "1";
    match notifications::set_notification_pinned(&ctx, user.actor(), NotificationId::new(id), pinned).await {
        Ok(()) => Redirect::to(&back).into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

async fn watch(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = form(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(level) = WatchLevel::parse(field(&fields, "level")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let fallback = format!("/{owner}/{name}/issues");
    let back = safe_back(field(&fields, "back"), &fallback);
    match notifications::set_repository_watch(&ctx, user.actor(), RepoRef::name(owner, name), level).await {
        Ok(_) => Redirect::to(&back).into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

async fn subscribe(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(fields), Some(number)) = (form(&body), number.parse::<i64>().ok().filter(|n| *n > 0)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let on = match field(&fields, "action") {
        "subscribe" => true,
        "unsubscribe" => false,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let path = format!("/{owner}/{name}/issues/{number}");
    let reference = IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number);
    let result = notifications::set_issue_subscription(&ctx, user.actor(), reference, on).await;
    finish(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result.map(|_| Some("side-notifications".to_owned())),
        None,
    )
    .await
}
