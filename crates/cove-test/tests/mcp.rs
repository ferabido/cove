//! The MCP client of the harness (`TestServer::mcp`).

use cove_test::TestServer;
use serde_json::json;

#[tokio::test]
async fn the_mcp_client_lists_tools_and_returns_results_or_tool_errors() {
    let server = TestServer::start().await;
    // The users toolset is not on by default: ask for it in the URL.
    let client = cove_test::McpClient::connect(&server.url("/mcp?toolsets=users"), None).await;

    let names = client.tool_names().await;
    assert!(names.iter().any(|name| name == "list_users"), "{names:?}");
    assert_eq!(client.list_tools().await.len(), names.len());

    let page = client.call("list_users", json!({})).await.expect("a result");
    assert!(page["items"].is_array(), "{page}");
    let error = client
        .call("get_user", json!({ "user": "nobody" }))
        .await
        .expect_err("a tool error");
    assert!(error["code"].is_string(), "{error}");
    assert_eq!(client.tool_list_changed(), 0);

    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn a_bad_token_cannot_connect() {
    let server = TestServer::start().await;
    let failed = cove_test::McpClient::try_connect(&server.url("/mcp"), Some("not-a-token")).await;
    assert!(failed.is_err());
    server.shutdown().await;
}
