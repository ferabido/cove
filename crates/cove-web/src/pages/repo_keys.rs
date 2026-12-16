//! The deploy keys of a repository (E05.20): `/{owner}/{repo}/settings/keys` lists them, adds one (read-only
//! unless asked otherwise) and removes one. The services (`cove_core::ssh_keys`) decide.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::SshKeyId;
use cove_core::repos::RepoRef;
use cove_core::ssh_keys::{self, AddDeployKey, DeployKeyInfo};
use cove_core::{Ctx, Error};

use super::form::{Fields, ListQuery, MAX_BODY_BYTES, next_link, page_request};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/settings/keys", get(show).post(add))
        .route("/{owner}/{repo}/settings/keys/{id}/delete", post(delete))
}

struct Row {
    id: i64,
    title: String,
    fingerprint: String,
    key_type: String,
    read_only: bool,
    last_used: Option<i64>,
}

fn row(key: &DeployKeyInfo) -> Row {
    Row {
        id: key.id.get(),
        title: key.title.clone(),
        fingerprint: key.fingerprint.clone(),
        key_type: key.key_type.clone(),
        read_only: key.read_only,
        last_used: key.last_used_at.map(|at| at.as_unix_millis() / 1000),
    }
}

#[derive(Template)]
#[template(path = "pages/repo_settings/keys.html")]
struct KeysPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    rows: Vec<Row>,
    next_url: Option<String>,
    key_text: String,
    title: String,
    write: bool,
}

async fn page(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    saved: bool,
    cursor: &str,
    errors: FormErrors,
    keep: (String, String, bool),
) -> Response {
    let path = format!("/{owner}/{name}/settings/keys");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let list =
        match ssh_keys::list_deploy_keys(ctx, user.actor(), header.repo_ref(), page_request(cursor)).await {
            Ok(list) => list,
            Err(error) => return failure(&error, &path),
        };
    let refused = errors.any();
    unprocessable(
        render(&KeysPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "keys",
            saved,
            errors,
            rows: list.items.iter().map(row).collect(),
            next_url: next_link(&path, list.next_cursor),
            key_text: keep.0,
            title: keep.1,
            write: keep.2,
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
        Default::default(),
    )
    .await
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
    let (key, title, write) = (
        fields.get("key").to_owned(),
        fields.get("title").to_owned(),
        fields.on("write"),
    );
    let input = AddDeployKey {
        repo: RepoRef::name(&owner, &name),
        title: (!title.is_empty()).then(|| title.clone()),
        key: key.clone(),
        write,
    };
    match ssh_keys::add_deploy_key(&ctx, user.actor(), input).await {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/keys?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => {
            failure(&error, &format!("/{owner}/{name}/settings/keys"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "key");
            page(
                &ctx,
                &user,
                (&owner, &name),
                false,
                "",
                errors,
                (key, title, write),
            )
            .await
        }
    }
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    match ssh_keys::delete_deploy_key(
        &ctx,
        user.actor(),
        RepoRef::name(&owner, &name),
        SshKeyId::new(id),
    )
    .await
    {
        Ok(()) => Redirect::to(&format!("/{owner}/{name}/settings/keys?saved=1")).into_response(),
        Err(error) => failure(&error, &format!("/{owner}/{name}/settings/keys")),
    }
}
