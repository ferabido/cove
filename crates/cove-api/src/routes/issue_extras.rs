//! Reactions, time tracking, stopwatches, dependencies, pins and templates of issues (E09.13):
//! `/repos/{owner}/{repo}/issues/{index}/reactions`, `/issues/comments/{id}/reactions`, `/times`,
//! `/stopwatch/*`, `/user/stopwatches`, `/dependencies`, `/blocks`, `/issues/pinned`, `/pulls/pinned`,
//! `/new_pin_allowed`, `/issues/{index}/pin/{position}`, `/issue_templates` and `/issue_config`.
//!
//! The rules are the services'. Not done: the lists of tracked time over a whole repository or user
//! (`/repos/{owner}/{repo}/times`, `/times/{user}`, `/user/times`) and `/issue_config/validate`.

use axum::extract::{Path, State};
use cove_core::issues::{
    self, AddTime, Dependencies, DependencyChange, DependencyIssue, IssueKind, IssueRef, IssueTemplate,
    Reaction, ReactionGroup, ReactionTarget, Relation, Stopwatch, TimeEntry,
};
use cove_core::repos::{self, RepoRef, Repository};
use cove_core::{Actor, CommentId, Error, PageRequest, Timestamp};
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::issues::{issue_json, issue_ref, issue_user, number_of};
use super::pulls::pull_json;
use super::{json, json_status, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, time};
use crate::paging::{Listed, PageCx};
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/issues/{index}/reactions", issue_reactions);
    routes.post("/repos/{owner}/{repo}/issues/{index}/reactions", react_issue);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/reactions", unreact_issue);
    routes.get(
        "/repos/{owner}/{repo}/issues/comments/{id}/reactions",
        comment_reactions,
    );
    routes.post(
        "/repos/{owner}/{repo}/issues/comments/{id}/reactions",
        react_comment,
    );
    routes.delete(
        "/repos/{owner}/{repo}/issues/comments/{id}/reactions",
        unreact_comment,
    );
    routes.get("/repos/{owner}/{repo}/issues/{index}/times", list_times);
    routes.post("/repos/{owner}/{repo}/issues/{index}/times", add_time);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/times", reset_times);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/times/{id}", delete_time);
    routes.post(
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/start",
        start_stopwatch,
    );
    routes.post(
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/stop",
        stop_stopwatch,
    );
    routes.delete(
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/delete",
        cancel_stopwatch,
    );
    routes.get("/user/stopwatches", stopwatches);
    routes.get("/repos/{owner}/{repo}/issues/{index}/dependencies", blocked_by);
    routes.post("/repos/{owner}/{repo}/issues/{index}/dependencies", add_blocker);
    routes.delete(
        "/repos/{owner}/{repo}/issues/{index}/dependencies",
        remove_blocker,
    );
    routes.get("/repos/{owner}/{repo}/issues/{index}/blocks", blocks);
    routes.post("/repos/{owner}/{repo}/issues/{index}/blocks", add_blocked);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/blocks", remove_blocked);
    routes.get("/repos/{owner}/{repo}/issues/pinned", pinned_issues);
    routes.get("/repos/{owner}/{repo}/pulls/pinned", pinned_pulls);
    routes.get("/repos/{owner}/{repo}/new_pin_allowed", new_pin_allowed);
    routes.patch("/repos/{owner}/{repo}/issues/{index}/pin/{position}", move_pin);
    routes.get("/repos/{owner}/{repo}/issue_templates", templates);
    routes.get("/repos/{owner}/{repo}/issue_config", config);
}

// ---------------------------------------------------------------------------------------------------
// Reactions
// ---------------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditReactionOption {
    content: String,
}

/// Gitea's `Reaction`: one per user. The service keeps no time per reaction; `created_at` is the epoch.
fn reaction_list(urls: &Urls, groups: &[ReactionGroup]) -> Vec<Value> {
    let epoch = time(Timestamp::from_unix_millis(0));
    groups
        .iter()
        .flat_map(|g| {
            g.users.iter().map(|u| {
                json!({
                    "user": issue_user(urls, u),
                    "content": g.reaction.as_str(),
                    "created_at": epoch,
                })
            })
        })
        .collect()
}

fn reaction_of(body: &[u8]) -> ApiResult<Reaction> {
    let input: EditReactionOption = json_body(body)?;
    Reaction::parse(&input.content).ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "unknown reaction"))
}

async fn list_reactions(api: &Api, actor: &Actor, cx: &PageCx, target: ReactionTarget) -> ApiResult {
    let groups = issues::list_reactions(&api.ctx, actor, target).await?;
    let items = reaction_list(&Urls::new(api), &groups);
    let total = items.len() as u64;
    cx.respond(Listed {
        items: items
            .into_iter()
            .skip(((cx.page.max(1) - 1) * cx.limit) as usize)
            .take(cx.limit as usize)
            .collect(),
        total: Some(total),
        has_more: total > (((cx.page.max(1) - 1) * cx.limit) as usize + cx.limit as usize) as u64,
    })
}

/// Adds a reaction: `201` with it, `200` when the caller had chosen it already.
async fn react(api: &Api, actor: &Actor, target: ReactionTarget, reaction: Reaction) -> ApiResult {
    let me = signed_in(actor)?;
    let before = issues::list_reactions(&api.ctx, actor, target.clone()).await?;
    let had = before
        .iter()
        .any(|g| g.reaction == reaction && g.users.iter().any(|u| u.id == me));
    issues::add_reaction(&api.ctx, actor, target, reaction).await?;
    let urls = Urls::new(api);
    let user = cove_core::users::get_user(&api.ctx, actor, cove_core::users::UserRef::Id(me)).await?;
    let body = json!({
        "user": GUser::of(&urls, &user, None),
        "content": reaction.as_str(),
        "created_at": time(Timestamp::now()),
    });
    Ok(json_status(
        if had { StatusCode::OK } else { StatusCode::CREATED },
        &body,
    ))
}

async fn unreact(api: &Api, actor: &Actor, target: ReactionTarget, reaction: Reaction) -> ApiResult {
    signed_in(actor)?;
    issues::remove_reaction(&api.ctx, actor, target, reaction).await?;
    Ok(json(&json!({})))
}

fn issue_target(owner: String, repo: String, index: &str) -> ApiResult<ReactionTarget> {
    Ok(ReactionTarget {
        issue: issue_ref(owner, repo, index)?,
        comment: None,
    })
}

async fn comment_target(
    api: &Api,
    actor: &Actor,
    owner: String,
    repo: String,
    id: &str,
) -> ApiResult<ReactionTarget> {
    let comment = CommentId::new(number_of(id)?);
    let issue = issues::comment_issue_ref(&api.ctx, actor, repo_ref(owner, repo), comment).await?;
    Ok(ReactionTarget {
        issue,
        comment: Some(comment),
    })
}

/// `GET /repos/{owner}/{repo}/issues/{index}/reactions`.
async fn issue_reactions(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    list_reactions(&api, &actor, &cx, issue_target(owner, repo, &index)?).await
}

/// `POST /repos/{owner}/{repo}/issues/{index}/reactions`.
async fn react_issue(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    react(
        &api,
        &actor,
        issue_target(owner, repo, &index)?,
        reaction_of(&body)?,
    )
    .await
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/reactions`.
async fn unreact_issue(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    unreact(
        &api,
        &actor,
        issue_target(owner, repo, &index)?,
        reaction_of(&body)?,
    )
    .await
}

/// `GET /repos/{owner}/{repo}/issues/comments/{id}/reactions`.
async fn comment_reactions(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = comment_target(&api, &actor, owner, repo, &id).await?;
    list_reactions(&api, &actor, &cx, target).await
}

/// `POST /repos/{owner}/{repo}/issues/comments/{id}/reactions`.
async fn react_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let target = comment_target(&api, &actor, owner, repo, &id).await?;
    react(&api, &actor, target, reaction_of(&body)?).await
}

/// `DELETE /repos/{owner}/{repo}/issues/comments/{id}/reactions`.
async fn unreact_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let target = comment_target(&api, &actor, owner, repo, &id).await?;
    unreact(&api, &actor, target, reaction_of(&body)?).await
}

// ---------------------------------------------------------------------------------------------------
// Time tracking
// ---------------------------------------------------------------------------------------------------

async fn repository_of(api: &Api, actor: &Actor, issue: &IssueRef) -> ApiResult<Repository> {
    Ok(repos::get_repository(&api.ctx, actor, issue.repo.clone()).await?)
}

pub(crate) async fn tracked_json(
    api: &Api,
    actor: &Actor,
    repo: &Repository,
    issue: &IssueRef,
    entry: &TimeEntry,
) -> ApiResult<Value> {
    let found = issues::get_issue(&api.ctx, actor, issue.clone()).await?;
    let (user_id, user_name) = entry
        .user
        .as_ref()
        .map_or((0, String::new()), |u| (u.id.get(), u.name.clone()));
    Ok(json!({
        "id": entry.id.get(),
        "created": time(entry.created_at),
        "issue_id": entry.issue.get(),
        "issue": issue_json(api, actor, repo, &found, None).await?,
        "time": entry.seconds,
        "user_id": user_id,
        "user_name": user_name,
    }))
}

/// `GET /repos/{owner}/{repo}/issues/{index}/times`: `user`, `since` and `before` narrow the list.
async fn list_times(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let issue = issue_ref(owner, repo, &index)?;
    let repository = repository_of(&api, &actor, &issue).await?;
    let user = params.get("user").map(str::to_lowercase);
    let since: Option<Timestamp> = params.get("since").and_then(|t| t.parse().ok());
    let before: Option<Timestamp> = params.get("before").and_then(|t| t.parse().ok());
    let listed = cx
        .collect(|page| issues::list_time(&api.ctx, &actor, issue.clone(), page))
        .await?;
    let mut items = Vec::new();
    for entry in &listed.items {
        let named = entry.user.as_ref().map(|u| u.name.to_lowercase());
        if user.as_ref().is_some_and(|u| named.as_ref() != Some(u))
            || since.is_some_and(|s| entry.created_at < s)
            || before.is_some_and(|b| entry.created_at > b)
        {
            continue;
        }
        items.push(tracked_json(&api, &actor, &repository, &issue, entry).await?);
    }
    cx.respond(Listed {
        items,
        total: listed.total,
        has_more: listed.has_more,
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AddTimeOption {
    time: i64,
    user_name: Option<String>,
}

/// `POST /repos/{owner}/{repo}/issues/{index}/times`: the caller's own time (`created` is ignored; another
/// `user_name` is `403`).
async fn add_time(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let me = signed_in(&actor)?;
    let input: AddTimeOption = json_body(&body)?;
    let issue = issue_ref(owner, repo, &index)?;
    if let Some(name) = input.user_name.as_deref().filter(|n| !n.is_empty()) {
        let user = cove_core::users::get_user(&api.ctx, &actor, cove_core::users::UserRef::Id(me)).await?;
        if !user.name.eq_ignore_ascii_case(name) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "time is entered for oneself only",
            ));
        }
    }
    let repository = repository_of(&api, &actor, &issue).await?;
    let entry = issues::add_time(
        &api.ctx,
        &actor,
        AddTime {
            issue: issue.clone(),
            seconds: input.time,
        },
    )
    .await
    .map_err(|e| match e {
        Error::Invalid { .. } => ApiError::bad_request("time must be 1 to 3,600,000 seconds"),
        other => other.into(),
    })?;
    Ok(json(
        &tracked_json(&api, &actor, &repository, &issue, &entry).await?,
    ))
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/times`: removes the caller's entries.
async fn reset_times(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    let me = signed_in(&actor)?;
    let issue = issue_ref(owner, repo, &index)?;
    let mut mine = Vec::new();
    let mut cursor = None;
    loop {
        let page = issues::list_time(
            &api.ctx,
            &actor,
            issue.clone(),
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        mine.extend(
            page.items
                .iter()
                .filter(|e| e.user.as_ref().is_some_and(|u| u.id == me))
                .map(|e| e.id),
        );
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    for id in mine {
        issues::delete_time(&api.ctx, &actor, issue.clone(), id).await?;
    }
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/times/{id}`.
async fn delete_time(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    let issue = issue_ref(owner, repo, &index)?;
    issues::delete_time(
        &api.ctx,
        &actor,
        issue,
        cove_core::TimeEntryId::new(number_of(&id)?),
    )
    .await?;
    Ok(no_content())
}

fn duration_text(seconds: i64) -> String {
    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m{s}s"),
        _ => format!("{h}h{m}m{s}s"),
    }
}

fn stopwatch_json(s: &Stopwatch) -> Value {
    json!({
        "created": time(s.started_at),
        "duration": duration_text(s.elapsed_seconds),
        "issue_index": s.number,
        "issue_title": s.title,
        "repo_name": s.repository,
        "repo_owner_name": s.owner,
        "seconds": s.elapsed_seconds,
    })
}

/// `POST .../stopwatch/start`: `201`, `409` while another stopwatch runs.
async fn start_stopwatch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    issues::start_stopwatch(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    Ok(json_status(StatusCode::CREATED, &json!({})))
}

/// `POST .../stopwatch/stop`: `201`; the elapsed time becomes an entry.
async fn stop_stopwatch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    issues::stop_stopwatch(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    Ok(json_status(StatusCode::CREATED, &json!({})))
}

/// `DELETE .../stopwatch/delete`.
async fn cancel_stopwatch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    issues::cancel_stopwatch(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    Ok(no_content())
}

/// `GET /user/stopwatches`: the running stopwatch (a user has at most one).
async fn stopwatches(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    signed_in(&actor)?;
    let running = issues::my_stopwatch(&api.ctx, &actor).await?;
    let items: Vec<Value> = running.iter().map(stopwatch_json).collect();
    cx.respond(Listed {
        total: Some(items.len() as u64),
        has_more: false,
        items,
    })
}

// ---------------------------------------------------------------------------------------------------
// Dependencies
// ---------------------------------------------------------------------------------------------------

async fn dependency_json(api: &Api, actor: &Actor, dep: &DependencyIssue) -> ApiResult<Value> {
    let repo = repos::get_repository(&api.ctx, actor, RepoRef::name(&dep.owner, &dep.repository)).await?;
    let issue = issues::get_issue(&api.ctx, actor, IssueRef::new(RepoRef::Id(repo.id), dep.number)).await?;
    issue_json(api, actor, &repo, &issue, None).await
}

async fn dependency_list(
    api: &Api,
    actor: &Actor,
    cx: &PageCx,
    deps: &Dependencies,
    blocks: bool,
) -> ApiResult {
    let source = if blocks { &deps.blocks } else { &deps.blocked_by };
    let mut items = Vec::new();
    for dep in source {
        items.push(dependency_json(api, actor, dep).await?);
    }
    let total = items.len() as u64;
    cx.respond(Listed {
        items: items
            .into_iter()
            .skip(((cx.page.max(1) - 1) * cx.limit) as usize)
            .take(cx.limit as usize)
            .collect(),
        total: Some(total),
        has_more: total > (((cx.page.max(1) - 1) * cx.limit) as usize + cx.limit as usize) as u64,
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct IssueMeta {
    index: i64,
    owner: String,
    repo: String,
}

fn change(issue: IssueRef, relation: Relation, body: &[u8]) -> ApiResult<DependencyChange> {
    let meta: IssueMeta = json_body(body)?;
    if meta.index <= 0 || meta.owner.is_empty() || meta.repo.is_empty() {
        return Err(ApiError::bad_request("index, owner and repo are required"));
    }
    Ok(DependencyChange {
        issue,
        relation,
        other: IssueRef::new(repo_ref(meta.owner, meta.repo), meta.index),
    })
}

async fn edit_dependency(
    api: &Api,
    actor: &Actor,
    issue: IssueRef,
    relation: Relation,
    body: &[u8],
    add: bool,
) -> ApiResult {
    let input = change(issue.clone(), relation, body)?;
    if add {
        issues::add_dependency(&api.ctx, actor, input).await?;
    } else {
        issues::remove_dependency(&api.ctx, actor, input).await?;
    }
    let repo = repository_of(api, actor, &issue).await?;
    let found = issues::get_issue(&api.ctx, actor, issue).await?;
    let body = issue_json(api, actor, &repo, &found, None).await?;
    Ok(json_status(
        if add { StatusCode::CREATED } else { StatusCode::OK },
        &body,
    ))
}

/// `GET .../dependencies`: the issues that block this one.
async fn blocked_by(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let deps = issues::list_dependencies(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    dependency_list(&api, &actor, &cx, &deps, false).await
}

/// `GET .../blocks`: the issues this one blocks.
async fn blocks(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let deps = issues::list_dependencies(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    dependency_list(&api, &actor, &cx, &deps, true).await
}

/// `POST .../dependencies`: the issue named in the body blocks this one.
async fn add_blocker(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let issue = issue_ref(owner, repo, &index)?;
    edit_dependency(&api, &actor, issue, Relation::BlockedBy, &body, true).await
}

/// `DELETE .../dependencies`.
async fn remove_blocker(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let issue = issue_ref(owner, repo, &index)?;
    edit_dependency(&api, &actor, issue, Relation::BlockedBy, &body, false).await
}

/// `POST .../blocks`: this issue blocks the one named in the body.
async fn add_blocked(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let issue = issue_ref(owner, repo, &index)?;
    edit_dependency(&api, &actor, issue, Relation::Blocks, &body, true).await
}

/// `DELETE .../blocks`.
async fn remove_blocked(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let issue = issue_ref(owner, repo, &index)?;
    edit_dependency(&api, &actor, issue, Relation::Blocks, &body, false).await
}

// ---------------------------------------------------------------------------------------------------
// Pins
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/issues/pinned`.
async fn pinned_issues(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let repository = repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let pinned = issues::list_pinned_issues(&api.ctx, &actor, RepoRef::Id(repository.id)).await?;
    let mut out = Vec::new();
    for issue in pinned.iter().filter(|i| i.kind == IssueKind::Issue) {
        out.push(issue_json(&api, &actor, &repository, issue, None).await?);
    }
    Ok(json(&out))
}

/// `GET /repos/{owner}/{repo}/pulls/pinned`.
async fn pinned_pulls(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let repository = repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let pinned = issues::list_pinned_issues(&api.ctx, &actor, RepoRef::Id(repository.id)).await?;
    let mut out = Vec::new();
    for issue in pinned.iter().filter(|i| i.kind == IssueKind::PullRequest) {
        let pull = cove_core::pulls::get_pull_request(
            &api.ctx,
            &actor,
            IssueRef::new(RepoRef::Id(repository.id), issue.number),
        )
        .await?;
        out.push(pull_json(&api, &actor, &repository, &pull).await?);
    }
    Ok(json(&out))
}

/// `GET /repos/{owner}/{repo}/new_pin_allowed`: whether one more can be pinned (the limit counts issues and
/// pull requests together).
async fn new_pin_allowed(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let repository = repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let pinned = issues::list_pinned_issues(&api.ctx, &actor, RepoRef::Id(repository.id)).await?;
    let allowed = pinned.len() < issues::PINS_MAX as usize;
    Ok(json(&json!({"issues": allowed, "pull_requests": allowed})))
}

/// `PATCH .../issues/{index}/pin/{position}`: moves a pinned issue (pins it when it is not).
async fn move_pin(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, position)): Path<(String, String, String, String)>,
) -> ApiResult {
    let position: u32 = position
        .parse()
        .map_err(|_| ApiError::bad_request("position: not a number"))?;
    issues::pin_issue(&api.ctx, &actor, issue_ref(owner, repo, &index)?, Some(position))
        .await
        .map_err(|e| match e {
            Error::Invalid { .. } => ApiError::bad_request("position out of range"),
            other => other.into(),
        })?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------------------------------

fn field_json(f: &issues::FormField) -> Value {
    let kind = match f.kind {
        issues::FieldKind::Markdown => "markdown",
        issues::FieldKind::Textarea => "textarea",
        issues::FieldKind::Input => "input",
        issues::FieldKind::Dropdown => "dropdown",
        issues::FieldKind::Checkboxes => "checkboxes",
    };
    let options: Vec<Value> = f
        .options
        .iter()
        .map(|o| {
            if f.kind == issues::FieldKind::Checkboxes {
                json!({"label": o.label, "required": o.required})
            } else {
                json!(o.label)
            }
        })
        .collect();
    let mut attributes = json!({
        "label": f.label,
        "description": f.description,
        "placeholder": f.placeholder,
        "value": f.value,
        "render": f.render,
        "multiple": f.multiple,
        "options": options,
    });
    if let Some(default) = f.default {
        attributes["default"] = json!(default);
    }
    let visible: Vec<&str> = [(f.in_form, "form"), (f.in_content, "content")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    json!({
        "type": kind,
        "id": f.id.clone().unwrap_or_default(),
        "attributes": attributes,
        "validations": {"required": f.required, "is_number": f.is_number},
        "visible": visible,
    })
}

fn template_json(t: &IssueTemplate, branch: &str) -> Value {
    json!({
        "name": t.name,
        "title": t.title,
        "about": t.about,
        "labels": t.labels,
        "assignees": t.assignees,
        "ref": t.git_ref.clone().unwrap_or_else(|| format!("refs/heads/{branch}")),
        "content": t.content,
        "file_name": t.file.rsplit('/').next().unwrap_or(&t.file),
        "body": t.fields.iter().map(field_json).collect::<Vec<_>>(),
    })
}

/// `GET /repos/{owner}/{repo}/issue_templates`: the valid templates of the default branch.
async fn templates(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let found = issues::list_issue_templates(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let branch = found.branch.clone().unwrap_or_default();
    Ok(json(
        &found
            .templates
            .iter()
            .map(|t| template_json(t, &branch))
            .collect::<Vec<_>>(),
    ))
}

/// `GET /repos/{owner}/{repo}/issue_config`.
async fn config(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let found = issues::list_issue_templates(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(json(&json!({
        "blank_issues_enabled": found.config.blank_issues_enabled,
        "contact_links": found.config.contact_links.iter()
            .map(|l| json!({"name": l.name, "url": l.url, "about": l.about}))
            .collect::<Vec<_>>(),
    })))
}
