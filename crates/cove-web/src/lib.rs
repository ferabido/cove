//! The web UI of ferabido-cove (ADR 0005, docs/concept/05-web-ui.md, docs/dev/web.md): pages rendered on the
//! server from compiled askama templates, enhanced by small ES modules, with every asset embedded.
//!
//! An interface crate: handlers translate HTTP to service calls of `cove-core` and service results to
//! templates. No SQL, no repository access, no permission decision here (`cove-test`'s architecture test
//! enforces the dependencies and scans the sources).
//!
//! [`router`] returns the routes; `ferabido-cove` merges them into its app at `/` when `interfaces.web` is on.
//! Every response of these routes carries the security headers of [`security`].

pub mod assets;
mod auth_style;
mod code_pages;
pub mod error_pages;
pub mod i18n;
mod pages;
mod prefs;
mod render;
pub mod security;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::AuthWeb;
use cove_core::Ctx;
use cove_core::setup::{self, SetupToken};

pub use auth_style::styled;
pub use render::render;

/// What the handlers need besides the service context.
#[derive(Clone)]
pub(crate) struct WebState {
    /// The sessions: the cookies of a new session.
    pub(crate) auth: AuthWeb,
    /// The token of the first-run setup page; `None` when the instance needs no setup.
    pub(crate) setup: Option<Arc<SetupToken>>,
}

/// The routes of the web UI, with the security headers. Mount at `/`. The pages sit behind
/// `auth.protect(..)` (it hands them the viewer and checks CSRF); the assets and the fallback do not, so a
/// request for a path that is not a page (`POST /mcp` of a switched-off endpoint, `/api/..`) answers `404`
/// instead of failing the CSRF check. `auth` should be the one [`styled`] returned, so the sign-in pages
/// share the design. `setup` is the one-time token of the first-run setup (while the instance has no
/// administrator): every page but the assets and the UI's own `/-/` routes leads to `/-/setup` then.
pub fn router(ctx: Ctx, auth: AuthWeb, setup: Option<SetupToken>) -> Router {
    let setup = setup.map(Arc::new);
    let guard = SetupGuard {
        ctx: ctx.clone(),
        open: setup.is_some(),
        finished: Arc::new(AtomicBool::new(false)),
    };
    // The layers of a page router: the web state, the user's language and theme behind the session layer.
    let page_layers = |routes: Router<Ctx>| -> Router {
        auth.protect(
            routes
                .layer(axum::Extension(WebState {
                    auth: auth.clone(),
                    setup: setup.clone(),
                }))
                .with_state(ctx.clone())
                // Behind the session layer: it needs the viewer for the user's language and theme.
                .layer(axum::middleware::from_fn_with_state(ctx.clone(), prefs::layer)),
        )
    };
    Router::new()
        .route("/assets/{*path}", get(assets::serve))
        .merge(page_layers(pages::routes()))
        // `/{name}` (the profile of a user or organization) matches every one-segment path, so it only
        // takes reads; any other request for such a path is not a page and answers 404 without a CSRF check.
        .merge(page_layers(pages::profile_routes()).layer(axum::middleware::from_fn(reads_only)))
        .merge(pages::avatar::routes().with_state(ctx.clone()))
        .merge(pages::label_css::routes().with_state(ctx.clone()))
        .fallback(error_pages::not_found)
        // Innermost first: the setup redirect, the error pages (they see the locale), the locale, and the
        // security headers around everything.
        .layer(axum::middleware::from_fn_with_state(guard, setup_guard))
        .layer(axum::middleware::from_fn(error_pages::layer))
        .layer(axum::middleware::from_fn_with_state(ctx.clone(), i18n::layer))
        .layer(axum::middleware::from_fn(security::headers))
}

/// Lets reads through; every other request gets the 404 of the fallback.
async fn reads_only(request: Request, next: Next) -> Response {
    if matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    ) {
        return next.run(request).await;
    }
    error_pages::not_found().await.into_response()
}

#[derive(Clone)]
struct SetupGuard {
    ctx: Ctx,
    /// This instance has a setup token.
    open: bool,
    /// An administrator exists: the setup is over, nothing to look up any more.
    finished: Arc<AtomicBool>,
}

/// While the instance has no administrator, every page leads to the setup page.
async fn setup_guard(State(guard): State<SetupGuard>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    // Only page requests lead to the setup: other methods (a client of a disabled endpoint) get the 404.
    let page_request = matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    let exempt = !page_request || path.starts_with("/assets/") || path.starts_with("/-/");
    if guard.open && !exempt && !guard.finished.load(Ordering::Relaxed) {
        match setup::setup_needed(&guard.ctx).await {
            Ok(true) => return Redirect::to(pages::SETUP_PATH).into_response(),
            Ok(false) => guard.finished.store(true, Ordering::Relaxed),
            Err(error) => {
                tracing::error!(%error, "cannot tell whether the setup is open");
                return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }
    next.run(request).await
}
