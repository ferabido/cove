//! Actions: runs (as Gitea's task list), job logs, workflows, secrets, variables, runners, registration
//! tokens and artifacts (E22.13), in Gitea's shapes.
//!
//! The rules are in `cove_core::actions`. One handler serves the four scopes of a resource (repository,
//! organization, the signed-in user, the instance): [`scope_of`] reads the scope from the path.
//!
//! Deviations from Gitea: the `id` of a run (in `/actions/tasks`, in `workflow_run` of an artifact and in
//! `/actions/runs/{run}/artifacts`) is the run's number in the repository; `GET` of a registration token
//! makes a new token like `POST` (the value of an issued token is not kept); an artifact's `/zip` answers
//! the file itself instead of a redirect; the job log is the whole log as plain text, capped at one
//! response of `LINES_MAX` lines per request (`?from=` continues).

use std::collections::HashMap;

use axum::body::Body;
use axum::extract::{MatchedPath, Path, State};
use cove_core::Actor;
use cove_core::actions::admin::{self, ScopeRef};
use cove_core::actions::logs::{self, LogQuery};
use cove_core::actions::runners::{self, Runner};
use cove_core::actions::runs::{self, Run, RunQuery};
use cove_core::actions::secrets::{self, Secret, Variable};
use cove_core::actions::{RunnerScope, artifacts, events};
use cove_core::{ActionJobId, Error, PageRequest, RunnerId};
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, time, time_opt};
use crate::paging::PageCx;
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

type Vars = Path<HashMap<String, String>>;

pub(crate) fn register(routes: &mut Routes) {
    // Runs, jobs, workflows and artifacts: repositories only.
    routes.get("/repos/{owner}/{repo}/actions/tasks", list_tasks);
    routes.get("/repos/{owner}/{repo}/actions/jobs/{job_id}/logs", job_logs);
    routes.get("/repos/{owner}/{repo}/actions/workflows", list_workflows);
    routes.get(
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}",
        get_workflow,
    );
    routes.put(
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/disable",
        disable_workflow,
    );
    routes.put(
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/enable",
        enable_workflow,
    );
    routes.post(
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches",
        dispatch_workflow,
    );
    routes.get("/repos/{owner}/{repo}/actions/artifacts", list_artifacts);
    routes.get(
        "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}",
        get_artifact,
    );
    routes.delete(
        "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}",
        delete_artifact,
    );
    routes.get(
        "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}/zip",
        download_artifact,
    );
    routes.get(
        "/repos/{owner}/{repo}/actions/runs/{run}/artifacts",
        list_run_artifacts,
    );

    // Secrets, variables, runners: four scopes.
    routes.get("/repos/{owner}/{repo}/actions/secrets", list_secrets);
    routes.get("/orgs/{org}/actions/secrets", list_secrets);
    routes.put("/repos/{owner}/{repo}/actions/secrets/{secretname}", put_secret);
    routes.put("/orgs/{org}/actions/secrets/{secretname}", put_secret);
    routes.put("/user/actions/secrets/{secretname}", put_secret);
    routes.delete(
        "/repos/{owner}/{repo}/actions/secrets/{secretname}",
        delete_secret,
    );
    routes.delete("/orgs/{org}/actions/secrets/{secretname}", delete_secret);
    routes.delete("/user/actions/secrets/{secretname}", delete_secret);

    routes.get("/repos/{owner}/{repo}/actions/variables", list_variables);
    routes.get("/orgs/{org}/actions/variables", list_variables);
    routes.get("/user/actions/variables", list_variables);
    routes.get(
        "/repos/{owner}/{repo}/actions/variables/{variablename}",
        get_variable,
    );
    routes.get("/orgs/{org}/actions/variables/{variablename}", get_variable);
    routes.get("/user/actions/variables/{variablename}", get_variable);
    routes.post(
        "/repos/{owner}/{repo}/actions/variables/{variablename}",
        create_variable,
    );
    routes.post("/orgs/{org}/actions/variables/{variablename}", create_variable);
    routes.post("/user/actions/variables/{variablename}", create_variable);
    routes.put(
        "/repos/{owner}/{repo}/actions/variables/{variablename}",
        update_variable,
    );
    routes.put("/orgs/{org}/actions/variables/{variablename}", update_variable);
    routes.put("/user/actions/variables/{variablename}", update_variable);
    routes.delete(
        "/repos/{owner}/{repo}/actions/variables/{variablename}",
        delete_variable,
    );
    routes.delete("/orgs/{org}/actions/variables/{variablename}", delete_variable);
    routes.delete("/user/actions/variables/{variablename}", delete_variable);

    routes.get("/repos/{owner}/{repo}/actions/runners", list_runners);
    routes.get("/orgs/{org}/actions/runners", list_runners);
    routes.get("/user/actions/runners", list_runners);
    routes.get("/admin/actions/runners", list_runners);
    routes.get("/repos/{owner}/{repo}/actions/runners/{runner_id}", get_runner);
    routes.get("/orgs/{org}/actions/runners/{runner_id}", get_runner);
    routes.get("/user/actions/runners/{runner_id}", get_runner);
    routes.get("/admin/actions/runners/{runner_id}", get_runner);
    routes.delete("/repos/{owner}/{repo}/actions/runners/{runner_id}", delete_runner);
    routes.delete("/orgs/{org}/actions/runners/{runner_id}", delete_runner);
    routes.delete("/user/actions/runners/{runner_id}", delete_runner);
    routes.delete("/admin/actions/runners/{runner_id}", delete_runner);
    routes.get(
        "/repos/{owner}/{repo}/actions/runners/registration-token",
        registration_token,
    );
    routes.post(
        "/repos/{owner}/{repo}/actions/runners/registration-token",
        registration_token,
    );
    routes.get(
        "/orgs/{org}/actions/runners/registration-token",
        registration_token,
    );
    routes.post(
        "/orgs/{org}/actions/runners/registration-token",
        registration_token,
    );
    routes.get("/user/actions/runners/registration-token", registration_token);
    routes.post("/user/actions/runners/registration-token", registration_token);
    routes.post("/admin/actions/runners/registration-token", registration_token);
}

// ---------------------------------------------------------------------------------------------------
// Helpers

fn repo_of(vars: &HashMap<String, String>) -> ApiResult<cove_core::repos::RepoRef> {
    match (vars.get("owner"), vars.get("repo")) {
        (Some(owner), Some(repo)) => Ok(repo_ref(owner.clone(), repo.clone())),
        _ => Err(ApiError::not_found()),
    }
}

fn number(vars: &HashMap<String, String>, name: &str) -> ApiResult<i64> {
    vars.get(name)
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| ApiError::bad_request(format!("{name} must be a number")))
}

/// The scope a route is for: its path has the parameters of a repository or an organization, or starts
/// with `/user` or `/admin`.
async fn scope_of(
    api: &Api,
    actor: &Actor,
    matched: &MatchedPath,
    vars: &HashMap<String, String>,
) -> ApiResult<RunnerScope> {
    let reference = if matched.as_str().contains("/{owner}/{repo}") {
        ScopeRef::Repository(repo_of(vars)?)
    } else if let Some(org) = vars.get("org") {
        ScopeRef::Owner(org.clone())
    } else if matched.as_str().starts_with("/api/v1/admin/") {
        ScopeRef::Instance
    } else {
        let owner = actor.user_id().ok_or(Error::Unauthenticated)?;
        return Ok(RunnerScope::Owner { owner });
    };
    Ok(admin::resolve_scope(&api.ctx, actor, reference).await?)
}

fn secret_json(secret: &Secret) -> Value {
    json!({
        "name": secret.name,
        "description": secret.description,
        "created_at": time(secret.created_at),
    })
}

fn variable_json(variable: &Variable) -> Value {
    let (owner_id, repo_id) = match variable.scope {
        RunnerScope::Instance => (0, 0),
        RunnerScope::Owner { owner } => (owner.get(), 0),
        RunnerScope::Repository { repository } => (0, repository.get()),
        _ => (0, 0),
    };
    json!({
        "name": variable.name,
        "data": variable.value,
        "description": variable.description,
        "owner_id": owner_id,
        "repo_id": repo_id,
    })
}

fn runner_json(runner: &Runner) -> Value {
    json!({
        "id": runner.id.get(),
        "name": runner.name,
        "status": runner.status.as_str(),
        "busy": runner.status == runners::RunnerStatus::Active,
        "ephemeral": runner.ephemeral,
        "labels": runner.labels.iter().enumerate().map(|(n, l)| json!({
            "id": n + 1,
            "name": l,
            "type": "custom",
        })).collect::<Vec<_>>(),
    })
}

fn branch_of(git_ref: &str) -> &str {
    git_ref.strip_prefix("refs/heads/").unwrap_or(git_ref)
}

fn run_json(urls: &Urls, path: &str, run: &Run) -> Value {
    json!({
        "id": run.number,
        "name": run.workflow_name,
        "display_title": run.title,
        "event": run.event,
        "head_branch": branch_of(&run.git_ref),
        "head_sha": run.commit,
        "run_number": run.number,
        "status": run.status.as_str(),
        "workflow_id": run.workflow_file.rsplit('/').next().unwrap_or(&run.workflow_file),
        "url": urls.html(&format!("/{path}/actions/runs/{}", run.number)),
        "created_at": time(run.created_at),
        "updated_at": time(run.stopped_at.or(run.started_at).unwrap_or(run.created_at)),
        "run_started_at": time_opt(run.started_at.or(Some(run.created_at))),
    })
}

fn artifact_json(urls: &Urls, path: &str, a: &artifacts::Artifact, head_sha: &str) -> Value {
    let api = urls.api(&format!("/repos/{path}/actions/artifacts/{}", a.id));
    json!({
        "id": a.id,
        "name": a.name,
        "size_in_bytes": a.size,
        "url": api,
        "archive_download_url": format!("{api}/zip"),
        "expired": false,
        "created_at": time(a.created_at),
        "updated_at": time(a.created_at),
        "expires_at": time(a.expires_at),
        "workflow_run": {"id": a.run_number, "repository_id": a.repository.get(), "head_sha": head_sha},
    })
}

fn path_of(vars: &HashMap<String, String>) -> String {
    format!(
        "{}/{}",
        vars.get("owner").map_or("", String::as_str),
        vars.get("repo").map_or("", String::as_str)
    )
}

// ---------------------------------------------------------------------------------------------------
// Runs and jobs

/// `GET /repos/{owner}/{repo}/actions/tasks`: the runs, newest first.
async fn list_tasks(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(vars): Vars,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let repo = repo_of(&vars)?;
    let path = path_of(&vars);
    let urls = Urls::new(&api);
    let query = RunQuery {
        status: params
            .get("status")
            .map(|s| runs::Status::parse(s).ok_or_else(|| ApiError::invalid("status", "invalid")))
            .transpose()?,
        event: params.get("event").map(str::to_owned),
        ..RunQuery::default()
    };
    let listed = cx
        .collect(|page| runs::list_runs(&api.ctx, &actor, repo.clone(), query.clone(), page))
        .await?;
    let total = listed.total.unwrap_or(listed.items.len() as u64);
    cx.respond_with(
        listed.map(|r| run_json(&urls, &path, &r)),
        |items| json!({"total_count": total, "workflow_runs": items}),
    )
}

/// `GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs`: the log as plain text; `from` (a line index)
/// continues after the first 1000 lines.
async fn job_logs(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(vars): Vars,
    params: Params,
) -> ApiResult {
    let repo = repo_of(&vars)?;
    let job = ActionJobId::new(number(&vars, "job_id")?);
    let from = params.number("from")?.unwrap_or(0).max(0);
    let log = logs::get_job_log_by_id(
        &api.ctx,
        &actor,
        repo,
        job,
        LogQuery::Range {
            from,
            limit: logs::LINES_MAX,
        },
    )
    .await?;
    let mut text = String::new();
    for line in &log.lines {
        text.push_str(&line.text);
        text.push('\n');
    }
    let mut response = axum::response::Response::new(Body::from(text));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok(response)
}

// ---------------------------------------------------------------------------------------------------
// Workflows

fn workflow_json(urls: &Urls, path: &str, w: &admin::WorkflowInfo) -> Value {
    let id = w.file.rsplit('/').next().unwrap_or(&w.file);
    json!({
        "id": id,
        "name": w.name,
        "path": w.file,
        "state": if w.disabled { "disabled_manually" } else { "active" },
        "url": urls.api(&format!("/repos/{path}/actions/workflows/{id}")),
        "html_url": urls.html(&format!("/{path}/actions?workflow={id}")),
        "badge_url": urls.html(&format!("/{path}/actions/workflows/{id}/badge.svg")),
    })
}

/// `GET /repos/{owner}/{repo}/actions/workflows`.
async fn list_workflows(State(api): State<Api>, Caller(actor): Caller, Path(vars): Vars) -> ApiResult {
    let found = admin::list_workflows(&api.ctx, &actor, repo_of(&vars)?).await?;
    let urls = Urls::new(&api);
    let path = path_of(&vars);
    Ok(json(&json!({
        "total_count": found.len(),
        "workflows": found.iter().map(|w| workflow_json(&urls, &path, w)).collect::<Vec<_>>(),
    })))
}

async fn find_workflow(
    api: &Api,
    actor: &Actor,
    vars: &HashMap<String, String>,
) -> ApiResult<admin::WorkflowInfo> {
    let wanted = vars.get("workflow_id").cloned().unwrap_or_default();
    admin::list_workflows(&api.ctx, actor, repo_of(vars)?)
        .await?
        .into_iter()
        .find(|w| w.file == wanted || w.file.rsplit('/').next() == Some(wanted.as_str()))
        .ok_or_else(ApiError::not_found)
}

/// `GET /repos/{owner}/{repo}/actions/workflows/{workflow_id}`.
async fn get_workflow(State(api): State<Api>, Caller(actor): Caller, Path(vars): Vars) -> ApiResult {
    let found = find_workflow(&api, &actor, &vars).await?;
    Ok(json(&workflow_json(&Urls::new(&api), &path_of(&vars), &found)))
}

async fn switch_workflow(api: Api, actor: Actor, vars: HashMap<String, String>, disabled: bool) -> ApiResult {
    let found = find_workflow(&api, &actor, &vars).await?;
    admin::set_workflow_disabled(&api.ctx, &actor, repo_of(&vars)?, &found.file, disabled).await?;
    Ok(no_content())
}

/// `PUT /repos/{owner}/{repo}/actions/workflows/{workflow_id}/disable`.
async fn disable_workflow(State(api): State<Api>, Caller(actor): Caller, Path(vars): Vars) -> ApiResult {
    switch_workflow(api, actor, vars, true).await
}

/// `PUT /repos/{owner}/{repo}/actions/workflows/{workflow_id}/enable`.
async fn enable_workflow(State(api): State<Api>, Caller(actor): Caller, Path(vars): Vars) -> ApiResult {
    switch_workflow(api, actor, vars, false).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DispatchOption {
    #[serde(rename = "ref")]
    git_ref: String,
    inputs: std::collections::BTreeMap<String, String>,
}

/// `POST /repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches`.
async fn dispatch_workflow(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(vars): Vars,
    body: bytes::Bytes,
) -> ApiResult {
    let input: DispatchOption = json_body(&body)?;
    if input.git_ref.is_empty() {
        return Err(ApiError::invalid("ref", "required"));
    }
    let git_ref = input
        .git_ref
        .strip_prefix("refs/heads/")
        .or_else(|| input.git_ref.strip_prefix("refs/tags/"))
        .unwrap_or(&input.git_ref)
        .to_owned();
    events::dispatch_workflow(
        &api.ctx,
        &actor,
        repo_of(&vars)?,
        events::DispatchWorkflow {
            workflow: vars.get("workflow_id").cloned().unwrap_or_default(),
            git_ref: Some(git_ref),
            inputs: input.inputs,
        },
    )
    .await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Artifacts

async fn artifacts_of(
    api: &Api,
    actor: &Actor,
    vars: &HashMap<String, String>,
    cx: &PageCx,
    name: Option<&str>,
) -> ApiResult {
    let repo = repo_of(vars)?;
    let path = path_of(vars);
    let urls = Urls::new(api);
    let listed = cx
        .collect(|page| artifacts::list_artifacts(&api.ctx, actor, repo.clone(), name, page))
        .await?;
    let total = listed.total.unwrap_or(listed.items.len() as u64);
    cx.respond_with(
        listed.map(|a| artifact_json(&urls, &path, &a, "")),
        |items| json!({"total_count": total, "artifacts": items}),
    )
}

/// `GET /repos/{owner}/{repo}/actions/artifacts`.
async fn list_artifacts(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(vars): Vars,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    artifacts_of(&api, &actor, &vars, &cx, params.get("name")).await
}

/// `GET /repos/{owner}/{repo}/actions/runs/{run}/artifacts`.
async fn list_run_artifacts(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(vars): Vars,
    params: Params,
) -> ApiResult {
    let number = number(&vars, "run")?;
    let found = artifacts::list_run_artifacts(&api.ctx, &actor, repo_of(&vars)?, number).await?;
    let urls = Urls::new(&api);
    let path = path_of(&vars);
    let name = params.get("name");
    let items: Vec<Value> = found
        .iter()
        .filter(|a| name.is_none_or(|n| a.name == n))
        .map(|a| artifact_json(&urls, &path, a, ""))
        .collect();
    Ok(json(&json!({"total_count": items.len(), "artifacts": items})))
}

/// `GET /repos/{owner}/{repo}/actions/artifacts/{artifact_id}`.
async fn get_artifact(State(api): State<Api>, Caller(actor): Caller, Path(vars): Vars) -> ApiResult {
    let found =
        artifacts::get_artifact(&api.ctx, &actor, repo_of(&vars)?, number(&vars, "artifact_id")?).await?;
    Ok(json(&artifact_json(
        &Urls::new(&api),
        &path_of(&vars),
        &found,
        "",
    )))
}

/// `DELETE /repos/{owner}/{repo}/actions/artifacts/{artifact_id}`.
async fn delete_artifact(State(api): State<Api>, Caller(actor): Caller, Path(vars): Vars) -> ApiResult {
    artifacts::delete_artifact(&api.ctx, &actor, repo_of(&vars)?, number(&vars, "artifact_id")?).await?;
    Ok(no_content())
}

/// `GET /repos/{owner}/{repo}/actions/artifacts/{artifact_id}/zip`: the file itself.
async fn download_artifact(State(api): State<Api>, Caller(actor): Caller, Path(vars): Vars) -> ApiResult {
    let (artifact, content) =
        artifacts::download_artifact(&api.ctx, &actor, repo_of(&vars)?, number(&vars, "artifact_id")?)
            .await?;
    let size = content.size;
    let mut response = axum::response::Response::new(Body::from_stream(content.into_stream()));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    if let Ok(value) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}.zip\"",
        artifact.name.replace('"', "")
    )) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = HeaderValue::from_str(&size.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    Ok(response)
}

// ---------------------------------------------------------------------------------------------------
// Secrets and variables

/// `GET .../actions/secrets`.
async fn list_secrets(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
    cx: PageCx,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let listed = cx
        .collect(|page| secrets::list_secrets(&api.ctx, &actor, scope, page))
        .await?;
    cx.respond(listed.map(|s| secret_json(&s)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SecretOption {
    data: String,
    description: String,
}

/// `PUT .../actions/secrets/{secretname}`: `201` for a new secret, `204` for a replaced one.
async fn put_secret(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
    body: bytes::Bytes,
) -> ApiResult {
    let input: SecretOption = json_body(&body)?;
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let name = vars.get("secretname").cloned().unwrap_or_default();
    let existed = secrets::list_secrets(&api.ctx, &actor, scope, PageRequest::first().with_limit(200))
        .await?
        .items
        .iter()
        .any(|s| s.name.eq_ignore_ascii_case(&name));
    secrets::set_secret(&api.ctx, &actor, scope, &name, &input.data, &input.description).await?;
    Ok(if existed {
        no_content()
    } else {
        super::json_status(StatusCode::CREATED, &Value::Null)
    })
}

/// `DELETE .../actions/secrets/{secretname}`.
async fn delete_secret(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    secrets::delete_secret(
        &api.ctx,
        &actor,
        scope,
        vars.get("secretname").map_or("", String::as_str),
    )
    .await?;
    Ok(no_content())
}

/// `GET .../actions/variables`.
async fn list_variables(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
    cx: PageCx,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let listed = cx
        .collect(|page| secrets::list_variables(&api.ctx, &actor, scope, page))
        .await?;
    cx.respond(listed.map(|v| variable_json(&v)))
}

/// `GET .../actions/variables/{variablename}`.
async fn get_variable(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let found = secrets::get_variable(
        &api.ctx,
        &actor,
        scope,
        vars.get("variablename").map_or("", String::as_str),
    )
    .await?;
    Ok(json(&variable_json(&found)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VariableOption {
    value: String,
    description: String,
    name: String,
}

/// `POST .../actions/variables/{variablename}`: makes a variable; `409` when it exists.
async fn create_variable(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
    body: bytes::Bytes,
) -> ApiResult {
    let input: VariableOption = json_body(&body)?;
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let name = vars.get("variablename").cloned().unwrap_or_default();
    match secrets::get_variable(&api.ctx, &actor, scope, &name).await {
        Ok(_) => return Err(ApiError::new(StatusCode::CONFLICT, "the variable already exists")),
        Err(Error::NotFound) => {}
        Err(other) => return Err(other.into()),
    }
    secrets::set_variable(&api.ctx, &actor, scope, &name, &input.value, &input.description).await?;
    Ok(created(&Value::Null))
}

/// `PUT .../actions/variables/{variablename}`: changes it; a `name` renames it. `404` when there is none.
async fn update_variable(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
    body: bytes::Bytes,
) -> ApiResult {
    let input: VariableOption = json_body(&body)?;
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let name = vars.get("variablename").cloned().unwrap_or_default();
    secrets::get_variable(&api.ctx, &actor, scope, &name).await?;
    let target = if input.name.is_empty() {
        name.clone()
    } else {
        input.name.clone()
    };
    secrets::set_variable(&api.ctx, &actor, scope, &target, &input.value, &input.description).await?;
    if !target.eq_ignore_ascii_case(&name) {
        secrets::delete_variable(&api.ctx, &actor, scope, &name).await?;
    }
    Ok(no_content())
}

/// `DELETE .../actions/variables/{variablename}`.
async fn delete_variable(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    secrets::delete_variable(
        &api.ctx,
        &actor,
        scope,
        vars.get("variablename").map_or("", String::as_str),
    )
    .await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Runners

/// `GET .../actions/runners`.
async fn list_runners(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
    cx: PageCx,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let listed = cx
        .collect(|page| runners::list_runners(&api.ctx, &actor, scope, page))
        .await?;
    let total = listed.total.unwrap_or(listed.items.len() as u64);
    cx.respond_with(
        listed.map(|r| runner_json(&r)),
        |items| json!({"total_count": total, "runners": items}),
    )
}

/// `GET .../actions/runners/{runner_id}`.
async fn get_runner(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let found = runners::get_runner(
        &api.ctx,
        &actor,
        scope,
        RunnerId::new(number(&vars, "runner_id")?),
    )
    .await?;
    Ok(json(&runner_json(&found)))
}

/// `DELETE .../actions/runners/{runner_id}`.
async fn delete_runner(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    runners::delete_runner(
        &api.ctx,
        &actor,
        scope,
        RunnerId::new(number(&vars, "runner_id")?),
    )
    .await?;
    Ok(no_content())
}

/// `GET` and `POST .../actions/runners/registration-token`: a new token, in the header `token` and in the
/// body.
pub(crate) async fn registration_token(
    State(api): State<Api>,
    Caller(actor): Caller,
    matched: MatchedPath,
    Path(vars): Vars,
) -> ApiResult {
    let scope = scope_of(&api, &actor, &matched, &vars).await?;
    let made = runners::reset_registration_token(&api.ctx, &actor, scope).await?;
    let mut response = json(&json!({"token": made.value}));
    if let Ok(value) = HeaderValue::from_str(&made.value) {
        response.headers_mut().insert("token", value);
    }
    Ok(response)
}
