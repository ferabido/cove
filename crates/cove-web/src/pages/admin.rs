//! The administration area (E14.11): users, organizations and repositories of the instance, and the
//! dashboard it starts at. Only administrators see it; everyone else gets a 404, as for every administration
//! page. The pages call the services (`cove_core::users`, `orgs`, `teams`, `repos`, `system`) and hold no
//! rules. The system pages (settings, jobs, tasks, log, tool calls) are in [`super::admin_system`].
//!
//! | Path | What |
//! |---|---|
//! | `GET /-/admin` | the dashboard (E14.13) |
//! | `GET /-/admin/users[?q=&cursor=]`, `POST /-/admin/users/batch` | list, search, batch actions |
//! | `GET /-/admin/users/new`, `POST /-/admin/users` | create |
//! | `GET /-/admin/users/{name}`, `POST /-/admin/users/{name}[/disable\|enable\|delete\|cancel-deletion]` | one user |
//! | `GET /-/admin/orgs[?q=&cursor=]` | organizations with their owners |
//! | `GET /-/admin/repos[?q=&owner=&cursor=]`, `POST /-/admin/repos/batch` | repositories with sizes and owners |
//! | `GET /-/admin/repos/{id}`, `POST /-/admin/repos/{id}[/delete]` | one repository: size limit, delete |

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::orgs::{self, OrganizationQuery};
use cove_core::repos::{self, RepoRef, RepositoryQuery, UpdateRepositoryFeatures};
use cove_core::teams::{self, TeamQuery, TeamRef};
use cove_core::users::{
    self, CreateUser, Password, RequestAccountDeletion, UpdateUser, UserQuery, UserRef, UserState,
};
use cove_core::{Ctx, Cursor, Error, PageRequest, RepoId, system};
use serde::Deserialize;

use super::repo_header::FormErrors;
use super::shell::Shell;
use crate::i18n;
use crate::render;

const PAGE_SIZE: u32 = 25;
const MAX_BODY_BYTES: usize = 64 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/admin", get(dashboard))
        .route("/-/admin/users", get(users_page).post(create_user))
        .route("/-/admin/users/new", get(new_user_page))
        .route("/-/admin/users/batch", post(users_batch))
        .route("/-/admin/users/{name}", get(user_page).post(update_user))
        .route("/-/admin/users/{name}/disable", post(disable_user))
        .route("/-/admin/users/{name}/enable", post(enable_user))
        .route("/-/admin/users/{name}/delete", post(delete_user))
        .route("/-/admin/users/{name}/cancel-deletion", post(cancel_deletion))
        .route("/-/admin/orgs", get(orgs_page))
        .route("/-/admin/repos", get(repos_page))
        .route("/-/admin/repos/batch", post(repos_batch))
        .route("/-/admin/repos/{id}", get(repo_page).post(update_repo))
        .route("/-/admin/repos/{id}/delete", post(delete_repo))
}

/// The response for a refused call: what an administrator may not do or see does not exist for others.
pub(super) fn failure(error: &Error) -> Response {
    match error {
        Error::NotFound | Error::Forbidden | Error::Unauthenticated => StatusCode::NOT_FOUND.into_response(),
        other => {
            tracing::warn!(error = %other, "an administration page failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `Ok` for administrators; the 404 for everybody else.
fn admin_only(user: &SignedInUser) -> Result<(), Response> {
    system::ensure_administrator(user.actor()).map_err(|e| failure(&e))
}

pub(super) fn cursor_request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

/// The address of the next page of a list: `base` with the filters and the cursor.
pub(super) fn next_url(base: &str, filters: &[(&str, &str)], cursor: Option<Cursor>) -> Option<String> {
    let cursor = cursor?;
    let mut query: Vec<(&str, &str)> = filters.to_vec();
    query.push(("cursor", cursor.as_str()));
    Some(format!("{base}?{}", serde_urlencoded::to_string(query).ok()?))
}

/// `1.5 MB` of a number of bytes.
pub(super) fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(super) fn time_text(time: cove_core::Timestamp) -> String {
    i18n::datetime(time.as_unix_millis().div_euclid(1000))
}

/// What the lists report after a batch action.
#[derive(Default, Deserialize)]
struct Notice {
    #[serde(default)]
    saved: String,
    #[serde(default)]
    done: u32,
    #[serde(default)]
    failed: u32,
}

async fn shell(ctx: &Ctx, user: &SignedInUser, path: &str) -> Shell {
    Shell::new(ctx, user.viewer(), path, "admin").await
}

fn message(error: &Error) -> String {
    i18n::error_message(i18n::current(), error)
}

fn pairs(body: &[u8]) -> Option<Vec<(String, String)>> {
    serde_urlencoded::from_bytes(body).ok()
}

fn first<'a>(pairs: &'a [(String, String)], key: &str) -> &'a str {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

// ---- The dashboard ---------------------------------------------------------------------------------------

struct Facts {
    version: &'static str,
    instance_name: String,
    started: String,
    uptime: String,
    users: u64,
    organizations: u64,
    repositories: u64,
    issues: u64,
    repositories_size: String,
    database_size: String,
    jobs_pending: u64,
    jobs_running: u64,
    jobs_dead: u64,
}

#[derive(Template)]
#[template(path = "pages/admin/dashboard.html")]
struct DashboardPage {
    shell: Shell,
    nav: &'static str,
    facts: Facts,
}

fn uptime_text(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    if days > 0 {
        format!("{days} d {hours} h {minutes} min")
    } else if hours > 0 {
        format!("{hours} h {minutes} min")
    } else {
        format!("{minutes} min {} s", secs % 60)
    }
}

async fn dashboard(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    let overview = match system::get_system_overview(&ctx, user.actor()).await {
        Ok(overview) => overview,
        Err(error) => return failure(&error),
    };
    render(&DashboardPage {
        shell: shell(&ctx, &user, "/-/admin").await,
        nav: "dashboard",
        facts: Facts {
            version: overview.version,
            instance_name: overview.instance_name,
            started: time_text(overview.started_at),
            uptime: uptime_text(overview.uptime_secs),
            users: overview.users,
            organizations: overview.organizations,
            repositories: overview.repositories,
            issues: overview.issues,
            repositories_size: size_text(overview.repositories_bytes),
            database_size: size_text(overview.database_bytes),
            jobs_pending: overview.jobs_pending,
            jobs_running: overview.jobs_running,
            jobs_dead: overview.jobs_dead,
        },
    })
}

// ---- Users -----------------------------------------------------------------------------------------------

struct UserRow {
    name: String,
    display_name: String,
    email: String,
    is_admin: bool,
    disabled: bool,
}

#[derive(Default, Deserialize)]
struct ListQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    cursor: String,
}

#[derive(Template)]
#[template(path = "pages/admin/users.html")]
struct UsersPage {
    shell: Shell,
    nav: &'static str,
    q: String,
    rows: Vec<UserRow>,
    next: Option<String>,
    done: u32,
    failed: u32,
    general_error: Option<String>,
}

async fn users_view(
    ctx: &Ctx,
    user: &SignedInUser,
    query: &ListQuery,
    notice: &Notice,
    error: Option<String>,
) -> Response {
    if let Err(response) = admin_only(user) {
        return response;
    }
    let page = users::list_users(
        ctx,
        user.actor(),
        UserQuery {
            name_prefix: (!query.q.trim().is_empty()).then(|| query.q.trim().to_owned()),
        },
        cursor_request(&query.cursor),
    )
    .await;
    let page = match page {
        Ok(page) => page,
        Err(error) => return failure(&error),
    };
    let rows = page
        .items
        .iter()
        .map(|u| UserRow {
            name: u.name.clone(),
            display_name: u.display_name.clone(),
            email: u.private.as_ref().map(|p| p.email.clone()).unwrap_or_default(),
            is_admin: u.private.as_ref().is_some_and(|p| p.is_admin),
            disabled: u.private.as_ref().is_some_and(|p| p.state == UserState::Disabled),
        })
        .collect();
    let mut response = render(&UsersPage {
        shell: shell(ctx, user, "/-/admin/users").await,
        nav: "users",
        q: query.q.clone(),
        rows,
        next: next_url("/-/admin/users", &[("q", &query.q)], page.next_cursor),
        done: notice.done,
        failed: notice.failed,
        general_error: error.clone(),
    });
    if error.is_some() {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn users_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Query(query): Query<ListQuery>,
    Query(notice): Query<Notice>,
) -> Response {
    users_view(&ctx, &user, &query, &notice, None).await
}

/// Runs `action` on every name of a batch and says how many worked.
async fn users_batch(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if let Err(response) = admin_only(&user) {
        return response;
    }
    let Some(form) = pairs(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let action = first(&form, "action").to_owned();
    let names: Vec<&str> = form
        .iter()
        .filter(|(k, v)| k == "name" && !v.is_empty())
        .map(|(_, v)| v.as_str())
        .collect();
    if !matches!(action.as_str(), "disable" | "enable" | "delete") {
        return users_view(
            &ctx,
            &user,
            &ListQuery::default(),
            &Notice::default(),
            Some(i18n::t("admin.batch_pick_action").into_owned()),
        )
        .await;
    }
    if names.is_empty() {
        return users_view(
            &ctx,
            &user,
            &ListQuery::default(),
            &Notice::default(),
            Some(i18n::t("admin.batch_pick_items").into_owned()),
        )
        .await;
    }
    if action == "delete" && first(&form, "confirm") != "1" {
        return users_view(
            &ctx,
            &user,
            &ListQuery::default(),
            &Notice::default(),
            Some(i18n::t("admin.batch_confirm_needed").into_owned()),
        )
        .await;
    }
    let (mut done, mut failed) = (0u32, 0u32);
    for name in names {
        let target = UserRef::Name(name.to_owned());
        let result = match action.as_str() {
            "disable" => users::disable_user(&ctx, user.actor(), target).await.map(|_| ()),
            "enable" => users::enable_user(&ctx, user.actor(), target).await.map(|_| ()),
            _ => {
                users::request_account_deletion(&ctx, user.actor(), RequestAccountDeletion::new(target, name))
                    .await
                    .map(|_| ())
            }
        };
        match result {
            Ok(()) => done += 1,
            Err(_) => failed += 1,
        }
    }
    Redirect::to(&format!("/-/admin/users?done={done}&failed={failed}")).into_response()
}

#[derive(Default)]
struct NewUserFields {
    name: String,
    email: String,
    display_name: String,
    is_admin: bool,
}

#[derive(Template)]
#[template(path = "pages/admin/user_new.html")]
struct NewUserPage {
    shell: Shell,
    nav: &'static str,
    fields: NewUserFields,
    errors: FormErrors,
}

async fn new_user_view(
    ctx: &Ctx,
    user: &SignedInUser,
    fields: NewUserFields,
    errors: FormErrors,
) -> Response {
    if let Err(response) = admin_only(user) {
        return response;
    }
    let refused = errors.any();
    let mut response = render(&NewUserPage {
        shell: shell(ctx, user, "/-/admin/users/new").await,
        nav: "users",
        fields,
        errors,
    });
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn new_user_page(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    new_user_view(&ctx, &user, NewUserFields::default(), FormErrors::default()).await
}

async fn create_user(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if let Err(response) = admin_only(&user) {
        return response;
    }
    let Some(form) = pairs(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let fields = NewUserFields {
        name: first(&form, "name").trim().to_owned(),
        email: first(&form, "email").trim().to_owned(),
        display_name: first(&form, "display_name").trim().to_owned(),
        is_admin: first(&form, "is_admin") == "1",
    };
    let password = first(&form, "password");
    let input = CreateUser {
        name: fields.name.clone(),
        email: fields.email.clone(),
        display_name: (!fields.display_name.is_empty()).then(|| fields.display_name.clone()),
        is_admin: fields.is_admin,
        password: (!password.is_empty()).then(|| Password::new(password)),
    };
    match users::create_user(&ctx, user.actor(), input).await {
        Ok(created) => {
            Redirect::to(&format!("/-/admin/users/{}?saved=created", created.name)).into_response()
        }
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            new_user_view(&ctx, &user, fields, errors).await
        }
    }
}

#[derive(Template)]
#[template(path = "pages/admin/user.html")]
struct UserPage {
    shell: Shell,
    nav: &'static str,
    name: String,
    display_name: String,
    email: String,
    is_admin: bool,
    disabled: bool,
    created: String,
    deletion_due: Option<String>,
    saved: bool,
    errors: FormErrors,
}

async fn user_view(
    ctx: &Ctx,
    user: &SignedInUser,
    name: &str,
    saved: bool,
    errors: FormErrors,
    form: Option<(String, String, bool)>,
) -> Response {
    if let Err(response) = admin_only(user) {
        return response;
    }
    let target = match users::get_user(ctx, user.actor(), UserRef::Name(name.to_owned())).await {
        Ok(target) => target,
        Err(error) => return failure(&error),
    };
    let Some(private) = target.private.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let due = users::account_deletion_status(ctx, user.actor(), UserRef::Id(target.id))
        .await
        .ok()
        .flatten();
    let (display_name, email, is_admin) =
        form.unwrap_or((target.display_name.clone(), private.email, private.is_admin));
    let refused = errors.any();
    let mut response = render(&UserPage {
        shell: shell(ctx, user, &format!("/-/admin/users/{name}")).await,
        nav: "users",
        name: target.name,
        display_name,
        email,
        is_admin,
        disabled: private.state == UserState::Disabled,
        created: time_text(target.created_at),
        deletion_due: due.map(time_text),
        saved,
        errors,
    });
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn user_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    Query(notice): Query<Notice>,
) -> Response {
    user_view(
        &ctx,
        &user,
        &name,
        !notice.saved.is_empty(),
        FormErrors::default(),
        None,
    )
    .await
}

async fn update_user(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if let Err(response) = admin_only(&user) {
        return response;
    }
    let Some(form) = pairs(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let display_name = first(&form, "display_name").trim().to_owned();
    let email = first(&form, "email").trim().to_owned();
    let is_admin = first(&form, "is_admin") == "1";
    let result = users::update_user(
        &ctx,
        user.actor(),
        UpdateUser {
            user: UserRef::Name(name.clone()),
            display_name: Some(display_name.clone()),
            email: Some(email.clone()),
            is_admin: Some(is_admin),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("/-/admin/users/{name}?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "email");
            user_view(
                &ctx,
                &user,
                &name,
                false,
                errors,
                Some((display_name, email, is_admin)),
            )
            .await
        }
    }
}

/// A one-click action on one user; a refusal is shown on the user's page.
async fn user_action(ctx: &Ctx, user: &SignedInUser, name: &str, action: &str) -> Response {
    if let Err(response) = admin_only(user) {
        return response;
    }
    let target = UserRef::Name(name.to_owned());
    let result = match action {
        "disable" => users::disable_user(ctx, user.actor(), target).await.map(|_| ()),
        "enable" => users::enable_user(ctx, user.actor(), target).await.map(|_| ()),
        "cancel" => users::cancel_account_deletion(ctx, user.actor(), target).await,
        _ => users::request_account_deletion(ctx, user.actor(), RequestAccountDeletion::new(target, name))
            .await
            .map(|_| ()),
    };
    match result {
        Ok(()) => Redirect::to(&format!("/-/admin/users/{name}?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error),
        Err(error) => {
            let mut errors = FormErrors::default();
            errors.general = Some(message(&error));
            user_view(ctx, user, name, false, errors, None).await
        }
    }
}

async fn disable_user(State(ctx): State<Ctx>, user: SignedInUser, Path(name): Path<String>) -> Response {
    user_action(&ctx, &user, &name, "disable").await
}

async fn enable_user(State(ctx): State<Ctx>, user: SignedInUser, Path(name): Path<String>) -> Response {
    user_action(&ctx, &user, &name, "enable").await
}

async fn delete_user(State(ctx): State<Ctx>, user: SignedInUser, Path(name): Path<String>) -> Response {
    user_action(&ctx, &user, &name, "delete").await
}

async fn cancel_deletion(State(ctx): State<Ctx>, user: SignedInUser, Path(name): Path<String>) -> Response {
    user_action(&ctx, &user, &name, "cancel").await
}

// ---- Organizations ---------------------------------------------------------------------------------------

struct OrgRow {
    name: String,
    display_name: String,
    visibility: &'static str,
    owners: Vec<String>,
    created: String,
}

#[derive(Template)]
#[template(path = "pages/admin/orgs.html")]
struct OrgsPage {
    shell: Shell,
    nav: &'static str,
    q: String,
    rows: Vec<OrgRow>,
    next: Option<String>,
}

async fn orgs_page(State(ctx): State<Ctx>, user: SignedInUser, Query(query): Query<ListQuery>) -> Response {
    if let Err(response) = admin_only(&user) {
        return response;
    }
    let page = orgs::list_organizations(
        &ctx,
        user.actor(),
        OrganizationQuery {
            name_prefix: (!query.q.trim().is_empty()).then(|| query.q.trim().to_owned()),
            mine: false,
        },
        cursor_request(&query.cursor),
    )
    .await;
    let page = match page {
        Ok(page) => page,
        Err(error) => return failure(&error),
    };
    let mut rows = Vec::new();
    for org in &page.items {
        rows.push(OrgRow {
            name: org.name.clone(),
            display_name: org.display_name.clone(),
            visibility: match org.visibility {
                orgs::OrgVisibility::Public => "public",
                orgs::OrgVisibility::Limited => "limited",
                orgs::OrgVisibility::Private => "private",
            },
            owners: owners_of(&ctx, &user, &org.name).await,
            created: time_text(org.created_at),
        });
    }
    render(&OrgsPage {
        shell: shell(&ctx, &user, "/-/admin/orgs").await,
        nav: "orgs",
        next: next_url("/-/admin/orgs", &[("q", &query.q)], page.next_cursor),
        q: query.q,
        rows,
    })
}

/// The names of the members of the organization's owners team.
async fn owners_of(ctx: &Ctx, user: &SignedInUser, org: &str) -> Vec<String> {
    let teams = teams::list_teams(
        ctx,
        user.actor(),
        TeamQuery {
            org: orgs::OrgRef::Name(org.to_owned()),
            mine: false,
        },
        PageRequest::first().with_limit(100),
    )
    .await;
    let Some(owners) = teams
        .ok()
        .and_then(|p| p.items.into_iter().find(|t| t.is_owners_team))
    else {
        return Vec::new();
    };
    teams::list_team_members(
        ctx,
        user.actor(),
        TeamRef::Id(owners.id),
        PageRequest::first().with_limit(100),
    )
    .await
    .map(|p| p.items.into_iter().map(|m| m.name).collect())
    .unwrap_or_default()
}

// ---- Repositories ----------------------------------------------------------------------------------------

struct RepoRow {
    id: i64,
    full_name: String,
    owner: String,
    visibility: &'static str,
    size: String,
    limit: String,
    archived: bool,
}

#[derive(Template)]
#[template(path = "pages/admin/repos.html")]
struct ReposPage {
    shell: Shell,
    nav: &'static str,
    q: String,
    owner: String,
    rows: Vec<RepoRow>,
    next: Option<String>,
    done: u32,
    failed: u32,
    general_error: Option<String>,
}

fn visibility_name(visibility: repos::Visibility) -> &'static str {
    match visibility {
        repos::Visibility::Public => "public",
        repos::Visibility::Internal => "internal",
        repos::Visibility::Private => "private",
    }
}

async fn repos_view(
    ctx: &Ctx,
    user: &SignedInUser,
    query: &ListQuery,
    notice: &Notice,
    error: Option<String>,
) -> Response {
    if let Err(response) = admin_only(user) {
        return response;
    }
    let page = repos::list_repositories(
        ctx,
        user.actor(),
        RepositoryQuery {
            owner: (!query.owner.trim().is_empty()).then(|| query.owner.trim().to_owned()),
            visibility: None,
            name_prefix: (!query.q.trim().is_empty()).then(|| query.q.trim().to_owned()),
        },
        cursor_request(&query.cursor),
    )
    .await;
    let page = match page {
        Ok(page) => page,
        Err(error) => return failure(&error),
    };
    let mut rows = Vec::new();
    for repo in &page.items {
        let limit = repos::get_repository_features(ctx, user.actor(), RepoRef::Id(repo.id))
            .await
            .map(|f| f.size_limit_mb)
            .unwrap_or(0);
        rows.push(RepoRow {
            id: repo.id.get(),
            full_name: repo.full_name.clone(),
            owner: repo.owner.name.clone(),
            visibility: visibility_name(repo.visibility),
            size: size_text(repo.git_size),
            limit: if limit == 0 {
                String::new()
            } else {
                format!("{limit} MB")
            },
            archived: repo.archived,
        });
    }
    let mut response = render(&ReposPage {
        shell: shell(ctx, user, "/-/admin/repos").await,
        nav: "repos",
        q: query.q.clone(),
        owner: query.owner.clone(),
        rows,
        next: next_url(
            "/-/admin/repos",
            &[("q", &query.q), ("owner", &query.owner)],
            page.next_cursor,
        ),
        done: notice.done,
        failed: notice.failed,
        general_error: error.clone(),
    });
    if error.is_some() {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn repos_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Query(query): Query<ListQuery>,
    Query(notice): Query<Notice>,
) -> Response {
    repos_view(&ctx, &user, &query, &notice, None).await
}

async fn repos_batch(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if let Err(response) = admin_only(&user) {
        return response;
    }
    let Some(form) = pairs(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let ids: Vec<i64> = form
        .iter()
        .filter(|(k, _)| k == "id")
        .filter_map(|(_, v)| v.parse().ok())
        .collect();
    let refuse = |key: &str| {
        let text = i18n::t(key).into_owned();
        let (ctx, user) = (ctx.clone(), &user);
        async move { repos_view(&ctx, user, &ListQuery::default(), &Notice::default(), Some(text)).await }
    };
    if first(&form, "action") != "delete" {
        return refuse("admin.batch_pick_action").await;
    }
    if ids.is_empty() {
        return refuse("admin.batch_pick_items").await;
    }
    if first(&form, "confirm") != "1" {
        return refuse("admin.batch_confirm_needed").await;
    }
    let (mut done, mut failed) = (0u32, 0u32);
    for id in ids {
        match repos::delete_repository(&ctx, user.actor(), RepoRef::Id(RepoId::new(id))).await {
            Ok(()) => done += 1,
            Err(_) => failed += 1,
        }
    }
    Redirect::to(&format!("/-/admin/repos?done={done}&failed={failed}")).into_response()
}

#[derive(Template)]
#[template(path = "pages/admin/repo.html")]
struct RepoPage {
    shell: Shell,
    nav: &'static str,
    id: i64,
    full_name: String,
    owner: String,
    visibility: &'static str,
    size: String,
    size_limit_mb: u64,
    saved: bool,
    errors: FormErrors,
}

async fn repo_view(
    ctx: &Ctx,
    user: &SignedInUser,
    id: i64,
    saved: bool,
    errors: FormErrors,
    limit: Option<String>,
) -> Response {
    if let Err(response) = admin_only(user) {
        return response;
    }
    let reference = RepoRef::Id(RepoId::new(id));
    let repo = match repos::get_repository(ctx, user.actor(), reference.clone()).await {
        Ok(repo) => repo,
        Err(error) => return failure(&error),
    };
    let features = match repos::get_repository_features(ctx, user.actor(), reference).await {
        Ok(features) => features,
        Err(error) => return failure(&error),
    };
    let refused = errors.any();
    let size_limit = limit
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(features.size_limit_mb);
    let mut response = render(&RepoPage {
        shell: shell(ctx, user, &format!("/-/admin/repos/{id}")).await,
        nav: "repos",
        id,
        full_name: repo.full_name,
        owner: repo.owner.name,
        visibility: visibility_name(repo.visibility),
        size: size_text(repo.git_size),
        size_limit_mb: size_limit,
        saved,
        errors,
    });
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn repo_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    Query(notice): Query<Notice>,
) -> Response {
    repo_view(
        &ctx,
        &user,
        id,
        !notice.saved.is_empty(),
        FormErrors::default(),
        None,
    )
    .await
}

async fn update_repo(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if let Err(response) = admin_only(&user) {
        return response;
    }
    let Some(form) = pairs(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let text = first(&form, "size_limit_mb").trim().to_owned();
    let Ok(limit) = (if text.is_empty() {
        Ok(0)
    } else {
        text.parse::<u64>()
    }) else {
        let errors = FormErrors::from_error(
            i18n::current(),
            &Error::invalid("size_limit_mb", cove_core::codes::INVALID),
            "size_limit_mb",
        );
        return repo_view(&ctx, &user, id, false, errors, Some(text)).await;
    };
    let result = repos::update_repository_features(
        &ctx,
        user.actor(),
        RepoRef::Id(RepoId::new(id)),
        UpdateRepositoryFeatures {
            size_limit_mb: Some(limit),
            ..Default::default()
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("/-/admin/repos/{id}?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "size_limit_mb");
            repo_view(&ctx, &user, id, false, errors, Some(text)).await
        }
    }
}

async fn delete_repo(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    if let Err(response) = admin_only(&user) {
        return response;
    }
    match repos::delete_repository(&ctx, user.actor(), RepoRef::Id(RepoId::new(id))).await {
        Ok(()) => Redirect::to("/-/admin/repos?done=1&failed=0").into_response(),
        Err(error) => failure(&error),
    }
}
