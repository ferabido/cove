//! More of Gitea's operations (E09.16): repository languages, the issue timeline, the e-mail addresses of the
//! signed-in user and the instance's UI, repository and attachment settings.

use axum::extract::{Path, State};
use cove_core::issues::{self, TimelineEvent};
use cove_core::mail::accounts;
use cove_core::users::UserRef;
use cove_core::{Error, Page, PageRequest, languages};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::issues::{author_json, issue_ref};
use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, time};
use crate::paging::PageCx;
use crate::registry::Routes;
use crate::routes::repos::repo_ref;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/languages", repository_languages);
    routes.get("/repos/{owner}/{repo}/issues/{index}/timeline", timeline);
    routes.get("/user/emails", list_emails);
    routes.post("/user/emails", add_emails);
    routes.delete("/user/emails", delete_emails);
    routes.get("/settings/ui", settings_ui);
    routes.get("/settings/repository", settings_repository);
    routes.get("/settings/attachment", settings_attachment);
}

/// `GET /repos/{owner}/{repo}/languages`: language name to bytes (empty until the statistics exist).
async fn repository_languages(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let stats = languages::get_languages(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let mut map = Map::new();
    for share in stats.iter().flat_map(|s| s.languages.iter()) {
        map.insert(share.name.clone(), json!(share.bytes));
    }
    Ok(json(&Value::Object(map)))
}

/// `GET /repos/{owner}/{repo}/issues/{index}/timeline`: comments and events, oldest first. `type` is
/// `comment` or the name of the event kind.
async fn timeline(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = issue_ref(owner.clone(), repo.clone(), &index)?;
    let found = cove_core::repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let urls = Urls::new(&api);
    let number = target.number;
    let listed = cx
        .collect(|page: PageRequest| {
            let target = target.clone();
            let api = &api;
            let actor = &actor;
            async move {
                let page = issues::list_timeline(&api.ctx, actor, target, page).await?;
                Ok::<_, Error>(Page {
                    items: page.items,
                    next_cursor: page.next_cursor,
                })
            }
        })
        .await?;
    cx.respond(listed.map(|entry| {
        let id = entry.id.get();
        let (kind, body) = match &entry.event {
            TimelineEvent::Comment { body, .. } => ("comment".to_owned(), body.clone()),
            other => (
                serde_json::to_value(other)
                    .ok()
                    .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "event".to_owned()),
                String::new(),
            ),
        };
        json!({
            "id": id,
            "type": kind,
            "html_url": urls.html(&format!("/{}/issues/{number}#issuecomment-{id}", found.full_name)),
            "pull_request_url": "",
            "issue_url": urls.html(&format!("/{}/issues/{number}", found.full_name)),
            "user": author_json(&urls, entry.actor.as_ref()),
            "body": body,
            "created_at": time(entry.created_at),
            "updated_at": time(entry.created_at),
        })
    }))
}

fn email_json(login: &str, user_id: i64, a: &accounts::EmailAddress) -> Value {
    json!({
        "email": a.email,
        "verified": a.verified,
        "primary": a.primary,
        "user_id": user_id,
        "username": login,
    })
}

async fn me(api: &Api, actor: &cove_core::Actor) -> ApiResult<(cove_core::UserId, String)> {
    let id = signed_in(actor)?;
    let user = cove_core::users::get_user(&api.ctx, actor, UserRef::Id(id)).await?;
    Ok((id, user.name))
}

/// `GET /user/emails`.
async fn list_emails(State(api): State<Api>, Caller(actor): Caller) -> ApiResult {
    let (id, name) = me(&api, &actor).await?;
    let all = accounts::list_email_addresses(&api.ctx, &actor, UserRef::Id(id)).await?;
    Ok(json(
        &all.iter()
            .map(|a| email_json(&name, id.get(), a))
            .collect::<Vec<_>>(),
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EmailsOption {
    emails: Vec<String>,
}

/// `POST /user/emails`: adds addresses (a verification mail goes to each, when mail is on).
async fn add_emails(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let input: EmailsOption = crate::params::json_body(&body)?;
    let (id, name) = me(&api, &actor).await?;
    if input.emails.is_empty() {
        return Err(ApiError::bad_request("emails: at least one address"));
    }
    let mut made = Vec::new();
    for email in &input.emails {
        let a = accounts::add_email_address(&api.ctx, &actor, UserRef::Id(id), email).await?;
        made.push(email_json(&name, id.get(), &a));
    }
    Ok(created(&made))
}

/// `DELETE /user/emails`: removes addresses (not the primary one).
async fn delete_emails(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let input: EmailsOption = crate::params::json_body(&body)?;
    let (id, _) = me(&api, &actor).await?;
    let all = accounts::list_email_addresses(&api.ctx, &actor, UserRef::Id(id)).await?;
    for email in &input.emails {
        let found = all
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(email))
            .ok_or(Error::NotFound)?;
        accounts::remove_email_address(&api.ctx, &actor, UserRef::Id(id), found.id).await?;
    }
    Ok(no_content())
}

/// `GET /settings/ui`.
async fn settings_ui() -> ApiResult {
    let reactions: Vec<&str> = issues::REACTIONS.iter().map(|r| r.as_str()).collect();
    Ok(json(&json!({
        "allowed_reactions": reactions,
        "custom_emojis": [],
        "default_theme": "auto",
    })))
}

/// `GET /settings/repository`.
async fn settings_repository() -> ApiResult {
    Ok(json(&json!({
        "http_git_disabled": false,
        "lfs_disabled": true,
        "migrations_disabled": false,
        "mirrors_disabled": false,
        "stars_disabled": false,
        "time_tracking_disabled": false,
    })))
}

/// `GET /settings/attachment`: the size is the instance's upload limit (0: none).
async fn settings_attachment(State(api): State<Api>) -> ApiResult {
    Ok(json(&json!({
        "allowed_types": "*/*",
        "enabled": true,
        "max_files": 0,
        "max_size": api.ctx.max_upload_size_mb(),
    })))
}
