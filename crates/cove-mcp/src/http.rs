//! The endpoint `/mcp` with the streamable HTTP transport (`rmcp`'s server, in session mode).
//!
//! In front of it a guard authenticates every request ([`crate::Authenticator`]), reads the toolsets a
//! new session asks for and limits the open sessions; `rmcp` then checks the `Origin` (browsers from
//! other sites are refused, clients without an `Origin` pass), the protocol version header and the body
//! size, and runs one [`McpSession`] per session.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, Method, StatusCode, header};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::sync::Mutex;

use crate::auth::Authenticated;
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
}

impl Mcp {
    /// The routes of the endpoint ([`MCP_PATH`]), for the HTTP server of the instance. Call
    /// [`Mcp::shutdown`] before the HTTP server drains its connections.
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
        };
        Router::new()
            .route_service(MCP_PATH, service)
            .layer(middleware::from_fn_with_state(guard, guard_request))
    }
}

/// Authenticates the request, reads the toolsets of a new session and keeps the number of sessions within
/// the limit.
async fn guard_request(State(guard): State<Guard>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let actor = match guard
        .mcp
        .authenticator()
        .authenticate(guard.mcp.ctx(), &parts)
        .await
    {
        Ok(actor) => actor,
        Err(rejection) => return rejection.into_response(),
    };
    let opens_session = parts.method == Method::POST && !parts.headers.contains_key(SESSION_HEADER);
    if opens_session {
        match requested_toolsets(guard.mcp.registry(), &parts) {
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
    let open = guard.sessions.sessions.read().await.len();
    let limit = guard.mcp.config().max_sessions;
    if open >= limit {
        tracing::warn!(open, limit, "MCP session refused: too many sessions");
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
    next.run(request).await
}

/// The toolsets a request that opens a session asks for: the query parameter `toolsets` and the header
/// `X-MCP-Toolsets` together (names separated by commas, see [`Registry::select_toolsets`]). `None` when
/// it names none: the session starts with the default toolsets.
fn requested_toolsets(
    registry: &Registry,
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
        .select_toolsets(&text)
        .map(Some)
        .map_err(|error: UnknownToolset| format!("MCP toolsets: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Toolset;

    fn registry() -> Registry {
        let mut registry = Registry::new();
        for (name, default) in [("instance", true), ("users", false), ("repositories", false)] {
            registry.toolset(Toolset {
                name,
                title: "T",
                description: "D.",
                default,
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
        let choice = |uri: &str, headers: &[&str]| names(requested_toolsets(&registry, &parts(uri, headers)));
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
        let error = requested_toolsets(&registry, &parts("/mcp?toolsets=nope", &[])).unwrap_err();
        assert!(
            error.starts_with("MCP toolsets: unknown toolset `nope`"),
            "{error}"
        );
    }
}
