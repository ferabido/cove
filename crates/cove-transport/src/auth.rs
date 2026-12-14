//! HTTP authentication of git over HTTP (E06.4): parse the `Authorization` header, call
//! `cove_core::git_auth`, and turn its errors into responses. No rule lives here.
//!
//! The handlers call [`authorize`] with the request's headers and client address and either get the actor
//! and the repository or a finished [`Response`] to return:
//!
//! | `cove_core` error | Response |
//! |---|---|
//! | `Unauthenticated` | `401` with `WWW-Authenticate: Basic realm="<instance name>", charset="UTF-8"`, so git asks for credentials |
//! | `RateLimited` | `429` with `Retry-After` |
//! | `NotFound` | `404` |
//! | `Forbidden`, `Conflict` (archived) | `403` |
//! | `DeadlineExceeded` | `503` |
//! | anything else | `500` |
//!
//! The challenge is only sent with a `401`, and a `401` only comes when credentials are needed: anonymous
//! reads of public repositories never see one.

use std::net::IpAddr;

use axum::response::{IntoResponse, Response};
use base64ct::{Base64, Encoding};
use cove_core::git_auth::{self, GitAccess, GitCredentials, GitNeed};
use cove_core::repos::RepoRef;
use cove_core::users::Password;
use cove_core::{Ctx, Error};
use http::{HeaderMap, HeaderValue, StatusCode, header};

/// Reads the `Authorization` header. A missing header is [`GitCredentials::None`]; `Basic` and `Bearer`
/// (any case, as RFC 7235 says) are understood; anything else, bad Base64 or a missing colon is
/// [`GitCredentials::Malformed`], which `cove_core` refuses like wrong credentials.
pub fn credentials(headers: &HeaderMap) -> GitCredentials {
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return GitCredentials::None;
    };
    let Ok(value) = value.to_str() else {
        return GitCredentials::Malformed;
    };
    let Some((scheme, rest)) = value.split_once(' ') else {
        return GitCredentials::Malformed;
    };
    let rest = rest.trim();
    if scheme.eq_ignore_ascii_case("bearer") {
        return if rest.is_empty() {
            GitCredentials::Malformed
        } else {
            GitCredentials::Bearer(Password::new(rest))
        };
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let Ok(decoded) = Base64::decode_vec(rest) else {
            return GitCredentials::Malformed;
        };
        let Ok(text) = String::from_utf8(decoded) else {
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

/// Authenticates the request and decides its access in one call (see `cove_core::git_auth::access`). The
/// error side is the response to send.
pub async fn authorize(
    ctx: &Ctx,
    headers: &HeaderMap,
    client: Option<IpAddr>,
    repo: RepoRef,
    need: GitNeed,
) -> Result<GitAccess, Response> {
    git_auth::access(ctx, &credentials(headers), client, repo, need)
        .await
        .map_err(|error| error_response(ctx, &error))
}

/// The response for a refusal of `cove_core::git_auth`, see the module documentation.
pub fn error_response(ctx: &Ctx, error: &Error) -> Response {
    match error {
        Error::Unauthenticated => challenge(&ctx.instance_name()),
        Error::RateLimited { retry_after } => {
            let mut response = (StatusCode::TOO_MANY_REQUESTS, "too many failed attempts\n").into_response();
            let seconds = retry_after.as_secs().max(1);
            if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        Error::NotFound => (StatusCode::NOT_FOUND, "repository not found\n").into_response(),
        Error::Forbidden | Error::Conflict { .. } => (StatusCode::FORBIDDEN, "forbidden\n").into_response(),
        Error::DeadlineExceeded => (StatusCode::SERVICE_UNAVAILABLE, "busy, try again\n").into_response(),
        _ => {
            tracing::error!(%error, "git authorization failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error\n").into_response()
        }
    }
}

/// `401` with the Basic challenge for `realm`.
pub fn challenge(realm: &str) -> Response {
    let realm: String = realm
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .collect();
    let mut response = (StatusCode::UNAUTHORIZED, "authentication required\n").into_response();
    if let Ok(value) = HeaderValue::from_str(&format!("Basic realm=\"{realm}\", charset=\"UTF-8\"")) {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        map
    }

    #[test]
    fn the_header_is_parsed() {
        assert!(matches!(credentials(&HeaderMap::new()), GitCredentials::None));
        let encoded = Base64::encode_string(b"alice:pa:ss");
        match credentials(&headers(&format!("basic {encoded}"))) {
            GitCredentials::Basic { login, secret } => {
                assert_eq!(login, "alice");
                assert_eq!(format!("{secret:?}"), "Password(***)");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            credentials(&headers("Bearer abc")),
            GitCredentials::Bearer(_)
        ));
        for bad in ["Bearer", "Bearer ", "Basic !!!", "Digest x", "Basic bm9jb2xvbg=="] {
            assert!(
                matches!(credentials(&headers(bad)), GitCredentials::Malformed),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_challenge_names_the_realm_safely() {
        let response = challenge("my \"forge\"\n");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers()[header::WWW_AUTHENTICATE],
            "Basic realm=\"my forge\", charset=\"UTF-8\""
        );
    }
}
