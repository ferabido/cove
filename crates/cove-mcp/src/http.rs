//! The endpoint `/mcp` with the streamable HTTP transport (`rmcp`'s server, in session mode).
//!
//! In front of it a guard authenticates every request ([`crate::Authenticator`]) and limits the open
//! sessions; `rmcp` then checks the `Origin` (browsers from other sites are refused, clients without an
//! `Origin` pass), the protocol version header and the body size, and runs one [`McpSession`] per
//! session.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, Method, StatusCode, header};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::sync::Mutex;

use crate::auth::Authenticated;
use crate::server::{Caller, Mcp};

/// The path of the endpoint.
pub const MCP_PATH: &str = "/mcp";

/// The header naming the session of a request.
const SESSION_HEADER: &str = "mcp-session-id";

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

/// Authenticates the request and keeps the number of sessions within the limit.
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
    parts.extensions.insert(Authenticated(actor));
    let opens_session = parts.method == Method::POST && !parts.headers.contains_key(SESSION_HEADER);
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
