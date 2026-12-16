//! The collaborators of a repository (E05.20): `/{owner}/{repo}/settings/collaborators`. Whoever administers
//! the repository adds users with a role, changes roles and removes them; the services decide.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::collaborators::{
    self, AddCollaborator, Collaborator, RemoveCollaborator, Role, SetCollaboratorRole,
};
use cove_core::repos::RepoRef;
use cove_core::users::UserRef;
use cove_core::{Ctx, Error};

use super::form::{Fields, ListQuery, MAX_BODY_BYTES, next_link, page_request};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/settings/collaborators", get(show).post(add))
        .route(
            "/{owner}/{repo}/settings/collaborators/{user}/role",
            post(set_role),
        )
        .route(
            "/{owner}/{repo}/settings/collaborators/{user}/remove",
            post(remove),
        )
}

struct Row {
    name: String,
    display_name: String,
    role: &'static str,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/collaborators.html")]
struct CollaboratorsPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    rows: Vec<Row>,
    next_url: Option<String>,
    new_user: String,
    new_role: &'static str,
}

fn role_value(role: Role) -> &'static str {
    match role {
        Role::Read => "read",
        Role::Write => "write",
        Role::Admin => "admin",
    }
}

fn parse_role(text: &str) -> Option<Role> {
    match text {
        "read" => Some(Role::Read),
        "write" => Some(Role::Write),
        "admin" => Some(Role::Admin),
        _ => None,
    }
}

fn row(item: &Collaborator) -> Row {
    Row {
        name: item.user.name.clone(),
        display_name: item.user.display_name.clone(),
        role: role_value(item.role),
    }
}

async fn page(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    saved: bool,
    cursor: &str,
    errors: FormErrors,
    keep: (String, &'static str),
) -> Response {
    let path = format!("/{owner}/{name}/settings/collaborators");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let list =
        match collaborators::list_collaborators(ctx, user.actor(), header.repo_ref(), page_request(cursor))
            .await
        {
            Ok(list) => list,
            Err(error) => return failure(&error, &path),
        };
    let refused = errors.any();
    unprocessable(
        render(&CollaboratorsPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "collaborators",
            saved,
            errors,
            rows: list.items.iter().map(row).collect(),
            next_url: next_link(&path, list.next_cursor),
            new_user: keep.0,
            new_role: keep.1,
        }),
        refused,
    )
}

async fn show(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Response {
    page(
        &ctx,
        &user,
        (&owner, &name),
        !query.saved.is_empty(),
        &query.cursor,
        FormErrors::default(),
        (String::new(), "write"),
    )
    .await
}

fn done(owner: &str, name: &str) -> Response {
    Redirect::to(&format!("/{owner}/{name}/settings/collaborators?saved=1")).into_response()
}

async fn refused(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    error: &Error,
    keep: (String, &'static str),
) -> Response {
    if matches!(error, Error::NotFound | Error::Forbidden | Error::Unauthenticated) {
        return failure(error, &format!("/{owner}/{name}/settings/collaborators"));
    }
    let errors = FormErrors::from_error(i18n::current(), error, "user");
    page(ctx, user, (owner, name), false, "", errors, keep).await
}

async fn add(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let fields = match (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(&body))
        .flatten()
    {
        Some(fields) => fields,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };
    let Some(role) = parse_role(fields.get("role")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let new_user = fields.get("user").to_owned();
    let input = AddCollaborator {
        repo: RepoRef::name(&owner, &name),
        user: UserRef::Name(new_user.clone()),
        role,
    };
    match collaborators::add_collaborator(&ctx, user.actor(), input).await {
        Ok(_) => done(&owner, &name),
        Err(error) => refused(&ctx, &user, (&owner, &name), &error, (new_user, role_value(role))).await,
    }
}

async fn set_role(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, target)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let fields = match (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(&body))
        .flatten()
    {
        Some(fields) => fields,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };
    let Some(role) = parse_role(fields.get("role")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let input = SetCollaboratorRole {
        repo: RepoRef::name(&owner, &name),
        user: UserRef::Name(target),
        role,
    };
    match collaborators::set_collaborator_role(&ctx, user.actor(), input).await {
        Ok(_) => done(&owner, &name),
        Err(error) => refused(&ctx, &user, (&owner, &name), &error, (String::new(), "write")).await,
    }
}

async fn remove(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, target)): Path<(String, String, String)>,
) -> Response {
    let input = RemoveCollaborator {
        repo: RepoRef::name(&owner, &name),
        user: UserRef::Name(target),
    };
    match collaborators::remove_collaborator(&ctx, user.actor(), input).await {
        Ok(()) => done(&owner, &name),
        Err(error) => refused(&ctx, &user, (&owner, &name), &error, (String::new(), "write")).await,
    }
}
