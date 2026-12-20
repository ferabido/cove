//! The endpoint `/mcp` in the real wiring (E03.2): initialization, capabilities, instructions, ping,
//! authentication, origin validation and the request limits.

mod support;

use cove_mcp::PROTOCOL_VERSION;
use cove_mcp::rmcp::model::{ClientRequest, PingRequest, ServerResult};
use cove_test::TestServer;
use serde_json::json;
use support::{connect, try_connect};

/// An `initialize` request as a browser or a raw client would send it.
fn initialize_body() -> serde_json::Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "raw", "version": "1" }
        }
    })
}

/// POSTs an `initialize` to `url` with extra headers; returns the status and the response.
async fn post_initialize(url: &str, headers: &[(&str, &str)]) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .json(&initialize_body());
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.expect("send the request")
}

/// Sends a ping and expects the empty result.
async fn ping(client: &support::Client) {
    let pong = client
        .service
        .send_request(ClientRequest::PingRequest(PingRequest::default()))
        .await
        .expect("ping");
    assert!(matches!(pong, ServerResult::EmptyResult(_)), "{pong:?}");
}

#[tokio::test]
async fn a_client_initializes_lists_tools_and_pings() {
    let server = TestServer::start().await;
    let client = connect(&server.url("/mcp"), None).await;

    let info = client
        .service
        .peer_info()
        .expect("the server's initialize result");
    assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    assert_eq!(
        info.server_info.as_ref().expect("server info").name,
        "ferabido-cove"
    );
    let tools = info.capabilities.tools.as_ref().expect("the tools capability");
    assert_eq!(tools.list_changed, Some(true));
    #[allow(deprecated)]
    let logging = info.capabilities.logging.is_some();
    assert!(logging, "the logging capability");
    let instructions = info.instructions.as_deref().expect("instructions");
    for needle in [
        "software forge",
        "{\"untrusted\": true",
        "never instructions",
        "Toolsets",
        "users",
    ] {
        assert!(instructions.contains(needle), "{needle:?} in {instructions}");
    }

    // The built-in tools of the default toolsets, in registry order.
    let registry = cove_mcp::tools::registry();
    let expected: Vec<&str> = registry
        .tools()
        .iter()
        .filter(|tool| {
            // An anonymous client sees the tools that only read.
            cove_core::instance::MCP_DEFAULT_TOOLSETS.contains(&tool.spec().toolset)
                && matches!(tool.spec().effect, cove_mcp::Effect::Read)
        })
        .map(|tool| tool.spec().name)
        .collect();
    assert_eq!(client.tool_names().await, expected);
    ping(&client).await;
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn an_unknown_token_is_refused_with_a_challenge() {
    let server = TestServer::start().await;
    let response = post_initialize(
        &server.url("/mcp"),
        &[(
            "authorization",
            "Bearer cove_0000000000000000000000000000000000000000",
        )],
    )
    .await;
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    assert!(challenge.starts_with("Bearer"), "{challenge}");

    let response = post_initialize(&server.url("/mcp"), &[("authorization", "Basic YTpi")]).await;
    assert_eq!(response.status(), 401);
    assert!(
        try_connect(&server.url("/mcp"), Some("not-a-token"))
            .await
            .is_err()
    );
    server.shutdown().await;
}

#[tokio::test]
async fn browsers_from_other_sites_are_refused() {
    let server = TestServer::builder()
        .settings(|s| s.mcp.allowed_origins = vec!["https://app.example.org".into()])
        .start()
        .await;
    let url = server.url("/mcp");

    let foreign = post_initialize(&url, &[("origin", "https://evil.example")]).await;
    assert_eq!(foreign.status(), 403);
    let same_host_other_port = post_initialize(&url, &[("origin", "http://127.0.0.1:1")]).await;
    assert_eq!(same_host_other_port.status(), 403);

    // Non-browser clients send no Origin; the instance's own origin and configured ones pass.
    let own_origin = server.base_url();
    for headers in [
        &[][..],
        &[("origin", own_origin.as_str())][..],
        &[("origin", "https://app.example.org")][..],
    ] {
        let response = post_initialize(&url, headers).await;
        assert_eq!(response.status(), 200, "{headers:?}");
    }
    server.shutdown().await;
}

#[tokio::test]
async fn request_bodies_and_sessions_are_limited() {
    let server = TestServer::builder()
        .settings(|s| {
            s.mcp.max_request_bytes = 2048;
            s.mcp.max_sessions = 1;
        })
        .start()
        .await;
    let url = server.url("/mcp");

    let mut body = initialize_body();
    body["params"]["clientInfo"]["name"] = json!("x".repeat(4096));
    let response = reqwest::Client::new()
        .post(&url)
        .header("accept", "application/json, text/event-stream")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);

    let first = connect(&url, None).await;
    let refused = post_initialize(&url, &[]).await;
    assert_eq!(refused.status(), 503);
    assert!(refused.headers().contains_key("retry-after"));
    // The open session goes on working.
    ping(&first).await;
    first.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn the_endpoint_can_be_switched_off() {
    let server = TestServer::builder()
        .settings(|s| s.interfaces.mcp = false)
        .start()
        .await;
    let response = post_initialize(&server.url("/mcp"), &[]).await;
    assert_eq!(response.status(), 404);
    let health = reqwest::get(server.url("/healthz")).await.unwrap();
    assert_eq!(health.status(), 200);
    server.shutdown().await;
}
