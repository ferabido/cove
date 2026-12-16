//! The instance settings tools (E03.21, E04.17, E14.14) through an MCP client.

mod support;

use cove_core::instance::{self, TwoFactorExternal};
use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn administrators_read_and_change_the_settings() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let root_token = create_token(ctx, "root", "all").await;
    let alice_token = create_token(ctx, "alice", "all").await;
    let url = server.url("/mcp?toolsets=admin");

    let alice = connect(&url, Some(&alice_token)).await;
    for (tool, arguments) in [
        ("get_instance_settings", json!({})),
        (
            "update_instance_settings",
            json!({ "max_repositories_per_user": 3 }),
        ),
    ] {
        let error = alice.call(tool, arguments).await.unwrap_err();
        assert!(
            matches!(error["code"].as_str(), Some("forbidden" | "not_found")),
            "{error}"
        );
    }
    alice.close().await;

    let root = connect(&url, Some(&root_token)).await;
    let settings = root.call("get_instance_settings", json!({})).await.unwrap();
    assert_eq!(
        settings["mcp_default_toolsets"],
        json!(["instance", "repositories", "code", "pulls"])
    );
    assert_eq!(settings["two_factor_external"], "password");
    assert_eq!(settings["max_repositories_per_user"], 0);

    let changed = root
        .call(
            "update_instance_settings",
            json!({
                "mcp_default_toolsets": ["pulls", "issues", "pulls"],
                "two_factor_external": "all",
                "max_repositories_per_user": 5,
                "max_repository_size_mb": 100,
                "max_push_file_size_mb": 10,
                "max_upload_size_mb": 2,
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        changed["mcp_default_toolsets"],
        json!(["issues", "pulls"]),
        "ordered, each once"
    );
    assert_eq!(changed["two_factor_external"], "all");
    assert_eq!(changed["repository_trash_days"], 7, "left out: unchanged");
    let stored = instance::get_instance_settings(ctx, &cove_core::Actor::System)
        .await
        .unwrap();
    assert_eq!(stored.two_factor_external, TwoFactorExternal::All);
    assert_eq!(
        (
            stored.max_repositories_per_user,
            stored.max_repository_size_mb,
            stored.max_push_file_size_mb,
            stored.max_upload_size_mb
        ),
        (5, 100, 10, 2)
    );

    // Unknown toolsets and absurd limits are refused and change nothing.
    let error = root
        .call(
            "update_instance_settings",
            json!({ "mcp_default_toolsets": ["nope"] }),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], "invalid");
    let error = root
        .call(
            "update_instance_settings",
            json!({ "max_upload_size_mb": u64::MAX }),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], "invalid");
    let again = root.call("get_instance_settings", json!({})).await.unwrap();
    assert_eq!(again["mcp_default_toolsets"], json!(["issues", "pulls"]));
    root.close().await;
    server.shutdown().await;
}
