#![recursion_limit = "256"]
//! The REST API of ferabido-cove: Gitea's `/api/v1`, the third interface next to MCP and the web UI
//! (ADR 0001, `docs/concept/06-rest-api-and-compatibility.md`, `docs/dev/api.md`).
//!
//! `cove-api` is a thin adapter over the services of `cove-core`: it parses the request, calls a service
//! with the [`Actor`](cove_core::Actor) the request authenticated as, and writes Gitea's JSON. It holds no
//! rule: every permission decision, validation and limit is the service's.
//!
//! - [`router`] builds the routes under `/api/v1` (and the API description with its viewer under
//!   `/api/swagger`).
//! - Authentication ([`auth`]): `Authorization: token <t>`, `Bearer <t>`, `Basic` (user and password, or
//!   token as user or password), the query parameters `access_token` and `token`, and a browser session
//!   with the CSRF header.
//! - Errors ([`error`]) have Gitea's form `{"message", "url"}`; lists paginate with `page` and `limit`
//!   ([`paging`]).
//! - The set of implemented operations is the registry ([`operations`]); the OpenAPI document served by the
//!   router is generated from it ([`openapi`]) and checked against Gitea's description by the contract
//!   check (`tests/contract.rs`).

pub mod auth;
pub mod error;
pub mod gitea;
mod model;
pub mod openapi;
pub mod paging;
mod params;
mod registry;
mod routes;

use std::sync::Arc;

use axum::Router;
use cove_auth_web::CookieMode;
use cove_core::Ctx;

pub use registry::Operation;

/// The path prefix of the API.
pub const API_PREFIX: &str = "/api/v1";

/// The Gitea version whose API description the API follows (see [`gitea`]).
pub const GITEA_VERSION: &str = gitea::VERSION;

/// What the router needs besides the services.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ApiConfig {
    /// Which cookies the browser session uses (the API accepts the session with the CSRF header).
    pub cookies: CookieMode,
    /// The version of the server, shown by `/version` (after `+`).
    pub server_version: String,
}

impl ApiConfig {
    /// The configuration for an instance with this public base URL.
    pub fn for_base_url(base_url: &str) -> Self {
        Self {
            cookies: CookieMode::for_base_url(base_url),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

/// The shared state of the handlers.
#[derive(Clone)]
pub(crate) struct Api {
    pub(crate) ctx: Ctx,
    pub(crate) config: Arc<ApiConfig>,
}

impl Api {
    /// The public base URL without a trailing slash.
    pub(crate) fn base(&self) -> String {
        self.ctx.base_url().trim_end_matches('/').to_owned()
    }
}

/// The routes of the REST API, to be merged into the application's router.
pub fn router(ctx: Ctx, config: ApiConfig) -> Router {
    registry::build(Api {
        ctx,
        config: Arc::new(config),
    })
}

/// The operations the API implements: method, path as in Gitea's description, and operation id.
pub fn operations() -> Vec<Operation> {
    registry::operations()
}
