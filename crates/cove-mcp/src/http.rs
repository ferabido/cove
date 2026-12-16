//! The endpoint `/mcp` with the streamable HTTP transport (`rmcp`'s server, in session mode), and the
//! protected resource metadata beside it (`/.well-known/oauth-protected-resource`).
//!
//! In front of the endpoint a guard authenticates every request ([`crate::Authenticator`]), refuses
//! anonymous requests when the instance requires signing in, keeps every session to the credentials that
//! opened it, reads the toolsets a new session asks for and limits the open sessions (see `auth.rs`);
//! `rmcp` then checks the `Origin` (browsers from other sites are refused, clients without an `Origin`
//! pass), the protocol version header and the body size, and runs one [`McpSession`](crate::McpSession)
//! per session.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_core::{Actor, ActorRef};
use http::{HeaderValue, Method, StatusCode, header};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::sync::Mutex;

use crate::auth::{
    Authenticated, RESOURCE_METADATA_PATH, Rejection, resource_metadata, resource_metadata_url, scope_step_up,
};
use crate::registry::{Registry, UnknownToolset};
use crate::server::{Caller, Mcp};

/// The path of the endpoint.
pub const MCP_PATH: &str = "/mcp";

/// The header naming the session of a request.
const SESSION_HEADER: &str = "mcp-session-id";

/// The header with the toolsets a new session asks for (like the query parameter `toolsets`).
pub const TOOLSETS_HEADER: &str = "x-mcp-toolsets";

/// The query parameter with the toolsets a new session asks for.
const TOOLSETS_PARAMETER: &str = "toolsets";

/// The toolsets the `initialize` request of a new session asked for, checked against the registry;
/// [`McpSession`](crate::McpSession) applies them.
#[derive(Clone, Debug)]
pub(crate) struct ToolsetChoice(pub(crate) BTreeSet<&'static str>);

/// How often an open event stream gets a keep-alive comment.
const SSE_KEEP_ALIVE: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct Guard {
    mcp: Mcp,
    sessions: Arc<LocalSessionManager>,
    /// Held while a new session is created, so the limit is exact.
    creating: Arc<Mutex<()>>,
    /// Who opened each open session: its requests must come from the same identity.
    owners: Arc<std::sync::Mutex<HashMap<Arc<str>, ActorRef>>>,
}

impl Guard {
    /// The identity that opened the session `id`, if the guard knows it.
    fn owner(&self, id: &str) -> Option<ActorRef> {
        self.owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .copied()
    }
}

impl Mcp {
    /// The routes of the endpoint ([`MCP_PATH`]) and of its protected resource metadata
    /// ([`RESOURCE_METADATA_PATH`](crate::RESOURCE_METADATA_PATH)), for the HTTP server of the instance.
    /// Call [`Mcp::shutdown`] before the HTTP server drains its connections.
    pub fn router(&self) -> Router {
        let config = self.config();
        let mut sessions = LocalSessionManager::default();
        sessions.session_config.keep_alive = Some(config.session_idle);
        let sessions = Arc::new(sessions);
        let transport = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(true)
            .with_sse_keep_alive(Some(SSE_KEEP_ALIVE))
            .with_max_request_body_bytes(config.max_request_bytes)
            .with_allowed_origins(config.origins())
            .enforce_origin_validation()
            // The Host header is not checked: an instance answers under the names its operator gives
            // it. Browsers on other sites are stopped by the Origin check; everything else needs a token.
            .disable_allowed_hosts()
            .with_cancellation_token(self.shutdown_token().child_token());
        let factory = self.clone();
        let service = StreamableHttpService::new(
            move || Ok(factory.session(Caller::PerRequest)),
            Arc::clone(&sessions),
            transport,
        );
        let guard = Guard {
            mcp: self.clone(),
            sessions,
            creating: Arc::new(Mutex::new(())),
            owners: Arc::default(),
        };
        let metadata = Arc::new(resource_metadata(config).to_string());
        let serve_metadata = move || {
            let metadata = Arc::clone(&metadata);
            async move {
                (
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        // A public document: browser clients on other sites may read it.
                        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                        (header::CACHE_CONTROL, "max-age=3600"),
                    ],
                    metadata.as_str().to_owned(),
                )
            }
        };
        Router::new()
            .route_service(MCP_PATH, service)
            .layer(middleware::from_fn_with_state(guard, guard_request))
            // Outside the guard: the metadata is what an unauthenticated client reads first.
            .route(RESOURCE_METADATA_PATH, get(serve_metadata.clone()))
            .route(
                &format!("{RESOURCE_METADATA_PATH}{MCP_PATH}"),
                get(serve_metadata),
            )
    }
}

/// Authenticates the request, keeps sessions to their credentials, reads the toolsets of a new session
/// and keeps the number of sessions within the limit.
async fn guard_request(State(guard): State<Guard>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let mcp = &guard.mcp;
    let metadata_url = resource_metadata_url(mcp.config());
    let actor = match mcp.authenticator().authenticate(mcp.ctx(), &parts).await {
        Ok(actor) => actor,
        Err(rejection) => return rejection.with_resource_metadata(&metadata_url).into_response(),
    };
    // Anonymous connections only where anonymous visitors may see something at all.
    if actor == Actor::Anonymous && cove_core::instance::require_sign_in(mcp.ctx()) {
        return Rejection::sign_in_required()
            .with_resource_metadata(&metadata_url)
            .into_response();
    }
    let identity = actor.reference();
    let session = parts
        .headers
        .get(SESSION_HEADER)
        .map(|value| value.to_str().unwrap_or_default().to_owned());
    if let Some(session) = &session
        && guard.owner(session).is_some_and(|owner| owner != identity)
    {
        // Another token (or none) on someone's session: as if the session did not exist.
        tracing::info!("MCP request refused: the session was opened with other credentials");
        return (StatusCode::NOT_FOUND, "Not Found: Session not found").into_response();
    }
    // A tool call a valid token cannot make for lack of scope is answered `403 insufficient_scope`, with
    // the scopes to ask for, so the client can ask the user for more (the specification's step-up flow).
    // Only the request's own JSON is read; the body goes on unchanged.
    let body = if parts.method == Method::POST && matches!(actor, Actor::Token(_)) {
        match refuse_missing_scope(mcp, &actor, &metadata_url, body).await {
            Ok(body) => body,
            Err(response) => return response,
        }
    } else {
        body
    };
    let opens_session = parts.method == Method::POST && session.is_none();
    if opens_session {
        let defaults = mcp
            .registry()
            .default_toolsets(&cove_core::instance::mcp_default_toolsets(mcp.ctx()));
        match requested_toolsets(mcp.registry(), &defaults, &parts) {
            Ok(Some(toolsets)) => {
                parts.extensions.insert(ToolsetChoice(toolsets));
            }
            Ok(None) => {}
            Err(message) => return (StatusCode::BAD_REQUEST, format!("{message}\n")).into_response(),
        }
    }
    parts.extensions.insert(Authenticated(actor));
    let request = Request::from_parts(parts, body);
    if !opens_session {
        return next.run(request).await;
    }
    let _creating = guard.creating.lock().await;
    let open: Vec<Arc<str>> = guard.sessions.sessions.read().await.keys().cloned().collect();
    // Forget the owners of sessions that ended (closed, idle, shut down).
    guard
        .owners
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|id, _| open.contains(id));
    let limit = mcp.config().max_sessions;
    if open.len() >= limit {
        tracing::warn!(open = open.len(), limit, "MCP session refused: too many sessions");
        let mut response = (
            StatusCode::SERVICE_UNAVAILABLE,
            "too many MCP sessions are open; try again later\n",
        )
            .into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
        return response;
    }
    let response = next.run(request).await;
    if let Some(id) = response
        .headers()
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
    {
        guard
            .owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(Arc::from(id), identity);
    }
    response
}

/// Reads the body of a `POST` by a token (at most the configured size), answers `403 insufficient_scope`
/// when it is a `tools/call` of a tool the token lacks the scope for, and otherwise hands the body back.
async fn refuse_missing_scope(
    mcp: &Mcp,
    actor: &Actor,
    metadata_url: &str,
    body: axum::body::Body,
) -> Result<axum::body::Body, Response> {
    let limit = mcp.config().max_request_bytes;
    let Ok(bytes) = axum::body::to_bytes(body, limit).await else {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "the request is too large\n").into_response());
    };
    if let Ok(message) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && message.get("method").and_then(serde_json::Value::as_str) == Some("tools/call")
        && let Some(name) = message
            .pointer("/params/name")
            .and_then(serde_json::Value::as_str)
        && let Some(tool) = mcp.registry().get(name)
        && let Some(scope) = scope_step_up(actor, tool.spec())
    {
        return Err(Rejection::insufficient_scope(&scope, metadata_url).into_response());
    }
    Ok(axum::body::Body::from(bytes))
}

/// The toolsets a request that opens a session asks for: the query parameter `toolsets` and the header
/// `X-MCP-Toolsets` together (names separated by commas, see [`Registry::select_toolsets`]). `None` when
/// it names none: the session starts with the default toolsets.
fn requested_toolsets(
    registry: &Registry,
    defaults: &BTreeSet<&'static str>,
    parts: &http::request::Parts,
) -> Result<Option<BTreeSet<&'static str>>, String> {
    let mut names = Vec::new();
    if parts.uri.query().is_some() {
        let Query(parameters) = Query::<Vec<(String, String)>>::try_from_uri(&parts.uri)
            .map_err(|_| "the query string of the MCP URL is malformed".to_owned())?;
        names.extend(
            parameters
                .into_iter()
                .filter(|(key, _)| key == TOOLSETS_PARAMETER)
                .map(|(_, value)| value),
        );
    }
    for value in parts.headers.get_all(TOOLSETS_HEADER) {
        let value = value
            .to_str()
            .map_err(|_| format!("the {TOOLSETS_HEADER} header is not text"))?;
        names.push(value.to_owned());
    }
    let text = names.join(",");
    if text.split(',').all(|name| name.trim().is_empty()) {
        return Ok(None);
    }
    registry
        .select_toolsets(&text, defaults)
        .map(Some)
        .map_err(|error: UnknownToolset| format!("MCP toolsets: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Toolset;

    fn registry() -> Registry {
        let mut registry = Registry::new();
        for name in ["instance", "users", "repositories"] {
            registry.toolset(Toolset {
                name,
                title: "T",
                description: "D.",
            });
        }
        registry
    }

    fn parts(uri: &str, headers: &[&str]) -> http::request::Parts {
        let mut request = http::Request::post(uri);
        for value in headers {
            request = request.header(TOOLSETS_HEADER, *value);
        }
        request.body(()).unwrap().into_parts().0
    }

    fn names(result: Result<Option<BTreeSet<&'static str>>, String>) -> Option<Vec<&'static str>> {
        result.unwrap().map(|set| set.into_iter().collect())
    }

    #[test]
    fn toolsets_come_from_the_query_and_the_header() {
        let registry = registry();
        let choice = |uri: &str, headers: &[&str]| {
            names(requested_toolsets(
                &registry,
                &BTreeSet::new(),
                &parts(uri, headers),
            ))
        };
        assert_eq!(choice("/mcp", &[]), None);
        assert_eq!(choice("/mcp?other=1", &[]), None);
        assert_eq!(choice("/mcp?toolsets=", &[" , "]), None, "no names: the defaults");
        assert_eq!(choice("/mcp?toolsets=users", &[]), Some(vec!["users"]));
        assert_eq!(
            choice("/mcp?toolsets=users%2Crepositories", &[]),
            Some(vec!["repositories", "users"])
        );
        assert_eq!(choice("/mcp", &["repositories"]), Some(vec!["repositories"]));
        assert_eq!(
            choice("/mcp?toolsets=users&toolsets=instance", &["repositories"]),
            Some(vec!["instance", "repositories", "users"])
        );
        let error =
            requested_toolsets(&registry, &BTreeSet::new(), &parts("/mcp?toolsets=nope", &[])).unwrap_err();
        assert!(
            error.starts_with("MCP toolsets: unknown toolset `nope`"),
            "{error}"
        );
    }
}
