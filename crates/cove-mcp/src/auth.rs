//! Who calls over HTTP, and what a caller may see (E03.4).
//!
//! An [`Authenticator`] resolves the actor of each request to `/mcp` from its headers, before the MCP
//! layer sees the request. The actor travels in the request's extensions to the tool call
//! ([`ToolCall::actor`](crate::ToolCall::actor)). The default, [`BearerTokens`], resolves
//! `Authorization: Bearer <access token>` through `cove_core::tokens::authenticate_token`; a request
//! without credentials acts as [`Actor::Anonymous`].
//!
//! The endpoint's guard (`http.rs`) then applies the connection rules:
//!
//! - **Anonymous connections** are allowed only while the instance does not require signing in
//!   (`cove_core::instance::admits_anonymous`); they see the read tools on public data
//!   ([`ScopeFilter`]). Otherwise the request is refused with `401` and a sign-in challenge.
//! - **Challenges**: every `401` carries `WWW-Authenticate: Bearer resource_metadata="<base
//!   URL>/.well-known/oauth-protected-resource"` (plus `error="invalid_token"` for a refused token). That
//!   document, the protected resource metadata of RFC 9728 ([`resource_metadata`]), names the MCP URL,
//!   the bearer method, the scopes and the authorization server (the instance itself, whose metadata is at
//!   `/.well-known/oauth-authorization-server`, RFC 8414; see `cove_core::oauth`).
//! - **Sessions belong to their credentials**: a request on a session opened with other credentials (or
//!   with none) is answered `404`, like an unknown session.
//!
//! [`ScopeFilter`] decides which tools exist for the actor; the services still decide every call.

use std::borrow::Cow;

use axum::response::{IntoResponse, Response};
use cove_core::{Access, Actor, Ctx, Error, Scope, ScopeCategory};
use http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};

use crate::config::McpConfig;
use crate::http::MCP_PATH;
use crate::registry::{BoxFuture, Effect, ToolSpec};
use crate::server::SERVER_NAME;
use crate::session::{RequestScope, ToolFilter};

/// The path of the protected resource metadata of the MCP endpoint (RFC 9728), relative to the base URL.
/// It is also served at this path followed by [`MCP_PATH`], where clients that derive it from the
/// endpoint's URL look first.
pub const RESOURCE_METADATA_PATH: &str = "/.well-known/oauth-protected-resource";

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

    /// `403 Forbidden` with `error="insufficient_scope"`: the token is valid but lacks scopes the call
    /// needs. `scope` is what a new authorization should ask for (the token's scopes and the missing one,
    /// space-separated); the challenge names the protected resource metadata like a `401` does. The MCP
    /// authorization specification (revision 2025-11-25, "Scope challenge handling") describes the
    /// step-up flow a client runs on it.
    pub(crate) fn insufficient_scope(scope: &str, metadata_url: &str) -> Rejection {
        let metadata_url = metadata_url.replace(['"', '\\'], "");
        Rejection {
            status: StatusCode::FORBIDDEN,
            challenge: Some(Cow::Owned(format!(
                "Bearer error=\"insufficient_scope\", scope=\"{scope}\", resource_metadata=\"{metadata_url}\""
            ))),
            message: Cow::Borrowed("the access token lacks the scope this call needs"),
        }
    }

    /// `401` for an anonymous request to an instance that requires signing in.
    pub(crate) fn sign_in_required() -> Rejection {
        Rejection::unauthorized(
            "Bearer",
            "this instance requires signing in: connect with `Authorization: Bearer <access token>`",
        )
    }

    /// The status.
    pub fn status_code(&self) -> StatusCode {
        self.status
    }

    /// The challenge of a `401` with the pointer to the protected resource metadata added.
    pub(crate) fn with_resource_metadata(mut self, url: &str) -> Rejection {
        if self.status == StatusCode::UNAUTHORIZED {
            let parameter = format!("resource_metadata=\"{}\"", url.replace(['"', '\\'], ""));
            let challenge = match self.challenge.as_deref() {
                None | Some("Bearer") => format!("Bearer {parameter}"),
                Some(challenge) => format!("{challenge}, {parameter}"),
            };
            self.challenge = Some(Cow::Owned(challenge));
        }
        self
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
            // A token is bound to the resource it was issued for (RFC 8707): this endpoint accepts those
            // bound to it, and those bound to no resource (made by hand), and refuses any other.
            let resource = cove_core::oauth::mcp_resource(&ctx.base_url());
            match cove_core::tokens::authenticate_token_for(ctx, token, &resource).await {
                Ok(actor) => Ok(actor),
                Err(Error::Unauthenticated) => Err(Rejection::unauthorized(
                    "Bearer error=\"invalid_token\"",
                    "the access token is unknown, expired, revoked or was issued for another resource",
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

/// Admits the tools a connection's actor may use, by its kind, its token's scopes and read-only flag
/// (E03.4). Always on: [`Mcp::builder`](crate::Mcp::builder) installs it.
///
/// | Actor | Sees |
/// |---|---|
/// | `System` (stdio, local administration) | every tool |
/// | a signed-in user | every tool |
/// | a token | a tool that needs no scope, or one of whose [`ToolSpec::scopes`] the token has; a tool that mutates only with write access to one of its scope categories, and never with a read-only token |
/// | anonymous | the read tools that need no scope or a scope of a category other than `admin`: public data |
///
/// Anonymous connections are thus treated like a read-only token with the read scopes of every category
/// but `admin`. Whether the user behind a token may do what a tool does (an administrator's tool) is not
/// the filter's business: the service answers. A tool this filter refuses is missing from `tools/list` and unknown to `tools/call`,
/// which applies the filters again. Only a filter: the services still decide every call (a token
/// restricted to repositories sees the repository tools, and the services answer "not found" for every
/// other repository and leave those out of lists).
#[derive(Clone, Copy, Debug, Default)]
pub struct ScopeFilter;

impl ToolFilter for ScopeFilter {
    fn admits(&self, request: &RequestScope<'_>, tool: &ToolSpec) -> bool {
        admits(request.actor, tool)
    }
}

/// [`ScopeFilter`]'s decision.
pub(crate) fn admits(actor: &Actor, tool: &ToolSpec) -> bool {
    match actor {
        Actor::System | Actor::User(_) => true,
        Actor::Anonymous => {
            tool.effect == Effect::Read
                && (tool.scopes.is_empty()
                    || tool.scopes.iter().any(|scope| {
                        matches!(scope, Scope::Category(_, category) if *category != ScopeCategory::Admin)
                    }))
        }
        // A deploy key reaches no tool.
        Actor::DeployKey(_) => false,
        Actor::Token(token) => {
            if tool.effect.mutates() && token.read_only() {
                return false;
            }
            tool.scopes.is_empty()
                || tool
                    .scopes
                    .iter()
                    .any(|&scope| actor.require_scope(needed(scope, tool.effect)).is_ok())
        }
    }
}

/// The scopes to ask for when `actor` calls `tool` without having what it needs: its own scopes plus the
/// one the tool needs, as the `scope` parameter writes them. `None` when scopes are not the problem (not
/// a token, a read-only token, a tool without scopes) or the token has them.
pub(crate) fn scope_step_up(actor: &Actor, tool: &ToolSpec) -> Option<String> {
    let Actor::Token(token) = actor else {
        return None;
    };
    if tool.scopes.is_empty() || (tool.effect.mutates() && token.read_only()) || admits(actor, tool) {
        return None;
    }
    let mut scopes = token.scopes();
    scopes.insert(needed(tool.scopes[0], tool.effect));
    Some(scopes.to_string().replace(',', " "))
}

/// The scope a token needs for `scope` of a tool with `effect`: write access to its category when the
/// tool mutates.
fn needed(scope: Scope, effect: Effect) -> Scope {
    match scope {
        Scope::Category(_, category) if effect.mutates() => Scope::Category(Access::Write, category),
        other => other,
    }
}

/// The scope names a token can have, as `scopes_supported` lists them: `all`, then `read:` and `write:`
/// of every category (Gitea's names).
pub fn scope_names() -> Vec<String> {
    let mut names = vec![Scope::All.to_string()];
    for category in ScopeCategory::ALL {
        for access in [Access::Read, Access::Write] {
            names.push(Scope::Category(access, category).to_string());
        }
    }
    names
}

/// The URL of the MCP endpoint: the resource of the metadata, from the base URL.
pub(crate) fn resource_url(config: &McpConfig) -> String {
    format!("{}{MCP_PATH}", config.base_url.trim_end_matches('/'))
}

/// The URL of the protected resource metadata, as `resource_metadata` of a challenge names it.
pub(crate) fn resource_metadata_url(config: &McpConfig) -> String {
    format!(
        "{}{RESOURCE_METADATA_PATH}",
        config.base_url.trim_end_matches('/')
    )
}

/// The protected resource metadata of the MCP endpoint (RFC 9728, as the MCP authorization
/// specification of revision 2025-11-25 asks): the resource, bearer tokens in the `Authorization`
/// header, the scope names and the authorization server: the instance's own OAuth 2.1 server (M18). Users
/// can still create access tokens by hand.
pub fn resource_metadata(config: &McpConfig) -> Value {
    json!({
        "resource": resource_url(config),
        "authorization_servers": [cove_core::oauth::issuer(&config.base_url)],
        "resource_name": SERVER_NAME,
        "bearer_methods_supported": ["header"],
        "scopes_supported": scope_names(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(effect: Effect, scopes: &'static [Scope]) -> ToolSpec {
        ToolSpec {
            name: "t",
            title: "T",
            description: "T.",
            toolset: "t",
            effect,
            open_world: false,
            scopes,
            budget: crate::Budget::DEFAULT,
        }
    }

    const READ_REPOSITORY: Scope = Scope::Category(Access::Read, ScopeCategory::Repository);
    const READ_ADMIN: Scope = Scope::Category(Access::Read, ScopeCategory::Admin);

    #[test]
    fn anonymous_sees_read_tools_on_public_data_and_system_everything() {
        let write = Effect::Write { idempotent: false };
        for (tool, anonymous) in [
            (spec(Effect::Read, &[]), true),
            (spec(Effect::Read, &[READ_REPOSITORY]), true),
            (spec(Effect::Read, &[READ_ADMIN]), false),
            (spec(Effect::Read, &[READ_ADMIN, READ_REPOSITORY]), true),
            (spec(Effect::Read, &[Scope::All]), false),
            (spec(write, &[]), false),
            (spec(write, &[READ_REPOSITORY]), false),
        ] {
            assert_eq!(admits(&Actor::Anonymous, &tool), anonymous, "{tool:?}");
            assert!(admits(&Actor::System, &tool), "{tool:?}");
        }
        assert_eq!(
            needed(READ_REPOSITORY, write),
            Scope::Category(Access::Write, ScopeCategory::Repository)
        );
        assert_eq!(needed(READ_REPOSITORY, Effect::Read), READ_REPOSITORY);
    }

    #[test]
    fn challenges_point_to_the_metadata() {
        let url = "https://git.example.org/.well-known/oauth-protected-resource";
        let challenge = |rejection: Rejection| rejection.with_resource_metadata(url).challenge;
        assert_eq!(
            challenge(Rejection::sign_in_required()).as_deref(),
            Some("Bearer resource_metadata=\"https://git.example.org/.well-known/oauth-protected-resource\"")
        );
        assert_eq!(
            challenge(Rejection::unauthorized("Bearer error=\"invalid_token\"", "no")).as_deref(),
            Some(
                "Bearer error=\"invalid_token\", resource_metadata=\"https://git.example.org/.well-known/oauth-protected-resource\""
            )
        );
        assert_eq!(
            challenge(Rejection::status(StatusCode::TOO_MANY_REQUESTS, "slow")),
            None
        );
    }

    #[test]
    fn the_metadata_names_the_resource_and_every_scope() {
        let config = McpConfig::new("https://git.example.org/forge/");
        let metadata = resource_metadata(&config);
        assert_eq!(metadata["resource"], "https://git.example.org/forge/mcp");
        assert_eq!(
            resource_metadata_url(&config),
            "https://git.example.org/forge/.well-known/oauth-protected-resource"
        );
        assert_eq!(metadata["bearer_methods_supported"], json!(["header"]));
        assert_eq!(
            metadata["authorization_servers"],
            json!(["https://git.example.org/forge"])
        );
        let names = scope_names();
        assert_eq!(names.len(), 1 + 2 * ScopeCategory::ALL.len());
        assert_eq!(names[..3], ["all", "read:activitypub", "write:activitypub"]);
        for name in &names {
            assert_eq!(cove_core::Scopes::parse(name).unwrap().to_string(), *name);
        }
        assert_eq!(metadata["scopes_supported"], json!(names));
    }
}
