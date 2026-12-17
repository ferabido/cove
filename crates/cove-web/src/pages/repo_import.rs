//! The import form `/repo/import` (E18.1): a new repository from the branches and tags of a remote repository
//! over http(s), optionally kept up to date as a pull mirror. The transfer runs inside the request; a visitor
//! who closes the page cancels it. Field errors come from the service's codes.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::mirrors::RemoteCredentials;
use cove_core::repos::{ImportRepository, Visibility, import_repository};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error, codes};

use super::form::{Fields, MAX_BODY_BYTES};
use super::repo_header::FormErrors;
use super::repo_new::{OwnerOption, owners};
use super::shell::Shell;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/repo/import", get(page).post(submit))
}

#[derive(Template)]
#[template(path = "pages/repos/import.html")]
struct ImportPage {
    shell: Shell,
    owners: Vec<OwnerOption>,
    selected_owner: String,
    url: String,
    username: String,
    name: String,
    description: String,
    visibility: &'static str,
    mirror: bool,
    errors: FormErrors,
}

async fn page(State(ctx): State<Ctx>, user: SignedInUser, OriginalUri(uri): OriginalUri) -> Response {
    let shell = Shell::new(
        &ctx,
        user.viewer(),
        uri.path_and_query().map_or("/repo/import", |p| p.as_str()),
        "",
    )
    .await
    .narrow();
    let own = shell.user.as_ref().map(|u| u.name.clone()).unwrap_or_default();
    render(&ImportPage {
        owners: owners(&ctx, &user, &own).await,
        selected_owner: own,
        shell,
        url: String::new(),
        username: String::new(),
        name: String::new(),
        description: String::new(),
        visibility: "private",
        mirror: false,
        errors: FormErrors::default(),
    })
}

async fn submit(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let fields = match (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(&body))
        .flatten()
    {
        Some(fields) => fields,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };
    let visibility = match fields.get("visibility") {
        "public" => Visibility::Public,
        "internal" => Visibility::Internal,
        _ => Visibility::Private,
    };
    let (owner, url, username, name, description) = (
        fields.get("owner").to_owned(),
        fields.get("url").to_owned(),
        fields.get("username").to_owned(),
        fields.get("name").to_owned(),
        fields.raw("description").to_owned(),
    );
    let password = fields.raw("password").to_owned();
    let mirror = fields.on("mirror");
    let input = ImportRepository {
        owner: (!owner.is_empty()).then(|| UserRef::Name(owner.clone())),
        name: name.clone(),
        url: url.clone(),
        credentials: (!password.is_empty() || !username.is_empty()).then(|| RemoteCredentials {
            username: username.clone(),
            password,
        }),
        description: Some(description.clone()).filter(|d| !d.trim().is_empty()),
        visibility,
        mirror,
        mirror_interval_seconds: None,
    };
    let locale = crate::i18n::current();
    match import_repository(&ctx, user.actor(), input).await {
        Ok(repo) => Redirect::to(&format!("/{}", repo.full_name)).into_response(),
        Err(error) => {
            let errors = match &error {
                Error::Conflict { code } if *code == codes::NAME_TAKEN => {
                    FormErrors::from_error(locale, &error, "name")
                }
                Error::Conflict { code } if code.starts_with("remote_") => {
                    FormErrors::from_error(locale, &error, "url")
                }
                other => FormErrors::from_error(locale, other, "name"),
            };
            let shell = Shell::new(&ctx, user.viewer(), "/repo/import", "").await.narrow();
            let own = shell.user.as_ref().map(|u| u.name.clone()).unwrap_or_default();
            let mut response = render(&ImportPage {
                owners: owners(&ctx, &user, &own).await,
                selected_owner: if owner.is_empty() { own } else { owner },
                shell,
                url,
                username,
                name,
                description,
                visibility: match visibility {
                    Visibility::Public => "public",
                    Visibility::Internal => "internal",
                    Visibility::Private => "private",
                },
                mirror,
                errors,
            });
            *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            response
        }
    }
}
