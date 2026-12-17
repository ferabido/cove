//! Generating a repository from a template (E17.10): the form `/{owner}/{repo}/generate`. The header of a
//! template repository carries the button; `templates::generate_from_template` decides and expands.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::repos::{RepoRef, Visibility};
use cove_core::templates::{self, GenerateFromTemplate};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error};

use super::form::{Fields, MAX_BODY_BYTES};
use super::repo_forks::{OwnerOption, owners};
use super::repo_header::{self, FormErrors, RepoHeader, failure, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/generate", get(form).post(generate))
}

#[derive(Template)]
#[template(path = "pages/repos/generate.html")]
struct GeneratePage {
    shell: Shell,
    repo: RepoHeader,
    errors: FormErrors,
    owners: Vec<OwnerOption>,
    name: String,
    description: String,
    visibility: &'static str,
    git_content: bool,
    topics: bool,
}

struct Kept {
    owner: String,
    name: String,
    description: String,
    visibility: String,
    git_content: bool,
    topics: bool,
}

async fn page(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    errors: FormErrors,
    keep: Kept,
) -> Response {
    let path = format!("/{owner}/{name}/generate");
    let header = match repo_header::load(ctx, user.viewer(), owner, name, "code", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.is_template {
        return StatusCode::NOT_FOUND.into_response();
    }
    let refused = errors.any();
    let visibility = match keep.visibility.as_str() {
        "public" => "public",
        "internal" => "internal",
        _ => "private",
    };
    unprocessable(
        render(&GeneratePage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            errors,
            owners: owners(ctx, user, &keep.owner).await,
            name: keep.name,
            description: keep.description,
            visibility,
            git_content: keep.git_content,
            topics: keep.topics,
        }),
        refused,
    )
}

async fn form(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    let keep = Kept {
        owner: String::new(),
        name: String::new(),
        description: String::new(),
        visibility: "private".into(),
        git_content: true,
        topics: false,
    };
    page(&ctx, &user, (&owner, &name), FormErrors::default(), keep).await
}

async fn generate(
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
    let keep = Kept {
        owner: fields.get("owner").to_owned(),
        name: fields.get("name").trim().to_owned(),
        description: fields.get("description").to_owned(),
        visibility: fields.get("visibility").to_owned(),
        git_content: !fields.get("git_content").is_empty(),
        topics: !fields.get("topics").is_empty(),
    };
    let input = GenerateFromTemplate {
        template: RepoRef::name(&owner, &name),
        owner: (!keep.owner.is_empty()).then(|| UserRef::Name(keep.owner.clone())),
        name: keep.name.clone(),
        description: Some(keep.description.clone()).filter(|d| !d.trim().is_empty()),
        visibility: Some(match keep.visibility.as_str() {
            "public" => Visibility::Public,
            "internal" => Visibility::Internal,
            _ => Visibility::Private,
        }),
        git_content: keep.git_content,
        topics: keep.topics,
    };
    match templates::generate_from_template(&ctx, user.actor(), input).await {
        Ok(made) => Redirect::to(&format!("/{}/{}", made.owner.name, made.name)).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => {
            failure(&error, &format!("/{owner}/{name}/generate"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            page(&ctx, &user, (&owner, &name), errors, keep).await
        }
    }
}
