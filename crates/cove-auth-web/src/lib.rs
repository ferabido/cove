//! Browser sessions over HTTP (E03.16): the session cookie, the CSRF check, and three small built-in
//! pages: sign-in, sign-out and consent. They work without JavaScript and without the web UI, so OAuth
//! (M18) can use them before `cove-web` exists; the web UI restyles them later.
//!
//! The rules (session values, expiry, throttling, CSRF tokens) are in `cove_core::sessions`; this crate
//! only carries them over HTTP.
//!
//! # Use
//!
//! ```ignore
//! let auth = AuthWeb::new(ctx.clone(), AuthWebConfig::for_base_url(&base_url));
//! let routes = Router::new()
//!     .merge(auth.router())                 // /user/login, /user/logout, /user/consent
//!     .merge(auth.protect(web_ui_routes));  // every other page that knows who is signed in
//! ```
//!
//! [`AuthWeb::protect`] puts the session layer in front of routes. For every request it
//!
//! - resolves the session cookie to the signed-in user (an ended or unknown session counts as anonymous,
//!   and its cookie is removed);
//! - gives a visitor who is not signed in a CSRF seed cookie, so forms (the sign-in form) carry a token;
//! - refuses every unsafe request (anything but `GET`, `HEAD`, `OPTIONS`, `TRACE`) with `403` unless it
//!   carries the CSRF token of the browser, and every unsafe request a browser marks as cross-site
//!   (`Sec-Fetch-Site: cross-site`);
//! - hands the handlers a [`Viewer`]: who acts, the session and the CSRF token for forms.
//!
//! Handlers take [`Viewer`] (anyone), [`SignedInUser`] (redirects anonymous visitors of a page to the
//! sign-in page, answers `401` to other requests) or [`CsrfToken`] as extractors.
//!
//! # The CSRF token
//!
//! A form sends it as the hidden field `_csrf` ([`CSRF_FIELD`], [`CsrfToken::hidden_input`]); a script as
//! the header `x-csrf-token` ([`CSRF_HEADER`], the page carries `<meta name="csrf-token">`,
//! [`CsrfToken::meta`]). A `multipart/form-data` form (uploads), whose body is not read here, puts it in
//! the query string of its `action` (`?_csrf=...`). The token is bound to the session (or, before the
//! sign-in, to the seed cookie) and changes with it.
//!
//! # Cookies
//!
//! The session cookie is `__Host-cove_session` with `Secure`, `HttpOnly`, `SameSite=Lax` and `Path=/`;
//! the seed cookie `__Host-cove_csrf` the same. The `__Host-` prefix needs `Secure`, and browsers accept
//! `Secure` cookies only over HTTPS and from `localhost` and loopback addresses (which they treat as
//! secure contexts). So an instance whose base URL is `https://...` or plain HTTP on `localhost`,
//! `127.0.0.1` or `[::1]` uses those names ([`CookieMode::Host`]), which covers production and local
//! development. An instance served over plain HTTP under another name (a test machine in the local
//! network) cannot keep a `Secure` cookie at all; there the cookies are `cove_session` and `cove_csrf`
//! without `Secure` ([`CookieMode::Insecure`]), and the start-up log warns about it.

mod consent;
mod cookies;
mod extract;
mod layer;
mod oauth;
mod pages;
mod renderer;
mod texts;

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use cove_core::Ctx;
use cove_core::oauth as core_oauth;

pub use consent::{BoxFuture, ConsentHandler, ConsentOutcome, ConsentRequest};
pub use cookies::CookieMode;
pub use extract::{CsrfToken, SignedInUser, Viewer};
pub use layer::{CSRF_FIELD, CSRF_HEADER, CSRF_META, SessionCookieUpdate};
pub use renderer::{AuthPage, PageRenderer, RenderedPage};
pub use texts::Texts;

/// The path of the sign-in page (`GET` shows it, `POST` signs in). Gitea's path.
pub const SIGN_IN_PATH: &str = "/user/login";
/// The path of sign-out (`POST` only). Gitea's path.
pub const SIGN_OUT_PATH: &str = "/user/logout";
/// The path of the consent page (`GET ?request=<id>` shows it, `POST` decides).
pub const CONSENT_PATH: &str = "/user/consent";
/// The query parameter and form field with the path to return to after signing in.
pub const REDIRECT_PARAMETER: &str = "redirect_to";

/// The settings of [`AuthWeb`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuthWebConfig {
    /// Which cookies to use.
    pub cookies: CookieMode,
}

impl AuthWebConfig {
    /// The settings for an instance with this public base URL ([`CookieMode::for_base_url`]).
    pub fn for_base_url(base_url: &str) -> Self {
        Self {
            cookies: CookieMode::for_base_url(base_url),
        }
    }
}

/// Browser sessions over HTTP: the session layer and the built-in pages. Cheap to clone.
#[derive(Clone)]
pub struct AuthWeb {
    inner: Arc<Inner>,
}

struct Inner {
    ctx: Ctx,
    config: AuthWebConfig,
    consent: Option<Arc<dyn ConsentHandler>>,
    renderer: Option<Arc<dyn PageRenderer>>,
}

impl std::fmt::Debug for AuthWeb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthWeb")
            .field("config", &self.inner.config)
            .field("consent", &self.inner.consent.is_some())
            .finish_non_exhaustive()
    }
}

impl AuthWeb {
    /// Sessions on the services of `ctx`.
    pub fn new(ctx: Ctx, config: AuthWebConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                ctx,
                config,
                consent: Some(Arc::new(oauth::OAuthConsent)),
                renderer: None,
            }),
        }
    }

    /// The same, with another handler behind the consent page than the built-in OAuth authorization server
    /// (for tests and other flows).
    pub fn with_consent(self, handler: Arc<dyn ConsentHandler>) -> Self {
        Self {
            inner: Arc::new(Inner {
                ctx: self.inner.ctx.clone(),
                config: self.inner.config.clone(),
                consent: Some(handler),
                renderer: self.inner.renderer.clone(),
            }),
        }
    }

    /// The same, with the renderer of styled pages (the web UI's design system) instead of the plain
    /// built-in ones.
    pub fn with_renderer(self, renderer: Arc<dyn PageRenderer>) -> Self {
        Self {
            inner: Arc::new(Inner {
                ctx: self.inner.ctx.clone(),
                config: self.inner.config.clone(),
                consent: self.inner.consent.clone(),
                renderer: Some(renderer),
            }),
        }
    }

    pub(crate) fn renderer(&self) -> Option<&dyn PageRenderer> {
        self.inner.renderer.as_deref()
    }

    /// The service context.
    pub fn ctx(&self) -> &Ctx {
        &self.inner.ctx
    }

    /// The settings.
    pub fn config(&self) -> &AuthWebConfig {
        &self.inner.config
    }

    /// Puts the session layer in front of `routes` (see the crate documentation). Handlers behind it can
    /// use the extractors [`Viewer`], [`SignedInUser`] and [`CsrfToken`].
    pub fn protect(&self, routes: Router) -> Router {
        routes.layer(axum::middleware::from_fn_with_state(
            self.clone(),
            layer::session_layer,
        ))
    }

    /// The built-in pages ([`SIGN_IN_PATH`], [`SIGN_OUT_PATH`], [`CONSENT_PATH`]) behind the session
    /// layer.
    pub fn router(&self) -> Router {
        let pages = Router::new()
            .route(SIGN_IN_PATH, get(pages::sign_in_page).post(pages::sign_in))
            .route(SIGN_OUT_PATH, axum::routing::post(pages::sign_out))
            .route(CONSENT_PATH, get(pages::consent_page).post(pages::consent_decide))
            .route(core_oauth::AUTHORIZE_PATH, get(oauth::authorize))
            .with_state(self.clone());
        // The endpoints programs call carry no cookies: they are not behind the session layer.
        let endpoints = Router::new()
            .route(
                core_oauth::TOKEN_PATH,
                axum::routing::post(oauth::token).options(oauth::preflight),
            )
            .route(
                core_oauth::REVOKE_PATH,
                axum::routing::post(oauth::revoke).options(oauth::preflight),
            )
            .route(
                core_oauth::oidc::USERINFO_PATH,
                get(oauth::userinfo)
                    .post(oauth::userinfo)
                    .options(oauth::userinfo_preflight),
            )
            .route(core_oauth::oidc::JWKS_PATH, get(oauth::jwks))
            .route(
                core_oauth::oidc::OPENID_CONFIGURATION_PATH,
                get(oauth::openid_configuration),
            )
            .route(
                &format!("{}/{{*issuer_path}}", core_oauth::oidc::OPENID_CONFIGURATION_PATH),
                get(oauth::openid_configuration),
            )
            .route(
                core_oauth::REGISTER_PATH,
                axum::routing::post(oauth::register).options(oauth::preflight),
            )
            .route(core_oauth::METADATA_PATH, get(oauth::metadata))
            .route(
                &format!("{}/{{*issuer_path}}", core_oauth::METADATA_PATH),
                get(oauth::metadata),
            )
            .with_state(self.clone());
        self.protect(pages).merge(endpoints)
    }
}
