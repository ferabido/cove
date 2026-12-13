//! The web UI of rgit-cove (ADR 0005, docs/concept/05-web-ui.md, docs/dev/web.md): pages rendered on the
//! server from compiled askama templates, enhanced by small ES modules, with every asset embedded.
//!
//! An interface crate: handlers translate HTTP to service calls of `cove-core` and service results to
//! templates. No SQL, no repository access, no permission decision here (`cove-test`'s architecture test
//! enforces the dependencies and scans the sources).
//!
//! [`router`] returns the routes; `rgit-cove` merges them into its app at `/` when `interfaces.web` is on.
//! Every response of these routes carries the security headers of [`security`].

pub mod assets;
pub mod error_pages;
pub mod i18n;
mod pages;
mod render;
pub mod security;

use axum::Router;
use axum::routing::get;
use cove_core::Ctx;

pub use render::render;

/// The routes of the web UI, with the security headers. Mount at `/`.
pub fn router(ctx: Ctx) -> Router {
    Router::new()
        .route("/assets/{*path}", get(assets::serve))
        .merge(pages::routes())
        .fallback(error_pages::not_found)
        // Innermost first: error pages see the locale, the security headers cover everything.
        .layer(axum::middleware::from_fn(error_pages::layer))
        .layer(axum::middleware::from_fn(i18n::layer))
        .layer(axum::middleware::from_fn(security::headers))
        .with_state(ctx)
}
