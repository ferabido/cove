//! Migration and mirrors (E09.15): `POST /repos/migrate` for plain git sources, `POST /repos/{owner}/{repo}/
//! mirror-sync` and the push mirrors `/repos/{owner}/{repo}/push_mirrors`. The services
//! (`cove_core::repos::import_repository`, `cove_core::mirrors`) decide; this module translates.
//!
//! - The service `git` (or none) imports the git data only; the options for issues, labels, milestones, pull
//!   requests, releases, wiki and LFS are refused with `422` when set to `true` there. The services `gitea`,
//!   `forgejo`, `gogs`, `github` and `gitlab` run a migration inside the request (E18.5 to E18.8) and honour
//!   the options; `lfs` is refused for all (not available yet); other services are `422`.
//! - The intervals are Go durations (`8h0m0s`) or plain seconds.
//! - A push mirror is named `mirror-<id>` (`remote_name`); passwords and keys are never shown.

use axum::extract::{Path, State};
use cove_core::mirrors::{self, NewPushMirror, PushMirror, RemoteCredentials};
use cove_core::repos::{self, ImportRepository, Visibility};
use cove_core::users::UserRef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, json_status};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, repository, time, time_opt};
use crate::params::json_body;
use crate::registry::Routes;
use crate::routes::repos::repo_ref;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.post("/repos/migrate", migrate);
    routes.post("/repos/{owner}/{repo}/mirror-sync", mirror_sync);
    routes.get("/repos/{owner}/{repo}/push_mirrors", list_push);
    routes.post("/repos/{owner}/{repo}/push_mirrors", add_push);
    routes.post("/repos/{owner}/{repo}/push_mirrors-sync", sync_push);
    routes.get("/repos/{owner}/{repo}/push_mirrors/{name}", get_push);
    routes.delete("/repos/{owner}/{repo}/push_mirrors/{name}", delete_push);
}

/// Seconds of a Go duration (`8h0m0s`, `90m`, `0s`) or of plain seconds; `None` when it is neither.
fn parse_interval(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    if let Ok(seconds) = text.parse::<u64>() {
        return Some(seconds);
    }
    let mut total = 0u64;
    let mut digits = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let n: u64 = digits.parse().ok()?;
        digits.clear();
        total = total.checked_add(n.checked_mul(match c {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        })?)?;
    }
    digits.is_empty().then_some(total)
}

/// A duration in seconds as Go prints it.
fn go_duration(seconds: u64) -> String {
    if seconds == 0 {
        return "0s".to_owned();
    }
    format!("{}h{}m{}s", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MigrateRepoOptions {
    clone_addr: String,
    repo_name: String,
    repo_owner: Option<String>,
    description: Option<String>,
    private: Option<bool>,
    mirror: Option<bool>,
    mirror_interval: Option<String>,
    service: Option<String>,
    auth_username: Option<String>,
    auth_password: Option<String>,
    auth_token: Option<String>,
    issues: bool,
    labels: bool,
    milestones: bool,
    pull_requests: bool,
    releases: bool,
    wiki: bool,
    lfs: bool,
}

/// `POST /repos/migrate`: a repository from a plain git source over http(s), optionally as a pull mirror.
/// The transfer runs inside the request.
async fn migrate(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    signed_in(&actor)?;
    let input: MigrateRepoOptions = json_body(&body)?;
    let service = input.service.clone().unwrap_or_default();
    if !matches!(service.as_str(), "" | "git") {
        return migrate_forge(api, actor, input).await;
    }
    for (name, on) in [
        ("issues", input.issues),
        ("labels", input.labels),
        ("milestones", input.milestones),
        ("pull_requests", input.pull_requests),
        ("releases", input.releases),
        ("wiki", input.wiki),
        ("lfs", input.lfs),
    ] {
        if on {
            return Err(ApiError::invalid(name, "unsupported"));
        }
    }
    let interval = match input.mirror_interval.as_deref() {
        None | Some("") => None,
        Some(text) => {
            Some(parse_interval(text).ok_or_else(|| ApiError::invalid("mirror_interval", "invalid"))?)
        }
    };
    let credentials = match (
        input.auth_token.filter(|t| !t.is_empty()),
        input.auth_username.filter(|u| !u.is_empty()),
        input.auth_password.filter(|p| !p.is_empty()),
    ) {
        (Some(token), user, _) => Some(RemoteCredentials {
            username: user.unwrap_or_else(|| "token".to_owned()),
            password: token,
        }),
        (None, user, Some(password)) => Some(RemoteCredentials {
            username: user.unwrap_or_default(),
            password,
        }),
        (None, Some(user), None) => Some(RemoteCredentials {
            username: user,
            password: String::new(),
        }),
        _ => None,
    };
    let made = repos::import_repository(
        &api.ctx,
        &actor,
        ImportRepository {
            owner: input.repo_owner.filter(|o| !o.is_empty()).map(UserRef::Name),
            name: input.repo_name,
            url: input.clone_addr,
            credentials,
            description: input.description.filter(|d| !d.is_empty()),
            visibility: if input.private.unwrap_or(true) {
                Visibility::Private
            } else {
                Visibility::Public
            },
            mirror: input.mirror.unwrap_or(false),
            mirror_interval_seconds: interval.filter(|s| *s > 0),
        },
    )
    .await?;
    Ok(created(&repository(&Urls::new(&api), &made)))
}

/// A migration from another forge, run inside the request.
async fn migrate_forge(api: Api, actor: cove_core::Actor, input: MigrateRepoOptions) -> ApiResult {
    let service = input.service.clone().unwrap_or_default();
    if cove_core::migrate::Service::parse(&service).is_none() {
        return Err(ApiError::invalid("service", "unsupported"));
    }
    if input.lfs {
        return Err(ApiError::invalid("lfs", "unsupported"));
    }
    let token = input
        .auth_token
        .filter(|t| !t.is_empty())
        .or(input.auth_password.filter(|p| !p.is_empty()));
    let options = cove_core::migrate::MigrationOptions {
        labels: input.labels,
        milestones: input.milestones,
        issues: input.issues,
        pull_requests: input.pull_requests,
        releases: input.releases,
        wiki: input.wiki,
        visibility: if input.private.unwrap_or(true) {
            Visibility::Private
        } else {
            Visibility::Public
        },
        description: input.description.filter(|d| !d.is_empty()),
        ..Default::default()
    };
    let done = cove_core::migrate::migrate_now(
        &api.ctx,
        &actor,
        cove_core::migrate::StartMigration {
            service,
            clone_url: input.clone_addr,
            api_url: None,
            token,
            owner: input.repo_owner.filter(|o| !o.is_empty()).map(UserRef::Name),
            name: Some(input.repo_name).filter(|n| !n.is_empty()),
            options,
        },
    )
    .await?;
    if done.state != cove_core::migrate::MigrationState::Done {
        return Err(ApiError::invalid("migration", "failed"));
    }
    let repo = done.repository.ok_or_else(ApiError::not_found)?;
    let made = repos::get_repository(&api.ctx, &actor, repos::RepoRef::Id(repo)).await?;
    Ok(created(&repository(&Urls::new(&api), &made)))
}

/// `POST /repos/{owner}/{repo}/mirror-sync`: queues a synchronisation of a pull mirror.
async fn mirror_sync(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    mirrors::sync_pull_mirror(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(json_status(http::StatusCode::OK, &json!({})))
}

/// Gitea's `PushMirror`.
fn push_json(repo_name: &str, m: &PushMirror) -> Value {
    json!({
        "created": time(m.created_at),
        "interval": go_duration(m.interval_seconds),
        "last_error": m.last_error,
        "last_update": time_opt(m.last_synced_at),
        "remote_address": m.remote_url,
        "remote_name": format!("mirror-{}", m.id),
        "repo_name": repo_name,
        "sync_on_commit": m.sync_on_push,
    })
}

fn mirror_id(name: &str) -> ApiResult<i64> {
    name.strip_prefix("mirror-")
        .and_then(|n| n.parse().ok())
        .ok_or_else(ApiError::not_found)
}

/// `GET .../push_mirrors`: all of them (at most ten), unpaged.
async fn list_push(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let found = mirrors::list_push_mirrors(&api.ctx, &actor, repo_ref(owner, repo.clone())).await?;
    let items: Vec<Value> = found.iter().map(|m| push_json(&repo, m)).collect();
    Ok(json(&items))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreatePushMirrorOption {
    interval: Option<String>,
    remote_address: String,
    remote_username: Option<String>,
    remote_password: Option<String>,
    sync_on_commit: Option<bool>,
}

/// `POST .../push_mirrors`.
async fn add_push(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreatePushMirrorOption = json_body(&body)?;
    let interval = match input.interval.as_deref() {
        None | Some("") => None,
        Some(text) => Some(parse_interval(text).ok_or_else(|| ApiError::invalid("interval", "invalid"))?),
    };
    let credentials = match (
        input.remote_username.filter(|u| !u.is_empty()),
        input.remote_password.filter(|p| !p.is_empty()),
    ) {
        (None, None) => None,
        (user, password) => Some(RemoteCredentials {
            username: user.unwrap_or_default(),
            password: password.unwrap_or_default(),
        }),
    };
    let made = mirrors::add_push_mirror(
        &api.ctx,
        &actor,
        NewPushMirror {
            repo: repo_ref(owner, repo.clone()),
            url: input.remote_address,
            credentials,
            sync_on_push: input.sync_on_commit,
            interval_seconds: interval,
        },
    )
    .await?;
    Ok(json(&push_json(&repo, &made)))
}

/// `GET .../push_mirrors/{name}`.
async fn get_push(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    let found =
        mirrors::get_push_mirror(&api.ctx, &actor, repo_ref(owner, repo.clone()), mirror_id(&name)?).await?;
    Ok(json(&push_json(&repo, &found)))
}

/// `DELETE .../push_mirrors/{name}`.
async fn delete_push(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    mirrors::delete_push_mirror(&api.ctx, &actor, repo_ref(owner, repo), mirror_id(&name)?).await?;
    Ok(super::no_content())
}

/// `POST .../push_mirrors-sync`: queues a push to every push mirror of the repository.
async fn sync_push(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    for m in mirrors::list_push_mirrors(&api.ctx, &actor, target.clone()).await? {
        mirrors::sync_push_mirror(&api.ctx, &actor, target.clone(), m.id).await?;
    }
    Ok(json_status(http::StatusCode::OK, &json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_are_go_durations_or_seconds() {
        assert_eq!(parse_interval("8h0m0s"), Some(28800));
        assert_eq!(parse_interval("90m"), Some(5400));
        assert_eq!(parse_interval("3600"), Some(3600));
        assert_eq!(parse_interval(""), Some(0));
        assert_eq!(parse_interval("1x"), None);
        assert_eq!(parse_interval("h"), None);
        assert_eq!(go_duration(28800), "8h0m0s");
        assert_eq!(go_duration(0), "0s");
    }
}
