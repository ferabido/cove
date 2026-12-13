//! The two-factor policy tool (E04.8) through an MCP client.

mod support;

use cove_core::instance;
use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn administrators_set_the_two_factor_policy() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let root_token = create_token(ctx, "root", "all").await;
    let alice_token = create_token(ctx, "alice", "all").await;
    let url = server.url("/mcp?toolsets=admin");

    // Users who are not administrators do not even see the tool, and cannot call it.
    let alice = connect(&url, Some(&alice_token)).await;
    let error = alice
        .call("set_two_factor_policy", json!({ "require": true }))
        .await
        .unwrap_err();
    assert!(
        matches!(error["code"].as_str(), Some("forbidden" | "not_found")),
        "{error}"
    );
    alice.close().await;
    assert!(
        !instance::get_instance_settings(ctx, &cove_core::Actor::System)
            .await
            .unwrap()
            .require_two_factor
    );

    let root = connect(&url, Some(&root_token)).await;
    let on = root
        .call("set_two_factor_policy", json!({ "require": true }))
        .await
        .unwrap();
    assert_eq!(on["require_two_factor"], true);
    assert!(
        instance::get_instance_settings(ctx, &cove_core::Actor::System)
            .await
            .unwrap()
            .require_two_factor
    );
    let off = root
        .call("set_two_factor_policy", json!({ "require": false }))
        .await
        .unwrap();
    assert_eq!(off["require_two_factor"], false);
    root.close().await;
    server.shutdown().await;
}
