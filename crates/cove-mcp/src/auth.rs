//! Who calls over HTTP: an [`Authenticator`] resolves the actor of each request to `/mcp` from its
//! headers, before the MCP layer sees the request. The actor travels in the request's extensions to the
//! tool call ([`ToolCall::actor`](crate::ToolCall::actor)).
//!
//! The default, [`BearerTokens`], resolves `Authorization: Bearer <access token>` through
//! `cove_core::tokens::authenticate_token`; a request without credentials acts as
//! [`Actor::Anonymous`]. Token scopes, read-only tokens and the challenge details are E03.4's
//! ([`McpBuilder::authenticator`](crate::McpBuilder::authenticator) and
//! [`McpBuilder::filter`](crate::McpBuilder::filter) install them).

use std::borrow::Cow;

use axum::response::{IntoResponse, Response};
use cove_core::{Actor, Ctx, Error};
use http::{HeaderValue, StatusCode, header};

use crate::registry::BoxFuture;

/// The actor an [`Authenticator`] resolved for an HTTP request, kept in the request's extensions. Only
/// this crate creates it.
#[derive(Clone, Debug)]
pub(crate) struct Authenticated(pub(crate) Actor);

/// Why a request was refused before it reached the MCP layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    status: StatusCode,
    challenge: Option<Cow<'static, str>>,
    message: Cow<'static, str>,
}

impl Rejection {
    /// `401 Unauthorized` with a `WWW-Authenticate` challenge (`Bearer error="invalid_token"`).
    pub fn unauthorized(
        challenge: impl Into<Cow<'static, str>>,
        message: impl Into<Cow<'static, str>>,
    ) -> Rejection {
        Rejection {
            status: StatusCode::UNAUTHORIZED,
            challenge: Some(challenge.into()),
            message: message.into(),
        }
    }

    /// Any other status with a message.
    pub fn status(status: StatusCode, message: impl Into<Cow<'static, str>>) -> Rejection {
        Rejection {
            status,
            challenge: None,
            message: message.into(),
        }
    }
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            format!("{}\n", self.message),
        )
            .into_response();
        if let Some(challenge) = self.challenge
            && let Ok(value) = HeaderValue::from_str(&challenge)
        {
            response.headers_mut().insert(header::WWW_AUTHENTICATE, value);
        }
        response
    }
}

/// Resolves the actor of an HTTP request to the MCP endpoint.
pub trait Authenticator: Send + Sync + 'static {
    /// The actor of a request with these headers, or the response that refuses it.
    fn authenticate<'a>(
        &'a self,
        ctx: &'a Ctx,
        parts: &'a http::request::Parts,
    ) -> BoxFuture<'a, Result<Actor, Rejection>>;
}

/// `Authorization: Bearer <access token>` resolved through the token service; no credentials is the
/// anonymous actor.
#[derive(Clone, Copy, Debug, Default)]
pub struct BearerTokens;

impl Authenticator for BearerTokens {
    fn authenticate<'a>(
        &'a self,
        ctx: &'a Ctx,
        parts: &'a http::request::Parts,
    ) -> BoxFuture<'a, Result<Actor, Rejection>> {
        Box::pin(async move {
            let Some(value) = parts.headers.get(header::AUTHORIZATION) else {
                return Ok(Actor::Anonymous);
            };
            let token = value
                .to_str()
                .ok()
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(str::trim)
                .ok_or_else(|| {
                    Rejection::unauthorized(
                        "Bearer",
                        "the MCP endpoint accepts `Authorization: Bearer <access token>` only",
                    )
                })?;
            match cove_core::tokens::authenticate_token(ctx, token).await {
                Ok(actor) => Ok(actor),
                Err(Error::Unauthenticated) => Err(Rejection::unauthorized(
                    "Bearer error=\"invalid_token\"",
                    "the access token is unknown, expired or revoked",
                )),
                Err(Error::RateLimited { .. }) => Err(Rejection::status(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many attempts",
                )),
                Err(error) => {
                    tracing::warn!(code = error.code(), "token authentication failed");
                    Err(Rejection::status(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal error",
                    ))
                }
            }
        })
    }
}
