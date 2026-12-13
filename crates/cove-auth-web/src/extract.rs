//! The extractors handlers behind the session layer use.

use axum::extract::FromRequestParts;
use axum::response::{IntoResponse, Redirect, Response};
use cove_core::sessions::Session;
use cove_core::{Actor, UserId};
use http::request::Parts;
use http::{Method, StatusCode};

use crate::layer::{CSRF_FIELD, CSRF_META, Resolved};
use crate::{REDIRECT_PARAMETER, SIGN_IN_PATH};

fn resolved(parts: &Parts) -> Result<&Resolved, Response> {
    parts.extensions.get::<Resolved>().ok_or_else(|| {
        tracing::error!(path = %parts.uri.path(), "a handler needs the session layer (AuthWeb::protect)");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

/// Who is looking at a page: the actor ([`Actor::User`] or [`Actor::Anonymous`]), the session and the
/// CSRF token for the page's forms. Never rejects (except with `500` when the session layer is missing).
#[derive(Clone, Debug)]
pub struct Viewer {
    actor: Actor,
    session: Option<Session>,
    csrf: CsrfToken,
}

impl Viewer {
    /// The actor to call services with.
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The signed-in user, if any.
    pub fn user_id(&self) -> Option<UserId> {
        self.actor.user_id()
    }

    /// Whether a user is signed in.
    pub fn is_signed_in(&self) -> bool {
        self.session.is_some()
    }

    /// The session, if a user is signed in.
    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// The CSRF token for the page's forms.
    pub fn csrf(&self) -> &CsrfToken {
        &self.csrf
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Viewer {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let resolved = resolved(parts)?;
        Ok(Viewer {
            actor: resolved.actor.clone(),
            session: resolved.session.clone(),
            csrf: CsrfToken(resolved.csrf.clone()),
        })
    }
}

/// A signed-in user. Anonymous visitors of a page (`GET`, `HEAD`) are redirected (`303`) to the sign-in
/// page, which brings them back afterwards; other anonymous requests get `401`.
#[derive(Clone, Debug)]
pub struct SignedInUser {
    user: UserId,
    session: Session,
    viewer: Viewer,
}

impl SignedInUser {
    /// The user.
    pub fn id(&self) -> UserId {
        self.user
    }

    /// The actor to call services with ([`Actor::User`]).
    pub fn actor(&self) -> &Actor {
        self.viewer.actor()
    }

    /// The session.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The CSRF token for the page's forms.
    pub fn csrf(&self) -> &CsrfToken {
        self.viewer.csrf()
    }

    /// The viewer.
    pub fn viewer(&self) -> &Viewer {
        &self.viewer
    }
}

impl<S: Send + Sync> FromRequestParts<S> for SignedInUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let viewer = Viewer::from_request_parts(parts, state).await?;
        match (viewer.user_id(), viewer.session().cloned()) {
            (Some(user), Some(session)) => Ok(SignedInUser {
                user,
                session,
                viewer,
            }),
            _ if parts.method == Method::GET || parts.method == Method::HEAD => {
                let back = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
                let query = serde_urlencoded::to_string([(REDIRECT_PARAMETER, back)]).unwrap_or_default();
                Err(Redirect::to(&format!("{SIGN_IN_PATH}?{query}")).into_response())
            }
            _ => Err((StatusCode::UNAUTHORIZED, "sign in first\n").into_response()),
        }
    }
}

/// The CSRF token of the browser, for the forms of a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsrfToken(String);

impl CsrfToken {
    pub(crate) fn new(token: String) -> Self {
        Self(token)
    }

    /// The token.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `<input type="hidden" name="_csrf" value="...">`, for inside a `<form>`.
    pub fn hidden_input(&self) -> String {
        // The token is base64url: nothing to escape.
        format!(r#"<input type="hidden" name="{CSRF_FIELD}" value="{}">"#, self.0)
    }

    /// `<meta name="csrf-token" content="...">`, for the `<head>` of a page whose scripts send requests.
    pub fn meta(&self) -> String {
        format!(r#"<meta name="{CSRF_META}" content="{}">"#, self.0)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for CsrfToken {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(CsrfToken(resolved(parts)?.csrf.clone()))
    }
}
