//! Who calls the API: the actor of a request, resolved before any handler runs.
//!
//! | Credentials | Resolved by |
//! |---|---|
//! | `Authorization: token <t>` (Gitea), `Bearer <t>` | `cove_core::git_auth` (the same tokens as everywhere) |
//! | `Authorization: Basic` with user and password, or a token as password or as user | the same |
//! | `?access_token=<t>` or `?token=<t>` (Gitea's older forms) | the same |
//! | the session cookie of the browser | `cove_core::sessions`; unsafe methods also need the CSRF header |
//! | none | the anonymous actor; the services decide what it may see |
//!
//! Credentials of one kind only count: when an `Authorization` header (or a token parameter) is present
//! the cookie is not looked at, so a token request never needs a CSRF token. Wrong credentials are `401`
//! whatever they were; failed attempts are throttled and logged like those of git over HTTP
//! (`interface = api` in the security log).
//!
//! A session needs the CSRF token of the session in the header `x-csrf-token` (the page's
//! `<meta name="csrf-token">`) on every request but `GET`, `HEAD` and `OPTIONS`, and is refused when the
//! browser marks the request cross-site.

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64ct::{Base64, Encoding};
use cove_core::git_auth::{self, GitCredentials};
use cove_core::sessions;
use cove_core::users::Password;
use cove_core::{Actor, Error};
use http::request::Parts;
use http::{Method, StatusCode, header};

use crate::Api;
use crate::error::ApiError;

/// The request header with the CSRF token of a session.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// The longest a request may take before the services give up (raw file transfers excepted).
const REQUEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// The actor of the request, in its extensions.
#[derive(Clone, Debug)]
pub(crate) struct Caller(pub(crate) Actor);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Caller>()
            .cloned()
            .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error"))
    }
}

/// What the request presented in the `Authorization` header or the query.
fn credentials(parts: &Parts) -> Option<GitCredentials> {
    if let Some(value) = parts.headers.get(header::AUTHORIZATION) {
        return Some(parse_header(value.to_str().ok()));
    }
    let query = parts.uri.query()?;
    let pairs: Vec<(String, String)> = serde_urlencoded::from_str(query).ok()?;
    pairs
        .into_iter()
        .find(|(name, value)| (name == "access_token" || name == "token") && !value.is_empty())
        .map(|(_, value)| GitCredentials::Bearer(Password::new(value)))
}

/// Parses an `Authorization` header value; anything not understood is `Malformed` (refused like wrong
/// credentials).
pub(crate) fn parse_header(value: Option<&str>) -> GitCredentials {
    let Some((scheme, rest)) = value.and_then(|v| v.split_once(' ')) else {
        return GitCredentials::Malformed;
    };
    let rest = rest.trim();
    if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("token") {
        return if rest.is_empty() {
            GitCredentials::Malformed
        } else {
            GitCredentials::Bearer(Password::new(rest))
        };
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let Some(text) = Base64::decode_vec(rest)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            return GitCredentials::Malformed;
        };
        return match text.split_once(':') {
            Some((login, secret)) => GitCredentials::Basic {
                login: login.to_owned(),
                secret: Password::new(secret),
            },
            None => GitCredentials::Malformed,
        };
    }
    GitCredentials::Malformed
}

fn cookie<'a>(parts: &'a Parts, name: &str) -> Option<&'a str> {
    parts
        .headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name).then_some(value)
        })
}

fn safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The layer in front of every route: resolves the actor, runs the handler inside the request deadline and
/// finishes error bodies.
pub(crate) async fn layer(State(api): State<Api>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let client = cove_core::client::client_address();

    let actor = match credentials(&parts) {
        Some(presented) => git_auth::authenticate_for(&api.ctx, "api", &presented, client)
            .await
            .map_err(ApiError::from),
        None => session_actor(&api, &parts).await,
    };
    let response = match actor {
        Ok(actor) => {
            parts.extensions.insert(Caller(actor));
            let request = Request::from_parts(parts.clone(), body);
            let raw = parts.uri.path().contains("/raw/") || parts.uri.path().contains("/media/");
            if raw {
                next.run(request).await
            } else {
                cove_core::deadline::with_deadline(
                    std::time::Instant::now() + REQUEST_DEADLINE,
                    next.run(request),
                )
                .await
            }
        }
        Err(error) => error.into_response(),
    };
    crate::error::finish(&api, response)
}

/// The actor of a request without an `Authorization` header: the browser session, or anonymous.
async fn session_actor(api: &Api, parts: &Parts) -> Result<Actor, ApiError> {
    let Some(value) = cookie(parts, api.config.cookies.session_cookie()) else {
        return Ok(Actor::Anonymous);
    };
    let active = match sessions::authenticate_session(&api.ctx, value).await {
        Ok(active) => active,
        // An ended or unknown session counts as nobody signed in.
        Err(Error::Unauthenticated) => return Ok(Actor::Anonymous),
        Err(error) => return Err(error.into()),
    };
    if !safe(&parts.method) {
        let cross_site = parts
            .headers
            .get("sec-fetch-site")
            .is_some_and(|site| site.as_bytes().eq_ignore_ascii_case(b"cross-site"));
        let valid = parts
            .headers
            .get(CSRF_HEADER)
            .and_then(|token| token.to_str().ok())
            .is_some_and(|token| sessions::csrf_valid(value, token));
        if cross_site || !valid {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "a session needs its CSRF token in the header x-csrf-token",
            ));
        }
    }
    Ok(active.actor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_forms_are_understood() {
        assert!(matches!(
            parse_header(Some("token abc")),
            GitCredentials::Bearer(_)
        ));
        assert!(matches!(
            parse_header(Some("Token abc")),
            GitCredentials::Bearer(_)
        ));
        assert!(matches!(
            parse_header(Some("bearer abc")),
            GitCredentials::Bearer(_)
        ));
        let encoded = Base64::encode_string(b"alice:pa:ss");
        match parse_header(Some(&format!("Basic {encoded}"))) {
            GitCredentials::Basic { login, .. } => assert_eq!(login, "alice"),
            other => panic!("{other:?}"),
        }
        for bad in ["token", "token ", "Basic !!!", "Digest x", "Basic bm9jb2xvbg=="] {
            assert!(
                matches!(parse_header(Some(bad)), GitCredentials::Malformed),
                "{bad}"
            );
        }
        assert!(matches!(parse_header(None), GitCredentials::Malformed));
    }
}
