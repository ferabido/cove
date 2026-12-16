//! An MCP client for tests: rmcp's streamable HTTP client with a bearer token, tool calls that return the
//! structured result or the tool error, and the notifications the server sent (`list_changed`, progress,
//! logs). Start one with [`TestServer::mcp`](crate::TestServer::mcp) or [`McpClient::connect`].
//!
//! Which tools the tests call is checked statically, see `docs/dev/testing.md` ("Every tool is called").

use std::sync::{Arc, Mutex};
use std::time::Duration;

#[allow(deprecated)]
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
    LoggingMessageNotificationParam, ProgressNotificationParam, ProtocolVersion, Tool,
};
use rmcp::service::{NotificationContext, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, RoleClient, ServiceError, ServiceExt};
use serde_json::{Value, json};

pub use rmcp;

/// What the client received besides responses.
#[derive(Debug, Default)]
pub struct Seen {
    /// Progress notifications.
    pub progress: Vec<ProgressNotificationParam>,
    /// Log messages: their data.
    pub logs: Vec<Value>,
    /// `notifications/tools/list_changed` received.
    pub tool_list_changed: usize,
    /// The URIs of `notifications/resources/updated` received, in order.
    pub resource_updates: Vec<String>,
}

/// The client handler: records notifications for [`McpClient`].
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
        params: LoggingMessageNotificationParam,
        _: NotificationContext<RoleClient>,
    ) {
        self.seen.lock().unwrap().logs.push(params.data);
    }

    async fn on_resource_updated(
        &self,
        params: rmcp::model::ResourceUpdatedNotificationParam,
        _: NotificationContext<RoleClient>,
    ) {
        self.seen.lock().unwrap().resource_updates.push(params.uri);
    }

    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.seen.lock().unwrap().tool_list_changed += 1;
    }
}

/// A connected MCP client.
pub struct McpClient {
    /// The rmcp service, for requests the helpers do not cover.
    pub service: RunningService<RoleClient, Recorder>,
    seen: Arc<Mutex<Seen>>,
}

/// The client info the test client sends: protocol revision 2025-11-25, like Claude Code and the inspector.
pub fn client_info() -> ClientConfig {
    let mut info = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("cove-test", "1.0"),
    );
    info.protocol_version = ProtocolVersion::V_2025_11_25;
    info
}

impl McpClient {
    /// Connects to the MCP endpoint at `url`, with a bearer token when given; panics on failure.
    pub async fn connect(url: &str, token: Option<&str>) -> McpClient {
        Self::try_connect(url, token)
            .await
            .expect("connect to the MCP endpoint")
    }

    /// Connects, returning the error as text.
    pub async fn try_connect(url: &str, token: Option<&str>) -> Result<McpClient, String> {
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
        Ok(McpClient { service, seen })
    }

    /// Calls a tool: `Ok` is the structured content of the result, `Err` the `error` object of a tool
    /// error (`{"code", "message", ...}`). Panics on a protocol error.
    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value, Value> {
        let result = self.call_raw(name, arguments).await;
        if result.is_error == Some(true) {
            Err(error_of(&result))
        } else {
            Ok(structured(&result).clone())
        }
    }

    /// Calls a tool and returns the whole result; panics on a protocol error.
    pub async fn call_raw(&self, name: &str, arguments: Value) -> CallToolResult {
        self.try_call_raw(name, arguments).await.expect("tools/call")
    }

    /// Calls a tool; protocol errors are returned.
    pub async fn try_call_raw(&self, name: &str, arguments: Value) -> Result<CallToolResult, ServiceError> {
        let Value::Object(arguments) = arguments else {
            panic!("arguments are an object");
        };
        self.service
            .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(arguments))
            .await
    }

    /// The tools listed for this connection (all pages).
    pub async fn list_tools(&self) -> Vec<Tool> {
        self.service.list_all_tools().await.expect("tools/list")
    }

    /// The names of the tools listed for this connection.
    pub async fn tool_names(&self) -> Vec<String> {
        self.list_tools()
            .await
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect()
    }

    /// The toolsets of this session as `list_toolsets` reports them.
    pub async fn toolsets(&self) -> Result<Value, Value> {
        self.call("list_toolsets", json!({})).await
    }

    /// Enables a toolset for this session (`enable_toolset`).
    pub async fn enable_toolset(&self, name: &str) -> Result<Value, Value> {
        self.call("enable_toolset", json!({ "name": name })).await
    }

    /// The number of `tools/list_changed` notifications received so far.
    pub fn tool_list_changed(&self) -> usize {
        self.seen.lock().unwrap().tool_list_changed
    }

    /// Waits until at least `count` `tools/list_changed` notifications have arrived; panics after 5 s.
    pub async fn wait_tool_list_changed(&self, count: usize) {
        for _ in 0..100 {
            if self.tool_list_changed() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "expected {count} tools/list_changed notifications, got {}",
            self.tool_list_changed()
        );
    }

    /// The URIs of the `notifications/resources/updated` received so far.
    pub fn resource_updates(&self) -> Vec<String> {
        self.seen.lock().unwrap().resource_updates.clone()
    }

    /// Waits until at least `count` resource update notifications have arrived; panics after 5 s.
    pub async fn wait_resource_updates(&self, count: usize) {
        for _ in 0..100 {
            if self.resource_updates().len() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "expected {count} resource update notifications, got {:?}",
            self.resource_updates()
        );
    }

    /// The progress notifications received so far.
    pub fn progress(&self) -> Vec<ProgressNotificationParam> {
        self.seen.lock().unwrap().progress.clone()
    }

    /// The log message data received so far.
    pub fn logs(&self) -> Vec<Value> {
        self.seen.lock().unwrap().logs.clone()
    }

    /// Closes the session.
    pub async fn close(self) {
        let _ = self.service.cancel().await;
    }
}

/// The structured content of a successful result; panics on an error result.
#[track_caller]
pub fn structured(result: &CallToolResult) -> &Value {
    assert_ne!(result.is_error, Some(true), "the call failed: {}", text(result));
    result.structured_content.as_ref().expect("structured content")
}

/// The `error` object of an error result; panics on a success.
#[track_caller]
pub fn error_of(result: &CallToolResult) -> Value {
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
