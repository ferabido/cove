//! Runners, secrets and variables of an owner (E22.18): `/user/settings/actions` for the signed-in user and
//! `/org/{org}/settings/actions` for an organization, the pages Gitea has under `/user/settings/actions/...`
//! and `/org/{org}/settings/actions/...`. One page shows all three (the shared partial of the repository
//! and administration pages); the paths `.../secrets`, `.../variables` and `.../runners` show the same page
//! and take the forms (`POST .../secrets`, `.../secrets/delete`, `.../variables`, `.../variables/delete`,
//! `.../runners/token`, `.../runners/{id}/{enable|disable|delete}`). They call `cove_core::actions::{secrets,
//! runners}` and hold no rules; the services decide who may manage the scope.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::actions::admin::{self, ScopeRef};
use cove_core::actions::{RunnerScope, runners, secrets};
use cove_core::{Ctx, Error};

use super::actions_admin::{ScopeView, parse, runner_command, scope_view};
use super::orgs::{OrgHeader, owner_header};
use super::repo_header::failure;
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/user/settings/actions", get(user_page))
        .route(
            "/user/settings/actions/{*rest}",
            get(user_page_at).post(user_post),
        )
        .route("/org/{org}/settings/actions", get(org_page))
        .route(
            "/org/{org}/settings/actions/{*rest}",
            get(org_page_at).post(org_post),
        )
}

#[derive(Default, serde::Deserialize)]
struct SavedQuery {
    #[serde(default)]
    saved: String,
}

/// What a form of the page asks for.
enum Command {
    SetSecret { name: String, value: String },
    DeleteSecret(String),
    SetVariable { name: String, value: String },
    DeleteVariable(String),
    ResetToken,
    Runner { id: i64, what: String },
}

/// Reads the path below `.../actions` and the form into a command; `None` for a path that is none.
fn command(rest: &str, body: &Bytes) -> Option<Command> {
    let fields = parse(body)?;
    let parts: Vec<&str> = rest.trim_matches('/').split('/').collect();
    Some(match parts.as_slice() {
        ["secrets"] => Command::SetSecret {
            name: fields.get("name").to_owned(),
            value: fields.raw("value").to_owned(),
        },
        ["secrets", "delete"] => Command::DeleteSecret(fields.get("name").to_owned()),
        ["variables"] => Command::SetVariable {
            name: fields.get("name").to_owned(),
            value: fields.raw("value").to_owned(),
        },
        ["variables", "delete"] => Command::DeleteVariable(fields.get("name").to_owned()),
        ["runners", "token"] => Command::ResetToken,
        ["runners", id, what] => Command::Runner {
            id: id.parse().ok()?,
            what: (*what).to_owned(),
        },
        _ => return None,
    })
}

async fn run(
    ctx: &Ctx,
    user: &SignedInUser,
    scope: RunnerScope,
    command: Command,
) -> Result<Option<String>, Error> {
    let actor = user.actor();
    match command {
        Command::SetSecret { name, value } => secrets::set_secret(ctx, actor, scope, &name, &value, "")
            .await
            .map(|_| None),
        Command::DeleteSecret(name) => secrets::delete_secret(ctx, actor, scope, &name)
            .await
            .map(|()| None),
        Command::SetVariable { name, value } => secrets::set_variable(ctx, actor, scope, &name, &value, "")
            .await
            .map(|_| None),
        Command::DeleteVariable(name) => secrets::delete_variable(ctx, actor, scope, &name)
            .await
            .map(|()| None),
        Command::ResetToken => runners::reset_registration_token(ctx, actor, scope)
            .await
            .map(|t| Some(t.value)),
        Command::Runner { id, what } => runner_command(ctx, user, scope, id, &what).await,
    }
}

// ---- the user ----

#[derive(Template)]
#[template(path = "pages/settings/actions.html")]
struct UserPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    scope: ScopeView,
}

const USER_BASE: &str = "/user/settings/actions";

async fn user_view(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    error: Option<String>,
    new_token: Option<String>,
) -> Response {
    let scope = RunnerScope::Owner { owner: user.id() };
    let scope = match scope_view(ctx, user, scope, USER_BASE.to_owned(), new_token).await {
        Ok(scope) => scope,
        Err(error) => return failure(&error, USER_BASE),
    };
    let refused = error.is_some();
    let mut response = render(&UserPage {
        shell: Shell::new(ctx, user.viewer(), USER_BASE, "settings").await,
        saved,
        general_error: error,
        section: "actions",
        scope,
    });
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn user_page(State(ctx): State<Ctx>, user: SignedInUser, Query(query): Query<SavedQuery>) -> Response {
    user_view(&ctx, &user, !query.saved.is_empty(), None, None).await
}

async fn user_page_at(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(rest): Path<String>,
    Query(query): Query<SavedQuery>,
) -> Response {
    if !matches!(rest.trim_matches('/'), "secrets" | "variables" | "runners") {
        return StatusCode::NOT_FOUND.into_response();
    }
    user_view(&ctx, &user, !query.saved.is_empty(), None, None).await
}

async fn user_post(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(rest): Path<String>,
    body: Bytes,
) -> Response {
    let Some(command) = command(&rest, &body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let scope = RunnerScope::Owner { owner: user.id() };
    match run(&ctx, &user, scope, command).await {
        Ok(None) => Redirect::to(&format!("{USER_BASE}?saved=1")).into_response(),
        Ok(Some(token)) => user_view(&ctx, &user, true, None, Some(token)).await,
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => {
            failure(&error, USER_BASE)
        }
        Err(error) => {
            let text = i18n::error_message(i18n::current(), &error);
            user_view(&ctx, &user, false, Some(text), None).await
        }
    }
}

// ---- an organization ----

#[derive(Template)]
#[template(path = "pages/orgs/actions.html")]
struct OrgPage {
    shell: Shell,
    org: OrgHeader,
    saved: bool,
    general_error: Option<String>,
    scope: ScopeView,
}

async fn org_view(
    ctx: &Ctx,
    user: &SignedInUser,
    name: &str,
    saved: bool,
    error: Option<String>,
    new_token: Option<String>,
) -> Response {
    let base = format!("/org/{name}/settings/actions");
    let (header, org) = match owner_header(ctx, user.viewer(), name, "settings", &base).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let scope = match admin::resolve_scope(ctx, user.actor(), ScopeRef::Owner(org.name.clone())).await {
        Ok(scope) => scope,
        Err(error) => return failure(&error, &base),
    };
    let scope = match scope_view(
        ctx,
        user,
        scope,
        format!("/org/{}/settings/actions", org.name),
        new_token,
    )
    .await
    {
        Ok(scope) => scope,
        Err(error) => return failure(&error, &base),
    };
    let refused = error.is_some();
    let mut response = render(&OrgPage {
        shell: Shell::new(ctx, user.viewer(), &base, "").await,
        org: header,
        saved,
        general_error: error,
        scope,
    });
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn org_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    Query(query): Query<SavedQuery>,
) -> Response {
    org_view(&ctx, &user, &name, !query.saved.is_empty(), None, None).await
}

async fn org_page_at(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, rest)): Path<(String, String)>,
    Query(query): Query<SavedQuery>,
) -> Response {
    if !matches!(rest.trim_matches('/'), "secrets" | "variables" | "runners") {
        return StatusCode::NOT_FOUND.into_response();
    }
    org_view(&ctx, &user, &name, !query.saved.is_empty(), None, None).await
}

async fn org_post(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, rest)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let base = format!("/org/{name}/settings/actions");
    let Some(command) = command(&rest, &body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let scope = match admin::resolve_scope(&ctx, user.actor(), ScopeRef::Owner(name.clone())).await {
        Ok(scope) => scope,
        Err(error) => return failure(&error, &base),
    };
    match run(&ctx, &user, scope, command).await {
        Ok(None) => Redirect::to(&format!("{base}?saved=1")).into_response(),
        Ok(Some(token)) => org_view(&ctx, &user, &name, true, None, Some(token)).await,
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error, &base),
        Err(error) => {
            let text = i18n::error_message(i18n::current(), &error);
            org_view(&ctx, &user, &name, false, Some(text), None).await
        }
    }
}
