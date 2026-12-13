//! Helpers of the MCP tests: an MCP client (rmcp's, over streamable HTTP) that records the notifications
//! it receives, a server for a custom registry on a random port, and users and tokens.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser};
use cove_core::{Actor, Ctx, Scopes};
use cove_mcp::rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
    ProgressNotificationParam, ProtocolVersion,
};
use cove_mcp::rmcp::service::{NotificationContext, RunningService};
use cove_mcp::rmcp::transport::StreamableHttpClientTransport;
use cove_mcp::rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use cove_mcp::rmcp::{ClientHandler, RoleClient, ServiceExt};
use cove_mcp::{Mcp, McpConfig, Registry};
use serde_json::Value;
use tokio::task::JoinHandle;

/// What the client received besides responses.
#[derive(Debug, Default)]
pub struct Seen {
    /// Progress notifications.
    pub progress: Vec<ProgressNotificationParam>,
    /// Log messages: their data.
    pub logs: Vec<Value>,
    /// `notifications/tools/list_changed` received.
    pub tool_list_changed: usize,
}

/// A client handler that records notifications.
#[derive(Clone)]
pub struct Recorder {
    info: ClientConfig,
    seen: Arc<Mutex<Seen>>,
}

impl ClientHandler for Recorder {
    fn get_info(&self) -> ClientConfig {
        self.info.clone()
    }

    async fn on_progress(&self, params: ProgressNotificationParam, _: NotificationContext<RoleClient>) {
        self.seen.lock().unwrap().progress.push(params);
    }

    #[allow(deprecated)]
    async fn on_logging_message(
        &self,
        params: cove_mcp::rmcp::model::LoggingMessageNotificationParam,
        _: NotificationContext<RoleClient>,
    ) {
        self.seen.lock().unwrap().logs.push(params.data);
    }

    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.seen.lock().unwrap().tool_list_changed += 1;
    }
}

/// A connected client.
pub struct Client {
    pub service: RunningService<RoleClient, Recorder>,
    pub seen: Arc<Mutex<Seen>>,
}

/// The client info the test client sends: protocol revision 2025-11-25, like Claude Code and the
/// inspector.
pub fn client_info() -> ClientConfig {
    let mut info = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("cove-test", "1.0"),
    );
    info.protocol_version = ProtocolVersion::V_2025_11_25;
    info
}

/// Connects to the MCP endpoint at `url`, with a bearer token when given.
pub async fn connect(url: &str, token: Option<&str>) -> Client {
    try_connect(url, token)
        .await
        .expect("connect to the MCP endpoint")
}

/// Connects, returning the error as text.
pub async fn try_connect(url: &str, token: Option<&str>) -> Result<Client, String> {
    let mut config = StreamableHttpClientTransportConfig::with_uri(url.to_owned());
    if let Some(token) = token {
        config = config.auth_header(token);
    }
    let seen = Arc::new(Mutex::new(Seen::default()));
    let recorder = Recorder {
        info: client_info(),
        seen: Arc::clone(&seen),
    };
    let service = recorder
        .serve(StreamableHttpClientTransport::from_config(config))
        .await
        .map_err(|error| error.to_string())?;
    Ok(Client { service, seen })
}

impl Client {
    /// Calls a tool; panics on a protocol error.
    pub async fn call(&self, name: &str, arguments: Value) -> CallToolResult {
        self.try_call(name, arguments).await.expect("tools/call")
    }

    /// Calls a tool.
    pub async fn try_call(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<CallToolResult, cove_mcp::rmcp::ServiceError> {
        let Value::Object(arguments) = arguments else {
            panic!("arguments are an object");
        };
        self.service
            .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(arguments))
            .await
    }

    /// The names of the tools listed for this connection.
    pub async fn tool_names(&self) -> Vec<String> {
        self.service
            .list_all_tools()
            .await
            .expect("tools/list")
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect()
    }

    /// Closes the session.
    pub async fn close(self) {
        let _ = self.service.cancel().await;
    }
}

/// The structured content of a successful result; panics on an error result.
pub fn ok(result: &CallToolResult) -> &Value {
    assert_ne!(result.is_error, Some(true), "the call failed: {}", text(result));
    result.structured_content.as_ref().expect("structured content")
}

/// The `error` object of an error result; panics on a success.
pub fn error(result: &CallToolResult) -> Value {
    assert_eq!(
        result.is_error,
        Some(true),
        "the call succeeded: {}",
        text(result)
    );
    assert!(
        result.structured_content.is_none(),
        "error results carry no structured content"
    );
    let parsed: Value = serde_json::from_str(&text(result)).expect("the error text is JSON");
    parsed["error"].clone()
}

/// The text of the first content block.
pub fn text(result: &CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|text| text.text.clone())
        .unwrap_or_default()
}

/// A server for `mcp` on 127.0.0.1 with a random port; returns the URL of its endpoint.
pub async fn serve(mcp: &Mcp) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = mcp.router();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}{}", cove_mcp::MCP_PATH), task)
}

/// An MCP server of `registry` on the services `ctx`, with a call timeout.
pub fn mcp_with(ctx: &Ctx, registry: Registry, call_timeout: Duration) -> Mcp {
    let mut config = McpConfig::new("http://127.0.0.1:1");
    config.call_timeout = call_timeout;
    Mcp::builder(ctx.clone(), config).registry(registry).build()
}

/// Creates a user (an administrator when `admin`).
pub async fn create_user(ctx: &Ctx, name: &str, display_name: Option<&str>, admin: bool) {
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.org"),
            display_name: display_name.map(str::to_owned),
            is_admin: admin,
            ..CreateUser::default()
        },
    )
    .await
    .expect("create a user");
}

/// Creates a token of `user` with `scopes` (like `read:user`); returns its value.
pub async fn create_token(ctx: &Ctx, user: &str, scopes: &str) -> String {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(user.into()),
            name: format!("test-{scopes}"),
            scopes: Scopes::parse(scopes).expect("scopes"),
            ..CreateToken::default()
        },
    )
    .await
    .expect("create a token");
    created.secret.expose().to_owned()
}
