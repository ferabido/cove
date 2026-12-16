//! Commit statuses: `/repos/{owner}/{repo}/statuses/{sha}` and `/repos/{owner}/{repo}/commits/{ref}/status`.

use axum::extract::{Path, State};
use cove_core::statuses::{self, CommitState, CommitStatus, CreateCommitStatus};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, repository, time};
use crate::paging::PageCx;
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/statuses/{sha}", list);
    routes.post("/repos/{owner}/{repo}/statuses/{sha}", create);
    routes.get("/repos/{owner}/{repo}/commits/{ref}/statuses", list);
    routes.get("/repos/{owner}/{repo}/commits/{ref}/status", combined);
}

/// Gitea's `CommitStatus`.
fn status_json(urls: &Urls, repo: &str, status: &CommitStatus) -> Value {
    json!({
        "id": status.id.get(),
        "status": status.state.as_str(),
        "context": status.context,
        "description": status.description,
        "target_url": status.target_url,
        "url": urls.api(&format!("/repos/{repo}/statuses/{}", status.sha)),
        "creator": status.creator.as_ref().map(|c| GUser::basic(urls, c.id, &c.name)),
        "created_at": time(status.created_at),
        "updated_at": time(status.updated_at),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateStatusOption {
    state: String,
    target_url: String,
    description: String,
    context: String,
}

/// `POST /repos/{owner}/{repo}/statuses/{sha}`: `sha` may also be a branch or tag name.
async fn create(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, sha)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreateStatusOption = json_body(&body)?;
    let state = CommitState::parse(&input.state).ok_or_else(|| ApiError::invalid("state", "invalid"))?;
    let made = statuses::create_commit_status(
        &api.ctx,
        &actor,
        CreateCommitStatus {
            repo: repo_ref(owner.clone(), repo.clone()),
            revision: sha,
            context: Some(input.context).filter(|c| !c.is_empty()),
            state,
            target_url: Some(input.target_url).filter(|u| !u.is_empty()),
            description: Some(input.description).filter(|d| !d.is_empty()),
        },
    )
    .await?;
    Ok(created(&status_json(
        &Urls::new(&api),
        &format!("{owner}/{repo}"),
        &made,
    )))
}

/// `GET /repos/{owner}/{repo}/statuses/{sha}` and `/commits/{ref}/statuses`: the statuses of a commit,
/// newest first; `state` filters (`sort` is ignored).
async fn list(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(vars): Path<std::collections::HashMap<String, String>>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let (owner, repo) = (vars["owner"].clone(), vars["repo"].clone());
    let revision = vars
        .get("sha")
        .or_else(|| vars.get("ref"))
        .cloned()
        .unwrap_or_default();
    let wanted = match params.get("state") {
        None => None,
        Some(text) => Some(CommitState::parse(text).ok_or_else(|| ApiError::invalid("state", "invalid"))?),
    };
    let urls = Urls::new(&api);
    let target = repo_ref(owner.clone(), repo.clone());
    let mut listed = cx
        .collect(|page| statuses::list_commit_statuses(&api.ctx, &actor, target.clone(), &revision, page))
        .await?;
    if let Some(wanted) = wanted {
        listed.items.retain(|s| s.state == wanted);
    }
    let path = format!("{owner}/{repo}");
    cx.respond(listed.map(|s| status_json(&urls, &path, &s)))
}

/// `GET /repos/{owner}/{repo}/commits/{ref}/status`: the combined status of a commit. Its `statuses` are
/// the latest of each context (all of them, not paged).
async fn combined(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, revision)): Path<(String, String, String)>,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let found = cove_core::repos::get_repository(&api.ctx, &actor, target.clone()).await?;
    let result = statuses::get_combined_status(&api.ctx, &actor, target, &revision).await?;
    let urls = Urls::new(&api);
    let path = &found.full_name;
    Ok(json(&json!({
        "state": result.state.as_str(),
        "sha": result.sha,
        "total_count": result.total_count,
        "statuses": result.statuses.iter().map(|s| status_json(&urls, path, s)).collect::<Vec<_>>(),
        "repository": repository(&urls, &found),
        "commit_url": urls.api(&format!("/repos/{path}/git/commits/{}", result.sha)),
        "url": urls.api(&format!("/repos/{path}/commits/{}/status", result.sha)),
    })))
}
