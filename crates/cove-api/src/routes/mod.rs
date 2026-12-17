//! The operations, by Gitea's tags: each module registers its routes.

mod actions;
mod activity;
mod collaborators;
mod contents;
mod git_data;
mod hooks;
mod issue_extras;
mod issues;
mod keys;
mod mirrors;
mod misc;
mod more;
mod oauth_apps;
mod orgs;
mod packages;
mod protection;
mod pulls;
mod releases;
mod repo_more;
mod repos;
mod signing;
mod social;
mod statuses;
mod tokens;
mod user_surface;
mod users;
mod wiki;

use axum::response::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde::Serialize;

use crate::registry::Routes;

/// Registers every operation.
pub(crate) fn register(routes: &mut Routes) {
    misc::register(routes);
    users::register(routes);
    keys::register(routes);
    signing::register(routes);
    tokens::register(routes);
    mirrors::register(routes);
    repos::register(routes);
    git_data::register(routes);
    contents::register(routes);
    collaborators::register(routes);
    oauth_apps::register(routes);
    orgs::register(routes);
    issues::register(routes);
    issue_extras::register(routes);
    pulls::register(routes);
    releases::register(routes);
    wiki::register(routes);
    packages::register(routes);
    hooks::register(routes);
    statuses::register(routes);
    protection::register(routes);
    activity::register(routes);
    social::register(routes);
    actions::register(routes);
    more::register(routes);
    user_surface::register(routes);
    repo_more::register(routes);
}

/// A JSON response with a status.
pub(crate) fn json_status<T: Serialize + ?Sized>(status: StatusCode, value: &T) -> Response {
    match serde_json::to_vec(value) {
        Ok(body) => {
            let mut response = (status, body).into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json;charset=utf-8"),
            );
            response
        }
        Err(error) => {
            tracing::error!(%error, "cannot serialize a response");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// A `200` JSON response.
pub(crate) fn json<T: Serialize + ?Sized>(value: &T) -> Response {
    json_status(StatusCode::OK, value)
}

/// A `201` JSON response.
pub(crate) fn created<T: Serialize + ?Sized>(value: &T) -> Response {
    json_status(StatusCode::CREATED, value)
}

/// `204 No Content`.
pub(crate) fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}
