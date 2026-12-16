//! Notifications, stars and watching: `/notifications`, `/user/starred`, `/repos/{owner}/{repo}/stargazers`
//! and `/repos/{owner}/{repo}/subscription`.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use cove_core::notifications::{
    self, MarkRead, Notification, NotificationFilter, NotificationState, WatchLevel,
};
use cove_core::repos::{self, RepoRef, Repository};
use cove_core::users::UserRef;
use cove_core::{Actor, NotificationId, Timestamp};
use http::StatusCode;
use serde_json::{Value, json};

use super::{json, json_status, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, repository, time};
use crate::paging::PageCx;
use crate::params::Params;
use crate::registry::Routes;
use crate::routes::repos::repo_ref;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/notifications", list);
    routes.put("/notifications", mark_all);
    routes.get("/notifications/new", count);
    routes.get("/notifications/threads/{id}", get_thread);
    routes.patch("/notifications/threads/{id}", mark_thread);
    routes.get("/repos/{owner}/{repo}/notifications", list_of_repo);
    routes.put("/repos/{owner}/{repo}/notifications", mark_repo);
    routes.get("/user/starred", starred_own);
    routes.get("/users/{username}/starred", starred_of);
    routes.get("/user/starred/{owner}/{repo}", is_starred);
    routes.put("/user/starred/{owner}/{repo}", star);
    routes.delete("/user/starred/{owner}/{repo}", unstar);
    routes.get("/repos/{owner}/{repo}/stargazers", stargazers);
    routes.get("/repos/{owner}/{repo}/subscription", watch_state);
    routes.put("/repos/{owner}/{repo}/subscription", watch);
    routes.delete("/repos/{owner}/{repo}/subscription", unwatch);
    routes.get("/user/subscriptions", watched);
}

// ---------------------------------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------------------------------

fn values(params: &Params, name: &str) -> Vec<String> {
    params
        .0
        .iter()
        .filter(|(key, _)| key == name || key.strip_suffix("[]") == Some(name))
        .flat_map(|(_, value)| value.split(','))
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The state the `all` and `status-types` parameters select (Gitea lists unread and pinned ones by
/// default; here a list is of one state: unread, unless only `read` or only `pinned` is asked for).
fn state_of(params: &Params) -> ApiResult<NotificationState> {
    if params.flag("all")? == Some(true) {
        return Ok(NotificationState::All);
    }
    let kinds = values(params, "status-types");
    if kinds.is_empty() || kinds.iter().any(|k| k == "unread") {
        return Ok(NotificationState::Unread);
    }
    match kinds.as_slice() {
        [only] if only == "read" => Ok(NotificationState::Read),
        [only] if only == "pinned" => Ok(NotificationState::Pinned),
        _ => Ok(NotificationState::All),
    }
}

fn thread_json(urls: &Urls, repo: &Repository, n: &Notification) -> Value {
    let path = &repo.full_name;
    let kind = if n.thread == cove_core::issues::IssueKind::PullRequest {
        ("Pull", "pulls")
    } else {
        ("Issue", "issues")
    };
    json!({
        "id": n.id.get(),
        "repository": repository(urls, repo),
        "subject": {
            "title": n.title,
            "url": urls.api(&format!("/repos/{path}/issues/{}", n.number)),
            "latest_comment_url": "",
            "latest_comment_html_url": "",
            "type": kind.0,
            "state": if n.closed { "closed" } else { "open" },
            "html_url": urls.html(&format!("/{path}/{}/{}", kind.1, n.number)),
        },
        "unread": n.unread,
        "pinned": n.pinned,
        "updated_at": time(n.updated_at),
        "url": urls.api(&format!("/notifications/threads/{}", n.id.get())),
    })
}

async fn threads(api: &Api, actor: &Actor, cx: &PageCx, params: &Params, repo: Option<RepoRef>) -> ApiResult {
    signed_in(actor)?;
    let filter = NotificationFilter {
        state: state_of(params)?,
        repository: repo,
        kind: None,
    };
    let urls = Urls::new(api);
    let listed = cx
        .collect(|page| notifications::list_notifications(&api.ctx, actor, filter.clone(), page))
        .await?;
    let since: Option<Timestamp> = params.get("since").and_then(|t| t.parse().ok());
    let before: Option<Timestamp> = params.get("before").and_then(|t| t.parse().ok());
    let mut repositories: BTreeMap<i64, Option<Repository>> = BTreeMap::new();
    let mut out = Vec::new();
    for n in &listed.items {
        if since.is_some_and(|s| n.updated_at < s) || before.is_some_and(|b| n.updated_at > b) {
            continue;
        }
        #[allow(clippy::map_entry)] // the lookup is async; an entry cannot be held across it
        if !repositories.contains_key(&n.repository.get()) {
            let found = repos::get_repository(&api.ctx, actor, RepoRef::Id(n.repository))
                .await
                .ok();
            repositories.insert(n.repository.get(), found);
        }
        if let Some(Some(repo)) = repositories.get(&n.repository.get()) {
            out.push(thread_json(&urls, repo, n));
        }
    }
    cx.respond(crate::paging::Listed {
        items: out,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /notifications`.
async fn list(State(api): State<Api>, Caller(actor): Caller, cx: PageCx, params: Params) -> ApiResult {
    threads(&api, &actor, &cx, &params, None).await
}

/// `GET /repos/{owner}/{repo}/notifications`.
async fn list_of_repo(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    threads(&api, &actor, &cx, &params, Some(repo_ref(owner, repo))).await
}

/// `PUT /notifications` and `PUT /repos/{owner}/{repo}/notifications`: marks read what was unread before
/// `last_read_at` (now when absent). `to-status` can only be `read`. Answers `205`; the body is the empty
/// list (the threads are not listed).
async fn mark(api: &Api, actor: &Actor, params: &Params, repo: Option<RepoRef>) -> ApiResult {
    signed_in(actor)?;
    if let Some(status) = params.get("to-status")
        && status != "read"
    {
        return Err(ApiError::invalid("to-status", "unsupported"));
    }
    let what = match (repo, params.get("last_read_at")) {
        (Some(repo), _) => MarkRead::Repository(repo),
        (None, Some(at)) => MarkRead::Before(
            at.parse()
                .map_err(|_| ApiError::invalid("last_read_at", "invalid"))?,
        ),
        (None, None) => MarkRead::Before(Timestamp::now()),
    };
    notifications::mark_notifications_read(&api.ctx, actor, what).await?;
    Ok(json_status(StatusCode::RESET_CONTENT, &json!([])))
}

/// `PUT /notifications`.
async fn mark_all(State(api): State<Api>, Caller(actor): Caller, params: Params) -> ApiResult {
    mark(&api, &actor, &params, None).await
}

/// `PUT /repos/{owner}/{repo}/notifications`.
async fn mark_repo(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    params: Params,
) -> ApiResult {
    mark(&api, &actor, &params, Some(repo_ref(owner, repo))).await
}

/// `GET /notifications/new`: how many are unread.
async fn count(State(api): State<Api>, Caller(actor): Caller) -> ApiResult {
    signed_in(&actor)?;
    let counts = notifications::get_notification_counts(&api.ctx, &actor, false).await?;
    Ok(json(&json!({"new": counts.unread})))
}

fn thread_id(text: &str) -> ApiResult<NotificationId> {
    text.parse::<i64>()
        .map(NotificationId::new)
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

async fn find_thread(api: &Api, actor: &Actor, id: NotificationId) -> ApiResult<Value> {
    signed_in(actor)?;
    let mut cursor = None;
    for _ in 0..50 {
        let page = notifications::list_notifications(
            &api.ctx,
            actor,
            NotificationFilter {
                state: NotificationState::All,
                repository: None,
                kind: None,
            },
            cove_core::PageRequest {
                cursor: cursor.take(),
                limit: Some(cove_core::PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        if let Some(found) = page.items.iter().find(|n| n.id == id) {
            let repo = repos::get_repository(&api.ctx, actor, RepoRef::Id(found.repository)).await?;
            return Ok(thread_json(&Urls::new(api), &repo, found));
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Err(ApiError::not_found())
}

/// `GET /notifications/threads/{id}`.
async fn get_thread(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    Ok(json(&find_thread(&api, &actor, thread_id(&id)?).await?))
}

/// `PATCH /notifications/threads/{id}`: `to-status` is `read` (default) or `pinned`; answers `205` with the
/// thread.
async fn mark_thread(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(id): Path<String>,
    params: Params,
) -> ApiResult {
    let id = thread_id(&id)?;
    find_thread(&api, &actor, id).await?;
    match params.get("to-status").unwrap_or("read") {
        "read" => {
            notifications::mark_notifications_read(&api.ctx, &actor, MarkRead::Ids(vec![id])).await?;
        }
        "pinned" => notifications::set_notification_pinned(&api.ctx, &actor, id, true).await?,
        _ => return Err(ApiError::invalid("to-status", "unsupported")),
    }
    Ok(json_status(
        StatusCode::RESET_CONTENT,
        &find_thread(&api, &actor, id).await?,
    ))
}

// ---------------------------------------------------------------------------------------------------
// Stars
// ---------------------------------------------------------------------------------------------------

async fn starred(api: &Api, actor: &Actor, cx: &PageCx, user: UserRef) -> ApiResult {
    let urls = Urls::new(api);
    let listed = cx
        .collect(|page| cove_core::stars::list_starred_repositories(&api.ctx, actor, user.clone(), page))
        .await?;
    cx.respond(listed.map(|s| repository(&urls, &s.repository)))
}

/// `GET /user/starred`.
async fn starred_own(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    let me = signed_in(&actor)?;
    starred(&api, &actor, &cx, UserRef::Id(me)).await
}

/// `GET /users/{username}/starred`.
async fn starred_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    starred(&api, &actor, &cx, UserRef::Name(username)).await
}

/// `GET /user/starred/{owner}/{repo}`: `204` when starred, else `404`.
async fn is_starred(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    let state = cove_core::stars::get_star_state(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    if state.starred {
        Ok(no_content())
    } else {
        Err(ApiError::not_found())
    }
}

/// `PUT /user/starred/{owner}/{repo}`.
async fn star(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    cove_core::stars::star_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(no_content())
}

/// `DELETE /user/starred/{owner}/{repo}`.
async fn unstar(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    cove_core::stars::unstar_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(no_content())
}

/// `GET /repos/{owner}/{repo}/stargazers`.
async fn stargazers(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let target = repo_ref(owner, repo);
    let listed = cx
        .collect(|page| cove_core::stars::list_stargazers(&api.ctx, &actor, target.clone(), page))
        .await?;
    cx.respond(listed.map(|s| GUser::named(&urls, s.id, &s.name, &s.display_name)))
}

// ---------------------------------------------------------------------------------------------------
// Watching
// ---------------------------------------------------------------------------------------------------

fn watch_info(urls: &Urls, path: &str, level: WatchLevel) -> Value {
    json!({
        "subscribed": level == WatchLevel::All,
        "ignored": level == WatchLevel::Ignoring,
        "reason": null,
        "created_at": time(Timestamp::now()),
        "url": urls.api(&format!("/repos/{path}/subscription")),
        "repository_url": urls.api(&format!("/repos/{path}")),
    })
}

/// `GET /repos/{owner}/{repo}/subscription`: `404` while the user neither watches nor ignores it.
async fn watch_state(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    let status = notifications::get_repository_watch(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    if status.level == WatchLevel::Participating {
        return Err(ApiError::not_found());
    }
    let path = format!("{}/{}", status.owner, status.name);
    Ok(json(&watch_info(&Urls::new(&api), &path, status.level)))
}

/// `PUT /repos/{owner}/{repo}/subscription`: watch the repository.
async fn watch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    let status =
        notifications::set_repository_watch(&api.ctx, &actor, repo_ref(owner, repo), WatchLevel::All).await?;
    let path = format!("{}/{}", status.owner, status.name);
    Ok(json(&watch_info(&Urls::new(&api), &path, status.level)))
}

/// `DELETE /repos/{owner}/{repo}/subscription`: back to the default (only what one takes part in).
async fn unwatch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    notifications::set_repository_watch(&api.ctx, &actor, repo_ref(owner, repo), WatchLevel::Participating)
        .await?;
    Ok(no_content())
}

/// `GET /user/subscriptions`: the repositories the user watches.
async fn watched(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    signed_in(&actor)?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| {
            notifications::list_watched_repositories(&api.ctx, &actor, Some(WatchLevel::All), page)
        })
        .await?;
    let mut out = Vec::new();
    for item in &listed.items {
        if let Ok(found) = repos::get_repository(&api.ctx, &actor, RepoRef::Id(item.repository)).await {
            out.push(repository(&urls, &found));
        }
    }
    cx.respond(crate::paging::Listed {
        items: out,
        total: listed.total,
        has_more: listed.has_more,
    })
}
