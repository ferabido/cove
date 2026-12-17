//! Atom and RSS feeds (E17.9): `/{name}.atom|.rss` (activity of a user or organization),
//! `/{owner}/{repo}/commits.atom|.rss`, `/releases.atom|.rss` and `/issues.atom|.rss`. The services decide
//! what the viewer may see; a private repository answers 404 like its pages.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::feeds::{self, Feed};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error};

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/feeds/commits.atom", get(commits_atom))
        .route("/{owner}/{repo}/feeds/commits.rss", get(commits_rss))
        .route("/{owner}/{repo}/feeds/releases.atom", get(releases_atom))
        .route("/{owner}/{repo}/feeds/releases.rss", get(releases_rss))
        .route("/{owner}/{repo}/feeds/issues.atom", get(issues_atom))
        .route("/{owner}/{repo}/feeds/issues.rss", get(issues_rss))
        .route("/-/feeds/{file}", get(account))
}

fn respond(result: Result<Feed, Error>, atom: bool) -> Response {
    match result {
        Ok(feed) => {
            let (body, kind) = if atom {
                (feeds::render_atom(&feed), "application/atom+xml; charset=utf-8")
            } else {
                (feeds::render_rss(&feed), "application/rss+xml; charset=utf-8")
            };
            ([(header::CONTENT_TYPE, kind)], body).into_response()
        }
        Err(Error::NotFound | Error::Unauthenticated | Error::Forbidden) => {
            StatusCode::NOT_FOUND.into_response()
        }
        Err(error) => {
            tracing::error!(%error, "a feed could not be built");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

macro_rules! repo_feed {
    ($name:ident, $service:ident, $atom:expr) => {
        async fn $name(
            State(ctx): State<Ctx>,
            viewer: Viewer,
            Path((owner, name)): Path<(String, String)>,
        ) -> Response {
            respond(
                feeds::$service(&ctx, viewer.actor(), RepoRef::name(&owner, &name)).await,
                $atom,
            )
        }
    };
}

async fn commits_atom(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    respond(
        feeds::commits_feed(&ctx, viewer.actor(), RepoRef::name(&owner, &name), None).await,
        true,
    )
}

async fn commits_rss(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    respond(
        feeds::commits_feed(&ctx, viewer.actor(), RepoRef::name(&owner, &name), None).await,
        false,
    )
}

repo_feed!(releases_atom, releases_feed, true);
repo_feed!(releases_rss, releases_feed, false);
repo_feed!(issues_atom, issues_feed, true);
repo_feed!(issues_rss, issues_feed, false);

/// `/-/feeds/{name}.atom` and `.rss`.
async fn account(State(ctx): State<Ctx>, viewer: Viewer, Path(file): Path<String>) -> Response {
    let (name, atom) = if let Some(name) = file.strip_suffix(".atom") {
        (name, true)
    } else if let Some(name) = file.strip_suffix(".rss") {
        (name, false)
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    respond(feeds::account_feed(&ctx, viewer.actor(), name).await, atom)
}
