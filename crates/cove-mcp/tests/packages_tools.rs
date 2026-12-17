//! The package tools of E23.1 through an MCP client.

mod support;

use cove_core::packages::generic::{self, GenericFile};
use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn packages_are_listed_inspected_linked_and_deleted() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    create_user(ctx, "root", None, true).await;
    let alice_token = create_token(ctx, "alice", "all").await;
    let client = connect(&server.url("/mcp?toolsets=all"), Some(&alice_token)).await;
    let bob = connect(
        &server.url("/mcp?toolsets=all"),
        Some(&create_token(ctx, "bob", "all").await),
    )
    .await;
    let root = connect(
        &server.url("/mcp?toolsets=all"),
        Some(&create_token(ctx, "root", "all").await),
    )
    .await;
    // Publish as alice through a token actor of the service.
    let actor = cove_core::tokens::authenticate_token(ctx, &alice_token)
        .await
        .unwrap();
    for version in ["1.0", "1.1"] {
        generic::upload_bytes(
            ctx,
            &actor,
            GenericFile::new("alice", "tool", version, "tool.bin"),
            None,
            version.as_bytes(),
        )
        .await
        .unwrap();
    }

    let listed = client
        .call("list_packages", json!({"owner": "alice"}))
        .await
        .unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["version_count"], 2);
    let detail = client
        .call(
            "get_package",
            json!({"owner": "alice", "package_type": "generic", "name": "tool"}),
        )
        .await
        .unwrap();
    assert_eq!(detail["version"]["text"], "1.1");
    assert_eq!(detail["files"][0]["size"], 3);
    assert!(
        detail["install"]
            .as_str()
            .unwrap()
            .contains("/api/packages/alice/generic/tool/1.1/")
    );
    let versions = client
        .call(
            "list_package_versions",
            json!({"owner": "alice", "package_type": "generic", "name": "tool"}),
        )
        .await
        .unwrap();
    assert_eq!(versions["items"].as_array().unwrap().len(), 2);

    // Bob may read, not change; unknown owners are not found.
    assert_eq!(
        bob.call("list_packages", json!({"owner": "alice"}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let denied = bob
        .call(
            "delete_package",
            json!({"owner": "alice", "package_type": "generic", "name": "tool", "version": "1.0", "confirm": "tool@1.0"}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    let missing = bob
        .call("list_packages", json!({"owner": "nobody"}))
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");

    // Storage, rules and the quota (administrators only).
    let storage = client
        .call("get_package_storage", json!({"owner": "alice"}))
        .await
        .unwrap();
    assert_eq!(storage["used"], 6);
    client
        .call(
            "set_package_cleanup_rule",
            json!({"owner": "alice", "package_type": "generic", "enabled": true, "keep_count": 1}),
        )
        .await
        .unwrap();
    let storage = client
        .call("get_package_storage", json!({"owner": "alice"}))
        .await
        .unwrap();
    assert_eq!(storage["rules"][0]["keep_count"], 1);
    assert!(
        client
            .call("set_package_quota", json!({"owner": "alice", "bytes": 100}))
            .await
            .is_err()
    );
    let quota = root
        .call("set_package_quota", json!({"owner": "alice", "bytes": 100}))
        .await
        .unwrap();
    assert_eq!(quota["quota"], 100);

    let repo = client
        .call("create_repository", json!({"name": "tool"}))
        .await
        .unwrap()["id"]
        .clone();
    let linked = client
        .call(
            "link_package",
            json!({"owner": "alice", "package_type": "generic", "name": "tool", "repository": repo}),
        )
        .await
        .unwrap();
    assert_eq!(linked["repository"], repo);

    client
        .call(
            "delete_package",
            json!({"owner": "alice", "package_type": "generic", "name": "tool", "version": "1.0", "confirm": "tool@1.0"}),
        )
        .await
        .unwrap();
    client
        .call(
            "delete_package",
            json!({"owner": "alice", "package_type": "generic", "name": "tool", "confirm": "tool"}),
        )
        .await
        .unwrap();
    let after = client
        .call("list_packages", json!({"owner": "alice"}))
        .await
        .unwrap();
    assert!(after["items"].as_array().unwrap().is_empty());
}
