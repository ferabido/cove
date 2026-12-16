//! The administration pages of the system (E14.12, E14.13): the instance settings, the job queue, the
//! scheduled tasks, the recent log entries and the trail of tool calls. They call `cove_core::instance`,
//! `jobs`, `system` and `audit` and hold no rules; the dashboard and the lists of users, organizations and
//! repositories are in [`super::admin`].
//!
//! | Path | What |
//! |---|---|
//! | `GET\|POST /-/admin/settings` | the runtime settings (editable), the settings fixed at start (read only, with their source) |
//! | `GET /-/admin/jobs[?state=&cursor=]`, `POST /-/admin/jobs/{id}/retry\|delete` | the queue |
//! | `GET /-/admin/tasks`, `POST /-/admin/tasks/run` | the scheduled tasks, "run now" |
//! | `GET /-/admin/logs[?level=]` | the recent log entries |
//! | `GET /-/admin/tool-calls[?tool=&outcome=&cursor=]` | the trail of MCP tool calls |

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::audit::{self, ToolCallQuery};
use cove_core::instance::{self, MCP_TOOLSETS, TwoFactorExternal, UpdateInstanceSettings};
use cove_core::jobs::{self, JobQuery, JobState};
use cove_core::system::{self, LogLevel};
use cove_core::{ActorRef, Ctx, Error};
use serde::Deserialize;

use super::admin::{cursor_request, failure, next_url, time_text};
use super::repo_header::FormErrors;
use super::shell::Shell;
use crate::i18n;
use crate::render;

const MAX_BODY_BYTES: usize = 64 * 1024;
/// The most characters of an error or an argument list on one row.
const TEXT_MAX_CHARS: usize = 300;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/admin/settings", get(settings_page).post(save_settings))
        .route("/-/admin/jobs", get(jobs_page))
        .route("/-/admin/jobs/{id}/retry", post(retry_job))
        .route("/-/admin/jobs/{id}/delete", post(delete_job))
        .route("/-/admin/tasks", get(tasks_page))
        .route("/-/admin/tasks/run", post(run_task))
        .route("/-/admin/logs", get(logs_page))
        .route("/-/admin/tool-calls", get(tool_calls_page))
}

fn short(text: &str) -> String {
    if text.chars().count() > TEXT_MAX_CHARS {
        text.chars().take(TEXT_MAX_CHARS).collect::<String>() + "…"
    } else {
        text.to_owned()
    }
}

async fn shell(ctx: &Ctx, user: &SignedInUser, path: &str) -> Shell {
    Shell::new(ctx, user.viewer(), path, "admin").await
}

// ---- Settings --------------------------------------------------------------------------------------------

struct Toolset {
    name: &'static str,
    on: bool,
}

struct SettingsForm {
    require_sign_in: bool,
    discovery_requires_sign_in: bool,
    users_may_create_organizations: bool,
    code_search_enabled: bool,
    oauth_dynamic_registration: bool,
    require_two_factor: bool,
    two_factor_external: &'static str,
    repository_trash_days: String,
    audit_retention_days: String,
    max_repositories_per_user: String,
    max_repository_size_mb: String,
    max_push_file_size_mb: String,
    max_upload_size_mb: String,
    toolsets: Vec<Toolset>,
}

struct FixedRow {
    key: String,
    value: String,
    source: String,
    description: String,
}

#[derive(Template)]
#[template(path = "pages/admin/settings.html")]
struct SettingsPage {
    shell: Shell,
    nav: &'static str,
    form: SettingsForm,
    fixed: Vec<FixedRow>,
    saved: bool,
    errors: FormErrors,
}

fn form_of(settings: &instance::InstanceSettings) -> SettingsForm {
    SettingsForm {
        require_sign_in: settings.require_sign_in,
        discovery_requires_sign_in: settings.discovery_requires_sign_in,
        users_may_create_organizations: settings.users_may_create_organizations,
        code_search_enabled: settings.code_search_enabled,
        oauth_dynamic_registration: settings.oauth_dynamic_registration,
        require_two_factor: settings.require_two_factor,
        two_factor_external: settings.two_factor_external.as_str(),
        repository_trash_days: settings.repository_trash_days.to_string(),
        audit_retention_days: settings.audit_retention_days.to_string(),
        max_repositories_per_user: settings.max_repositories_per_user.to_string(),
        max_repository_size_mb: settings.max_repository_size_mb.to_string(),
        max_push_file_size_mb: settings.max_push_file_size_mb.to_string(),
        max_upload_size_mb: settings.max_upload_size_mb.to_string(),
        toolsets: MCP_TOOLSETS
            .iter()
            .map(|name| Toolset {
                name,
                on: settings.mcp_default_toolsets.iter().any(|t| t == name),
            })
            .collect(),
    }
}

async fn settings_view(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    errors: FormErrors,
    form: Option<SettingsForm>,
) -> Response {
    let settings = match instance::get_instance_settings(ctx, user.actor()).await {
        Ok(settings) => settings,
        Err(error) => return failure(&error),
    };
    let fixed = system::list_fixed_settings(ctx, user.actor())
        .unwrap_or_default()
        .into_iter()
        .map(|s| FixedRow {
            key: s.key,
            value: s.value,
            source: s.source,
            description: s.description,
        })
        .collect();
    let refused = errors.any();
    let mut response = render(&SettingsPage {
        shell: shell(ctx, user, "/-/admin/settings").await,
        nav: "settings",
        form: form.unwrap_or_else(|| form_of(&settings)),
        fixed,
        saved,
        errors,
    });
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

#[derive(Default, Deserialize)]
struct Notice {
    #[serde(default)]
    saved: String,
}

async fn settings_page(State(ctx): State<Ctx>, user: SignedInUser, Query(notice): Query<Notice>) -> Response {
    settings_view(&ctx, &user, !notice.saved.is_empty(), FormErrors::default(), None).await
}

async fn save_settings(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if let Err(error) = system::ensure_administrator(user.actor()) {
        return failure(&error);
    }
    let Ok(form) = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let text = |key: &str| {
        form.iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, v)| v.trim())
            .to_owned()
    };
    let on = |key: &str| form.iter().any(|(k, v)| k == key && v == "1");
    let toolsets: Vec<String> = form
        .iter()
        .filter(|(k, _)| k == "toolset")
        .map(|(_, v)| v.clone())
        .collect();
    let numbers = (
        text("repository_trash_days"),
        text("audit_retention_days"),
        text("max_repositories_per_user"),
        text("max_repository_size_mb"),
        text("max_push_file_size_mb"),
        text("max_upload_size_mb"),
    );
    let echo = || SettingsForm {
        require_sign_in: on("require_sign_in"),
        discovery_requires_sign_in: on("discovery_requires_sign_in"),
        users_may_create_organizations: on("users_may_create_organizations"),
        code_search_enabled: on("code_search_enabled"),
        oauth_dynamic_registration: on("oauth_dynamic_registration"),
        require_two_factor: on("require_two_factor"),
        two_factor_external: TwoFactorExternal::parse(&text("two_factor_external"))
            .map_or("password", |m| m.as_str()),
        repository_trash_days: numbers.0.clone(),
        audit_retention_days: numbers.1.clone(),
        max_repositories_per_user: numbers.2.clone(),
        max_repository_size_mb: numbers.3.clone(),
        max_push_file_size_mb: numbers.4.clone(),
        max_upload_size_mb: numbers.5.clone(),
        toolsets: MCP_TOOLSETS
            .iter()
            .map(|name| Toolset {
                name,
                on: toolsets.iter().any(|t| t == name),
            })
            .collect(),
    };
    // A number that is not one is a field error, and nothing is saved.
    let parse = |text: &str, field: &'static str| -> Result<u64, Error> {
        if text.is_empty() {
            return Ok(0);
        }
        text.parse()
            .map_err(|_| Error::invalid(field, cove_core::codes::INVALID))
    };
    let parsed = (|| -> Result<_, Error> {
        Ok((
            parse(&numbers.0, "repository_trash_days")?,
            parse(&numbers.1, "audit_retention_days")?,
            parse(&numbers.2, "max_repositories_per_user")?,
            parse(&numbers.3, "max_repository_size_mb")?,
            parse(&numbers.4, "max_push_file_size_mb")?,
            parse(&numbers.5, "max_upload_size_mb")?,
        ))
    })();
    let result = match parsed {
        Err(error) => Err(error),
        Ok((trash, audit, repos_per_user, repo_mb, file_mb, upload_mb)) => {
            let narrow = |value: u64, field: &'static str| {
                u32::try_from(value).map_err(|_| Error::invalid(field, cove_core::codes::OUT_OF_RANGE))
            };
            match (
                narrow(trash, "repository_trash_days"),
                narrow(audit, "audit_retention_days"),
                narrow(repos_per_user, "max_repositories_per_user"),
            ) {
                (Ok(trash), Ok(audit), Ok(repos_per_user)) => instance::update_instance_settings(
                    &ctx,
                    user.actor(),
                    UpdateInstanceSettings {
                        require_sign_in: Some(on("require_sign_in")),
                        discovery_requires_sign_in: Some(on("discovery_requires_sign_in")),
                        users_may_create_organizations: Some(on("users_may_create_organizations")),
                        code_search_enabled: Some(on("code_search_enabled")),
                        oauth_dynamic_registration: Some(on("oauth_dynamic_registration")),
                        require_two_factor: Some(on("require_two_factor")),
                        two_factor_external: TwoFactorExternal::parse(&text("two_factor_external")),
                        repository_trash_days: Some(trash),
                        audit_retention_days: Some(audit),
                        max_repositories_per_user: Some(repos_per_user),
                        max_repository_size_mb: Some(repo_mb),
                        max_push_file_size_mb: Some(file_mb),
                        max_upload_size_mb: Some(upload_mb),
                        mcp_default_toolsets: Some(toolsets.clone()),
                        ..Default::default()
                    },
                )
                .await
                .map(|_| ()),
                (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => Err(error),
            }
        }
    };
    match result {
        Ok(()) => Redirect::to("/-/admin/settings?saved=1").into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            settings_view(&ctx, &user, false, errors, Some(echo())).await
        }
    }
}

// ---- Jobs ------------------------------------------------------------------------------------------------

struct JobRow {
    id: i64,
    name: String,
    state: &'static str,
    attempts: String,
    run_at: String,
    error: String,
    can_retry: bool,
    can_delete: bool,
}

struct CountRow {
    name: String,
    state: &'static str,
    count: u64,
}

#[derive(Default, Deserialize)]
struct JobsQuery {
    #[serde(default)]
    state: String,
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    done: String,
}

#[derive(Template)]
#[template(path = "pages/admin/jobs.html")]
struct JobsPage {
    shell: Shell,
    nav: &'static str,
    state: String,
    counts: Vec<CountRow>,
    rows: Vec<JobRow>,
    next: Option<String>,
    done: bool,
    general_error: Option<String>,
}

fn job_state(text: &str) -> Option<JobState> {
    match text {
        "pending" => Some(JobState::Pending),
        "running" => Some(JobState::Running),
        "dead" => Some(JobState::Dead),
        _ => None,
    }
}

async fn jobs_view(ctx: &Ctx, user: &SignedInUser, query: &JobsQuery, error: Option<String>) -> Response {
    let counts = match jobs::job_counts(ctx, user.actor()).await {
        Ok(counts) => counts,
        Err(error) => return failure(&error),
    };
    let page = match jobs::list_jobs(
        ctx,
        user.actor(),
        JobQuery {
            state: job_state(&query.state),
            name: None,
        },
        cursor_request(&query.cursor),
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return failure(&error),
    };
    let rows = page
        .items
        .iter()
        .map(|job| JobRow {
            id: job.id,
            name: job.name.clone(),
            state: job.state.as_str(),
            attempts: format!("{}/{}", job.attempts, job.max_attempts),
            run_at: time_text(job.run_at),
            error: job.last_error.as_deref().map(short).unwrap_or_default(),
            can_retry: job.state == JobState::Dead,
            can_delete: job.state != JobState::Running,
        })
        .collect();
    let mut response = render(&JobsPage {
        shell: shell(ctx, user, "/-/admin/jobs").await,
        nav: "jobs",
        state: query.state.clone(),
        counts: counts
            .iter()
            .map(|c| CountRow {
                name: c.name.clone(),
                state: c.state.as_str(),
                count: c.count,
            })
            .collect(),
        rows,
        next: next_url("/-/admin/jobs", &[("state", &query.state)], page.next_cursor),
        done: !query.done.is_empty(),
        general_error: error.clone(),
    });
    if error.is_some() {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn jobs_page(State(ctx): State<Ctx>, user: SignedInUser, Query(query): Query<JobsQuery>) -> Response {
    jobs_view(&ctx, &user, &query, None).await
}

async fn job_action(ctx: &Ctx, user: &SignedInUser, id: i64, retry: bool) -> Response {
    let result = if retry {
        jobs::retry_job(ctx, user.actor(), id).await.map(|_| ())
    } else {
        jobs::delete_job(ctx, user.actor(), id).await
    };
    match result {
        Ok(()) => Redirect::to("/-/admin/jobs?done=1").into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error),
        Err(error) => {
            let text = i18n::error_message(i18n::current(), &error);
            jobs_view(ctx, user, &JobsQuery::default(), Some(text)).await
        }
    }
}

async fn retry_job(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    job_action(&ctx, &user, id, true).await
}

async fn delete_job(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    job_action(&ctx, &user, id, false).await
}

// ---- Scheduled tasks -------------------------------------------------------------------------------------

struct TaskRow {
    name: String,
    last: String,
    next: String,
}

#[derive(Template)]
#[template(path = "pages/admin/tasks.html")]
struct TasksPage {
    shell: Shell,
    nav: &'static str,
    tasks: Vec<TaskRow>,
    requested: String,
}

#[derive(Default, Deserialize)]
struct TaskNotice {
    #[serde(default)]
    requested: String,
}

async fn tasks_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Query(notice): Query<TaskNotice>,
) -> Response {
    let tasks = match system::list_scheduled_tasks(&ctx, user.actor()).await {
        Ok(tasks) => tasks,
        Err(error) => return failure(&error),
    };
    render(&TasksPage {
        shell: shell(&ctx, &user, "/-/admin/tasks").await,
        nav: "tasks",
        tasks: tasks
            .into_iter()
            .map(|t| TaskRow {
                name: t.name,
                last: t.last_run_at.map(time_text).unwrap_or_default(),
                next: time_text(t.next_run_at),
            })
            .collect(),
        requested: notice.requested,
    })
}

async fn run_task(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    #[derive(Deserialize)]
    struct Form {
        task: String,
    }
    if let Err(error) = system::ensure_administrator(user.actor()) {
        return failure(&error);
    }
    let Ok(form) = serde_urlencoded::from_bytes::<Form>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match system::run_scheduled_task(&ctx, user.actor(), &form.task).await {
        Ok(()) => {
            let query = serde_urlencoded::to_string([("requested", form.task.as_str())]).unwrap_or_default();
            Redirect::to(&format!("/-/admin/tasks?{query}")).into_response()
        }
        Err(error) => failure(&error),
    }
}

// ---- Log -------------------------------------------------------------------------------------------------

struct LogRow {
    at: String,
    level: &'static str,
    target: String,
    message: String,
}

#[derive(Default, Deserialize)]
struct LogQuery {
    #[serde(default)]
    level: String,
}

#[derive(Template)]
#[template(path = "pages/admin/logs.html")]
struct LogsPage {
    shell: Shell,
    nav: &'static str,
    level: &'static str,
    rows: Vec<LogRow>,
}

async fn logs_page(State(ctx): State<Ctx>, user: SignedInUser, Query(query): Query<LogQuery>) -> Response {
    let level = LogLevel::parse(&query.level).unwrap_or(LogLevel::Info);
    let entries = match system::recent_log_entries(user.actor(), level, 200) {
        Ok(entries) => entries,
        Err(error) => return failure(&error),
    };
    render(&LogsPage {
        shell: shell(&ctx, &user, "/-/admin/logs").await,
        nav: "logs",
        level: level.as_str(),
        rows: entries
            .into_iter()
            .map(|e| LogRow {
                at: time_text(e.at),
                level: e.level.as_str(),
                target: e.target,
                message: short(&e.message),
            })
            .collect(),
    })
}

// ---- Tool calls ------------------------------------------------------------------------------------------

struct CallRow {
    at: String,
    actor: String,
    tool: String,
    target: String,
    outcome: String,
    ok: bool,
    duration: String,
    arguments: String,
}

#[derive(Default, Deserialize)]
struct CallQuery {
    #[serde(default)]
    tool: String,
    #[serde(default)]
    outcome: String,
    #[serde(default)]
    cursor: String,
}

#[derive(Template)]
#[template(path = "pages/admin/tool_calls.html")]
struct CallsPage {
    shell: Shell,
    nav: &'static str,
    tool: String,
    outcome: String,
    rows: Vec<CallRow>,
    next: Option<String>,
}

async fn tool_calls_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Query(query): Query<CallQuery>,
) -> Response {
    let page = audit::list_tool_calls(
        &ctx,
        user.actor(),
        ToolCallQuery {
            tool: (!query.tool.trim().is_empty()).then(|| query.tool.trim().to_owned()),
            outcome: (!query.outcome.trim().is_empty()).then(|| query.outcome.trim().to_owned()),
            ..Default::default()
        },
        cursor_request(&query.cursor),
    )
    .await;
    let page = match page {
        Ok(page) => page,
        Err(error) => return failure(&error),
    };
    let mut rows = Vec::new();
    for entry in &page.items {
        let actor = match entry.actor {
            ActorRef::System => i18n::t("security_log.actor_system").into_owned(),
            ActorRef::Anonymous => i18n::t("security_log.actor_anonymous").into_owned(),
            other => match other.user() {
                Some(id) => cove_core::users::get_user(&ctx, user.actor(), cove_core::users::UserRef::Id(id))
                    .await
                    .map_or_else(|_| format!("#{}", id.get()), |u| u.name),
                None => String::new(),
            },
        };
        rows.push(CallRow {
            at: time_text(entry.at),
            actor,
            tool: entry.tool.clone(),
            target: entry.target.clone().unwrap_or_default(),
            ok: entry.outcome == "ok",
            outcome: entry.outcome.clone(),
            duration: format!("{} ms", entry.duration_ms),
            arguments: short(&serde_json::Value::Object(entry.arguments.clone()).to_string()),
        });
    }
    render(&CallsPage {
        shell: shell(&ctx, &user, "/-/admin/tool-calls").await,
        nav: "tool_calls",
        next: next_url(
            "/-/admin/tool-calls",
            &[("tool", &query.tool), ("outcome", &query.outcome)],
            page.next_cursor,
        ),
        tool: query.tool,
        outcome: query.outcome,
        rows,
    })
}
