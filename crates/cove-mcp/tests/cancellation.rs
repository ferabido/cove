//! Cancellation, deadlines, progress and log messages of tool calls (E03.2): a test-only tool waits in
//! a library call (`cove_core::testing::wait_for_cancel`) that ends only through its `Cancel` token.

mod support;

use std::time::{Duration, Instant};

use cove_core::testing::{self, CancelProbe};
use cove_mcp::rmcp::model::{CallToolRequest, CallToolRequestParams, ClientRequest};
use cove_mcp::rmcp::service::PeerRequestOptions;
use cove_mcp::{Budget, Effect, LogLevel, Registry, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use cove_test::TestServer;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use support::{connect, create_token, create_user, mcp_with, serve};

const TEST: Toolset = Toolset {
    name: "test",
    title: "Test",
    description: "Tools of the tests.",
};

fn wait_spec(name: &'static str, effect: Effect) -> ToolSpec {
    ToolSpec {
        name,
        title: "Wait for cancellation",
        description: "Waits in a library call until it is cancelled.",
        toolset: "test",
        effect,
        open_world: false,
        scopes: &[],
        budget: Budget::DEFAULT,
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoInput {}

#[derive(Debug, Serialize, JsonSchema)]
struct Done {
    done: bool,
}

impl ToolOutput for Done {}

/// A registry with `wait_read` (a query) and `wait_write` (a command), both reporting to `probe`.
fn registry(probe: &CancelProbe) -> Registry {
    let mut registry = Registry::new();
    registry.toolset(TEST);
    for (name, effect) in [
        ("wait_read", Effect::Read),
        ("wait_write", Effect::Write { idempotent: true }),
    ] {
        let probe = probe.clone();
        registry.add(wait_spec(name, effect), move |call: ToolCall, _: NoInput| {
            let probe = probe.clone();
            async move {
                call.progress(0.0, Some(1.0), "waiting").await;
                call.log(LogLevel::Warning, "waiting for cancellation").await;
                testing::wait_for_cancel(call.ctx(), call.actor(), probe).await?;
                Ok::<_, ToolError>(Done { done: true })
            }
        });
    }
    registry
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < until, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn cancelling_a_call_stops_the_library_call() {
    let server = TestServer::start().await;
    let probe = CancelProbe::new();
    let mcp = mcp_with(server.services(), registry(&probe), Duration::from_secs(60));
    let (url, _task) = serve(&mcp).await;
    let client = connect(&format!("{url}?toolsets=test"), None).await;

    let request =
        ClientRequest::CallToolRequest(CallToolRequest::new(CallToolRequestParams::new("wait_read")));
    let handle = client
        .service
        .send_cancellable_request(request, PeerRequestOptions::no_options())
        .await
        .expect("send tools/call");
    eventually("the library call started", || probe.started()).await;
    assert!(!probe.cancelled());
    handle
        .cancel(Some("test".into()))
        .await
        .expect("send notifications/cancelled");
    eventually("the library call saw its Cancel token", || probe.cancelled()).await;

    // Progress and the log message arrived while the call ran (notifications travel on their own, so wait).
    eventually("the progress and the log message arrived", || {
        !client.progress().is_empty() && !client.logs().is_empty()
    })
    .await;
    let progress = client.progress();
    assert_eq!(progress.len(), 1, "{progress:?}");
    assert_eq!(progress[0].message.as_deref(), Some("waiting"));
    assert_eq!(client.logs(), [json!("waiting for cancellation")]);
    client.close().await;
    mcp.shutdown();
    server.shutdown().await;
}

#[tokio::test]
async fn the_call_timeout_becomes_the_deadline_of_the_library_call() {
    let server = TestServer::start().await;
    let probe = CancelProbe::new();
    let mcp = mcp_with(server.services(), registry(&probe), Duration::from_secs(1));
    let (url, _task) = serve(&mcp).await;
    let client = connect(&format!("{url}?toolsets=test"), None).await;

    // A query is stopped at its deadline.
    let started = Instant::now();
    let error = support::error(&client.call_raw("wait_read", json!({})).await);
    assert_eq!(error["code"], "deadline_exceeded", "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    eventually("the library call saw its Cancel token", || probe.cancelled()).await;

    // A command is not dropped half-way: the services see the deadline and stop their library call,
    // and the tool answers with their error.
    let probe_write = CancelProbe::new();
    let mcp = mcp_with(server.services(), registry(&probe_write), Duration::from_secs(1));
    let (url, _task) = serve(&mcp).await;
    // Anonymous connections see read tools only (E03.4): the command needs a token.
    create_user(server.services(), "writer", None, false).await;
    let token = create_token(server.services(), "writer", "write:repository").await;
    let writer = connect(&format!("{url}?toolsets=test"), Some(&token)).await;
    let started = Instant::now();
    let error = support::error(&writer.call_raw("wait_write", json!({})).await);
    assert_eq!(error["code"], "deadline_exceeded", "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    eventually("the library call saw its Cancel token", || {
        probe_write.cancelled()
    })
    .await;
    client.close().await;
    writer.close().await;
    server.shutdown().await;
}
