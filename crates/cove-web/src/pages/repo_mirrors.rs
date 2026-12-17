//! The mirrors of a repository (E18.2, E18.3): `/{owner}/{repo}/settings/mirrors` shows the pull mirror (when
//! the repository is one) and the push mirrors, changes them, asks for a synchronisation now and ends or
//! deletes them. The services (`cove_core::mirrors`) decide; a password or private key is never shown, a
//! failure text is shown as text of the remote.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::mirrors::{self, MirrorState, NewPushMirror, RemoteCredentials, UpdatePullMirror};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error};

use super::form::{Fields, ListQuery, MAX_BODY_BYTES};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/settings/mirrors", get(show))
        .route("/{owner}/{repo}/settings/mirrors/pull", post(update_pull))
        .route("/{owner}/{repo}/settings/mirrors/pull/sync", post(sync_pull))
        .route("/{owner}/{repo}/settings/mirrors/pull/detach", post(detach_pull))
        .route("/{owner}/{repo}/settings/mirrors/push", post(add_push))
        .route("/{owner}/{repo}/settings/mirrors/push/{id}/sync", post(sync_push))
        .route(
            "/{owner}/{repo}/settings/mirrors/push/{id}/delete",
            post(delete_push),
        )
}

struct PullRow {
    url: String,
    username: String,
    has_password: bool,
    interval: u64,
    enabled: bool,
    state: &'static str,
    last_synced: Option<i64>,
    last_error: String,
}

struct PushRow {
    id: i64,
    url: String,
    username: String,
    public_key: String,
    host_key: String,
    state: &'static str,
    last_synced: Option<i64>,
    last_error: String,
}

fn state(s: MirrorState) -> &'static str {
    match s {
        MirrorState::Ok => "ok",
        MirrorState::Failing => "failing",
        MirrorState::Paused => "paused",
    }
}

#[derive(Template)]
#[template(path = "pages/repo_settings/mirrors.html")]
struct MirrorsPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    pull: Option<PullRow>,
    pushes: Vec<PushRow>,
    queued: bool,
    /// The form the errors belong to: `pull` or `push`.
    form: &'static str,
    keep_url: String,
    keep_username: String,
    keep_interval: String,
}

async fn page(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    flags: (bool, bool),
    errors: FormErrors,
    keep: (&'static str, String, String, String),
) -> Response {
    let path = format!("/{owner}/{name}/settings/mirrors");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let repo_ref = header.repo_ref();
    let pull = match mirrors::get_pull_mirror(ctx, user.actor(), repo_ref.clone()).await {
        Ok(m) => Some(PullRow {
            url: m.remote_url,
            username: m.username,
            has_password: m.has_password,
            interval: m.interval_seconds,
            enabled: m.enabled,
            state: state(m.state),
            last_synced: m.last_synced_at.map(|t| t.as_unix_millis() / 1000),
            last_error: m.last_error,
        }),
        Err(Error::NotFound) => None,
        Err(error) => return failure(&error, &path),
    };
    let pushes = match mirrors::list_push_mirrors(ctx, user.actor(), repo_ref).await {
        Ok(list) => list
            .into_iter()
            .map(|m| PushRow {
                id: m.id,
                url: m.remote_url,
                username: m.username,
                public_key: m.public_key,
                host_key: m.host_key,
                state: state(m.state),
                last_synced: m.last_synced_at.map(|t| t.as_unix_millis() / 1000),
                last_error: m.last_error,
            })
            .collect(),
        Err(error) => return failure(&error, &path),
    };
    let refused = errors.any();
    unprocessable(
        render(&MirrorsPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "mirrors",
            saved: flags.0,
            errors,
            pull,
            pushes,
            queued: flags.1,
            form: keep.0,
            keep_url: keep.1,
            keep_username: keep.2,
            keep_interval: keep.3,
        }),
        refused,
    )
}

fn nothing() -> (&'static str, String, String, String) {
    ("", String::new(), String::new(), String::new())
}

async fn show(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Response {
    let queued = query.saved == "queued";
    page(
        &ctx,
        &user,
        (&owner, &name),
        (!query.saved.is_empty() && !queued, queued),
        FormErrors::default(),
        nothing(),
    )
    .await
}

fn fields_of(body: &Bytes) -> Option<Fields> {
    (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(body))
        .flatten()
}

fn back(owner: &str, name: &str, flag: &str) -> Response {
    Redirect::to(&format!("/{owner}/{name}/settings/mirrors?saved={flag}")).into_response()
}

async fn refused(
    ctx: &Ctx,
    user: &SignedInUser,
    at: (&str, &str),
    error: Error,
    keep: (&'static str, String, String, String),
) -> Response {
    let path = format!("/{}/{}/settings/mirrors", at.0, at.1);
    match error {
        Error::NotFound | Error::Forbidden | Error::Unauthenticated => failure(&error, &path),
        error => {
            let errors = FormErrors::from_error(i18n::current(), &error, "url");
            page(ctx, user, at, (false, false), errors, keep).await
        }
    }
}

async fn update_pull(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = fields_of(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (url, username, interval) = (
        fields.get("url").to_owned(),
        fields.get("username").to_owned(),
        fields.get("interval_seconds").to_owned(),
    );
    let password = fields.raw("password").to_owned();
    let clear = fields.on("clear_credentials");
    let credentials = if clear {
        Some(RemoteCredentials::default())
    } else if !password.is_empty() {
        Some(RemoteCredentials {
            username: username.clone(),
            password: password.clone(),
        })
    } else {
        None
    };
    let interval_seconds = if interval.is_empty() {
        None
    } else {
        match interval.parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => Some(0),
        }
    };
    let input = UpdatePullMirror {
        repo: RepoRef::name(&owner, &name),
        url: (!url.is_empty()).then(|| url.clone()),
        credentials,
        interval_seconds,
        enabled: Some(fields.on("enabled")),
    };
    match mirrors::update_pull_mirror(&ctx, user.actor(), input).await {
        Ok(_) => back(&owner, &name, "1"),
        Err(error) => {
            refused(
                &ctx,
                &user,
                (&owner, &name),
                error,
                ("pull", url, username, interval),
            )
            .await
        }
    }
}

async fn sync_pull(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    match mirrors::sync_pull_mirror(&ctx, user.actor(), RepoRef::name(&owner, &name)).await {
        Ok(_) => back(&owner, &name, "queued"),
        Err(error) => failure(&error, &format!("/{owner}/{name}/settings/mirrors")),
    }
}

async fn detach_pull(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    match mirrors::detach_pull_mirror(&ctx, user.actor(), RepoRef::name(&owner, &name)).await {
        Ok(()) => back(&owner, &name, "1"),
        Err(error) => failure(&error, &format!("/{owner}/{name}/settings/mirrors")),
    }
}

async fn add_push(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = fields_of(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (url, username, interval) = (
        fields.get("url").to_owned(),
        fields.get("username").to_owned(),
        fields.get("interval_seconds").to_owned(),
    );
    let password = fields.raw("password").to_owned();
    let input = NewPushMirror {
        repo: RepoRef::name(&owner, &name),
        url: url.clone(),
        credentials: (!password.is_empty() || !username.is_empty()).then(|| RemoteCredentials {
            username: username.clone(),
            password,
        }),
        sync_on_push: Some(fields.on("sync_on_push")),
        interval_seconds: if interval.is_empty() {
            None
        } else {
            Some(interval.parse::<u64>().unwrap_or(0))
        },
    };
    match mirrors::add_push_mirror(&ctx, user.actor(), input).await {
        Ok(_) => back(&owner, &name, "1"),
        Err(error) => {
            refused(
                &ctx,
                &user,
                (&owner, &name),
                error,
                ("push", url, username, interval),
            )
            .await
        }
    }
}

async fn sync_push(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    match mirrors::sync_push_mirror(&ctx, user.actor(), RepoRef::name(&owner, &name), id).await {
        Ok(_) => back(&owner, &name, "queued"),
        Err(error) => failure(&error, &format!("/{owner}/{name}/settings/mirrors")),
    }
}

async fn delete_push(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    match mirrors::delete_push_mirror(&ctx, user.actor(), RepoRef::name(&owner, &name), id).await {
        Ok(()) => back(&owner, &name, "1"),
        Err(error) => failure(&error, &format!("/{owner}/{name}/settings/mirrors")),
    }
}
