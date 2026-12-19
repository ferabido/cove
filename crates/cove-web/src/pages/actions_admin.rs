//! The administration of Actions (E22.11): `/{owner}/{repo}/settings/actions` (the switch of Actions as a
//! unit, workflows switched off or started by hand, usage, secrets, variables and runners of the
//! repository) and `/-/admin/actions` (limits, usage and the runners, secrets and variables of the
//! instance). They call `cove_core::actions::{admin, secrets, runners, settings, events}` and hold no
//! rules. Secret values and registration tokens are never shown again after they are saved; a new token is
//! shown once on the answer to its reset.

use std::collections::BTreeMap;

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::actions::RunnerScope;
use cove_core::actions::admin::{self, Usage};
use cove_core::actions::events::{self, DispatchWorkflow};
use cove_core::actions::settings::{self, ActionsSettings};
use cove_core::actions::{runners, secrets};
use cove_core::{Ctx, Error, PageRequest, RunnerId};

use super::admin::failure as admin_failure;
use super::form::{Fields, MAX_BODY_BYTES};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header, unprocessable};
use super::shell::Shell;
use crate::code_pages::human_size;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route(
            "/{owner}/{repo}/settings/actions",
            get(repo_page).post(repo_switch),
        )
        .route("/{owner}/{repo}/settings/actions/workflows", post(repo_workflow))
        .route("/{owner}/{repo}/settings/actions/dispatch", post(repo_dispatch))
        .route("/{owner}/{repo}/settings/actions/secrets", post(repo_secret))
        .route(
            "/{owner}/{repo}/settings/actions/secrets/delete",
            post(repo_secret_delete),
        )
        .route("/{owner}/{repo}/settings/actions/variables", post(repo_variable))
        .route(
            "/{owner}/{repo}/settings/actions/variables/delete",
            post(repo_variable_delete),
        )
        .route("/{owner}/{repo}/settings/actions/runners/token", post(repo_token))
        .route(
            "/{owner}/{repo}/settings/actions/runners/{id}/{what}",
            post(repo_runner),
        )
        .route("/-/admin/actions", get(admin_page).post(admin_save))
        .route("/-/admin/actions/secrets", post(admin_secret))
        .route("/-/admin/actions/secrets/delete", post(admin_secret_delete))
        .route("/-/admin/actions/variables", post(admin_variable))
        .route("/-/admin/actions/variables/delete", post(admin_variable_delete))
        .route("/-/admin/actions/runners/token", post(admin_token))
        .route("/-/admin/actions/runners/{id}/{what}", post(admin_runner))
}

pub(super) struct NameItem {
    pub(super) name: String,
    pub(super) note: String,
}

pub(super) struct RunnerItem {
    pub(super) id: i64,
    pub(super) name: String,
    pub(super) status: String,
    pub(super) labels: String,
    pub(super) disabled: bool,
}

/// Secrets, variables and runners of one scope, for the shared partial.
pub(super) struct ScopeView {
    pub(super) base: String,
    pub(super) secrets: Vec<NameItem>,
    pub(super) variables: Vec<NameItem>,
    pub(super) runners: Vec<RunnerItem>,
    pub(super) token_set: bool,
    pub(super) new_token: Option<String>,
}

pub(super) async fn scope_view(
    ctx: &Ctx,
    user: &SignedInUser,
    scope: RunnerScope,
    base: String,
    new_token: Option<String>,
) -> Result<ScopeView, Error> {
    let actor = user.actor();
    let first = || PageRequest::first().with_limit(100);
    let secrets = secrets::list_secrets(ctx, actor, scope, first()).await?;
    let variables = secrets::list_variables(ctx, actor, scope, first()).await?;
    let runners_page = runners::list_runners(ctx, actor, scope, first()).await?;
    let token = runners::registration_token_info(ctx, actor, scope).await?;
    Ok(ScopeView {
        base,
        secrets: secrets
            .items
            .into_iter()
            .map(|s| NameItem {
                name: s.name,
                note: s.description,
            })
            .collect(),
        variables: variables
            .items
            .into_iter()
            .map(|v| NameItem {
                name: v.name,
                note: v.value,
            })
            .collect(),
        runners: runners_page
            .items
            .into_iter()
            .map(|r| RunnerItem {
                id: r.id.get(),
                name: r.name,
                status: r.status.as_str().to_owned(),
                labels: r.labels.join(", "),
                disabled: r.disabled,
            })
            .collect(),
        token_set: token.is_some(),
        new_token,
    })
}

fn usage_text(usage: &Usage) -> String {
    [
        i18n::tf2(
            "actions_admin.usage_runs",
            "runs",
            &usage.runs.to_string(),
            "open",
            &usage.runs_open.to_string(),
        ),
        i18n::tf2(
            "actions_admin.usage_artifacts",
            "count",
            &usage.artifacts.to_string(),
            "size",
            &human_size(usage.artifact_bytes.max(0) as u64),
        ),
        i18n::tf2(
            "actions_admin.usage_caches",
            "count",
            &usage.caches.to_string(),
            "size",
            &human_size(usage.cache_bytes.max(0) as u64),
        ),
    ]
    .join(" · ")
}

pub(super) fn parse(body: &Bytes) -> Option<Fields> {
    (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(body))
        .flatten()
}

// ---- the repository ----

struct WorkflowItem {
    file: String,
    name: String,
    events: String,
    dispatchable: bool,
    disabled: bool,
    problem: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/actions.html")]
struct RepoPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    enabled: bool,
    usage: String,
    workflows: Vec<WorkflowItem>,
    scope: ScopeView,
}

async fn repo_view(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    saved: bool,
    errors: FormErrors,
    new_token: Option<String>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/actions");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let actor = user.actor();
    let repo = header.repo_ref();
    let list = match admin::list_workflows(ctx, actor, repo.clone()).await {
        Ok(list) => list,
        Err(error) => return failure(&error, &path),
    };
    let usage = match admin::repository_usage(ctx, actor, repo.clone()).await {
        Ok(usage) => usage,
        Err(error) => return failure(&error, &path),
    };
    let enabled = match cove_core::actions::admin::is_enabled(ctx, header.repo_id).await {
        Ok(enabled) => enabled,
        Err(error) => return failure(&error, &path),
    };
    let scope = match scope_view(
        ctx,
        user,
        RunnerScope::Repository {
            repository: header.repo_id,
        },
        path.clone(),
        new_token,
    )
    .await
    {
        Ok(scope) => scope,
        Err(error) => return failure(&error, &path),
    };
    let refused = errors.any();
    unprocessable(
        render(&RepoPage {
            shell: Shell::new(ctx, user.viewer(), &path, "").await,
            repo: header,
            section: "actions",
            saved,
            errors,
            enabled,
            usage: usage_text(&usage),
            workflows: list
                .into_iter()
                .map(|w| WorkflowItem {
                    file: w.file,
                    name: w.name,
                    events: w.events.join(", "),
                    dispatchable: w.dispatchable,
                    disabled: w.disabled,
                    problem: w.problem,
                })
                .collect(),
            scope,
        }),
        refused,
    )
}

#[derive(Default, serde::Deserialize)]
struct SavedQuery {
    #[serde(default)]
    saved: String,
}

async fn repo_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<SavedQuery>,
) -> Response {
    repo_view(
        &ctx,
        &user,
        (&owner, &name),
        !query.saved.is_empty(),
        FormErrors::default(),
        None,
    )
    .await
}

/// What a repository form does.
async fn repo_apply(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    result: Result<Option<String>, Error>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/actions");
    match result {
        Ok(None) => Redirect::to(&format!("{path}?saved=1")).into_response(),
        Ok(Some(token)) => {
            repo_view(ctx, user, (owner, name), true, FormErrors::default(), Some(token)).await
        }
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error, &path),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            repo_view(ctx, user, (owner, name), false, errors, None).await
        }
    }
}

fn repo_scope(header_id: cove_core::RepoId) -> RunnerScope {
    RunnerScope::Repository {
        repository: header_id,
    }
}

async fn repo_id(
    ctx: &Ctx,
    user: &SignedInUser,
    owner: &str,
    name: &str,
) -> Result<cove_core::RepoId, Response> {
    let path = format!("/{owner}/{name}/settings/actions");
    settings_header(ctx, user.viewer(), owner, name, &path)
        .await
        .map(|h| h.repo_id)
}

async fn repo_switch(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = admin::set_repository_enabled(
        &ctx,
        user.actor(),
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        fields.on("enabled"),
    )
    .await
    .map(|_| None);
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

async fn repo_workflow(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = admin::set_workflow_disabled(
        &ctx,
        user.actor(),
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        fields.raw("file"),
        fields.get("disabled") == "1",
    )
    .await
    .map(|()| None);
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

async fn repo_dispatch(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let inputs: BTreeMap<String, String> = fields
        .raw("inputs")
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let git_ref = Some(fields.get("ref").to_owned()).filter(|r| !r.is_empty());
    let result = events::dispatch_workflow(
        &ctx,
        user.actor(),
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        DispatchWorkflow {
            workflow: fields.raw("file").to_owned(),
            git_ref,
            inputs,
        },
    )
    .await;
    match result {
        Ok(number) => Redirect::to(&format!("/{owner}/{name}/actions/runs/{number}")).into_response(),
        other => repo_apply(&ctx, &user, (&owner, &name), other.map(|_| None)).await,
    }
}

async fn repo_secret(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = match repo_id(&ctx, &user, &owner, &name).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = secrets::set_secret(
        &ctx,
        user.actor(),
        repo_scope(id),
        fields.get("name"),
        fields.raw("value"),
        "",
    )
    .await
    .map(|_| None);
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

async fn repo_secret_delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = match repo_id(&ctx, &user, &owner, &name).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = secrets::delete_secret(&ctx, user.actor(), repo_scope(id), fields.get("name"))
        .await
        .map(|()| None);
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

async fn repo_variable(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = match repo_id(&ctx, &user, &owner, &name).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = secrets::set_variable(
        &ctx,
        user.actor(),
        repo_scope(id),
        fields.get("name"),
        fields.raw("value"),
        "",
    )
    .await
    .map(|_| None);
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

async fn repo_variable_delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = match repo_id(&ctx, &user, &owner, &name).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = secrets::delete_variable(&ctx, user.actor(), repo_scope(id), fields.get("name"))
        .await
        .map(|()| None);
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

async fn repo_token(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    let id = match repo_id(&ctx, &user, &owner, &name).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = runners::reset_registration_token(&ctx, user.actor(), repo_scope(id))
        .await
        .map(|t| Some(t.value));
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

pub(super) async fn runner_command(
    ctx: &Ctx,
    user: &SignedInUser,
    scope: RunnerScope,
    id: i64,
    what: &str,
) -> Result<Option<String>, Error> {
    let id = RunnerId::new(id);
    match what {
        "disable" => runners::set_runner_disabled(ctx, user.actor(), scope, id, true)
            .await
            .map(|_| None),
        "enable" => runners::set_runner_disabled(ctx, user.actor(), scope, id, false)
            .await
            .map(|_| None),
        "delete" => runners::delete_runner(ctx, user.actor(), scope, id)
            .await
            .map(|()| None),
        _ => Err(Error::NotFound),
    }
}

async fn repo_runner(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id, what)): Path<(String, String, i64, String)>,
) -> Response {
    let repository = match repo_id(&ctx, &user, &owner, &name).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = runner_command(&ctx, &user, repo_scope(repository), id, &what).await;
    repo_apply(&ctx, &user, (&owner, &name), result).await
}

// ---- the instance ----

struct TopItem {
    name: String,
    size: String,
}

#[derive(Template)]
#[template(path = "pages/admin/actions.html")]
struct AdminPage {
    shell: Shell,
    nav: &'static str,
    saved: bool,
    general_error: Option<String>,
    settings: ActionsSettings,
    usage: String,
    top: Vec<TopItem>,
    scope: ScopeView,
}

async fn admin_view(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    error: Option<String>,
    new_token: Option<String>,
) -> Response {
    let actor = user.actor();
    let settings = match settings::get_settings(ctx, actor).await {
        Ok(s) => s,
        Err(error) => return admin_failure(&error),
    };
    let usage = match admin::instance_usage(ctx, actor).await {
        Ok(u) => u,
        Err(error) => return admin_failure(&error),
    };
    let scope = match scope_view(
        ctx,
        user,
        RunnerScope::Instance,
        "/-/admin/actions".to_owned(),
        new_token,
    )
    .await
    {
        Ok(s) => s,
        Err(error) => return admin_failure(&error),
    };
    let refused = error.is_some();
    let mut response = render(&AdminPage {
        shell: Shell::new(ctx, user.viewer(), "/-/admin/actions", "admin").await,
        nav: "actions",
        saved,
        general_error: error,
        settings,
        usage: usage_text(&usage.total),
        top: usage
            .top
            .into_iter()
            .map(|r| TopItem {
                name: r.repository,
                size: human_size((r.artifact_bytes + r.cache_bytes).max(0) as u64),
            })
            .collect(),
        scope,
    });
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn admin_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    axum::extract::Query(query): axum::extract::Query<SavedQuery>,
) -> Response {
    admin_view(&ctx, &user, !query.saved.is_empty(), None, None).await
}

async fn admin_apply(ctx: &Ctx, user: &SignedInUser, result: Result<Option<String>, Error>) -> Response {
    match result {
        Ok(None) => Redirect::to("/-/admin/actions?saved=1").into_response(),
        Ok(Some(token)) => admin_view(ctx, user, true, None, Some(token)).await,
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => admin_failure(&error),
        Err(error) => {
            let text = i18n::error_message(i18n::current(), &error);
            admin_view(ctx, user, false, Some(text), None).await
        }
    }
}

async fn admin_save(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let number = |name: &str| fields.get(name).parse::<u32>().unwrap_or(0);
    let result = settings::set_settings(
        &ctx,
        user.actor(),
        ActionsSettings {
            artifact_retention_days: number("artifact_retention_days"),
            artifact_max_mb: number("artifact_max_mb"),
            cache_retention_days: number("cache_retention_days"),
            cache_limit_mb: number("cache_limit_mb"),
            run_retention_days: number("run_retention_days"),
        },
    )
    .await
    .map(|_| None);
    admin_apply(&ctx, &user, result).await
}

async fn admin_secret(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = secrets::set_secret(
        &ctx,
        user.actor(),
        RunnerScope::Instance,
        fields.get("name"),
        fields.raw("value"),
        "",
    )
    .await
    .map(|_| None);
    admin_apply(&ctx, &user, result).await
}

async fn admin_secret_delete(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = secrets::delete_secret(&ctx, user.actor(), RunnerScope::Instance, fields.get("name"))
        .await
        .map(|()| None);
    admin_apply(&ctx, &user, result).await
}

async fn admin_variable(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = secrets::set_variable(
        &ctx,
        user.actor(),
        RunnerScope::Instance,
        fields.get("name"),
        fields.raw("value"),
        "",
    )
    .await
    .map(|_| None);
    admin_apply(&ctx, &user, result).await
}

async fn admin_variable_delete(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = secrets::delete_variable(&ctx, user.actor(), RunnerScope::Instance, fields.get("name"))
        .await
        .map(|()| None);
    admin_apply(&ctx, &user, result).await
}

async fn admin_token(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    let result = runners::reset_registration_token(&ctx, user.actor(), RunnerScope::Instance)
        .await
        .map(|t| Some(t.value));
    admin_apply(&ctx, &user, result).await
}

async fn admin_runner(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((id, what)): Path<(i64, String)>,
) -> Response {
    let result = runner_command(&ctx, &user, RunnerScope::Instance, id, &what).await;
    admin_apply(&ctx, &user, result).await
}
