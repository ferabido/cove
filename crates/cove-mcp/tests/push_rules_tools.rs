//! The push rule tools of E06.13 through an MCP client: administrators create, list and delete rules; other
//! users cannot.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn administrators_manage_push_rules_through_the_tools() {
    let server = TestServer::start().await;
    create_user(server.services(), "root", None, true).await;
    create_user(server.services(), "bob", None, false).await;
    let root_token = create_token(server.services(), "root", "all").await;
    let bob_token = create_token(server.services(), "bob", "all").await;
    let root = connect(&server.url("/mcp?toolsets=all"), Some(&root_token)).await;
    let bob = connect(&server.url("/mcp?toolsets=all"), Some(&bob_token)).await;

    let rule = json!({"ref_glob": "refs/heads/release/*", "actions": ["delete", "force_update"],
        "require_push_option": "break-glass", "name": "keep releases", "message": "releases stay"});
    assert!(
        bob.call("create_push_rule", rule.clone()).await.is_err(),
        "not for other users"
    );

    let created = root.call("create_push_rule", rule).await.unwrap();
    let id = created["id"].as_i64().unwrap_or_else(|| panic!("{created}"));
    let listed = root.call("list_push_rules", json!({})).await.unwrap();
    assert!(listed.to_string().contains("refs/heads/release/*"), "{listed}");
    assert!(
        bob.call("list_push_rules", json!({})).await.is_err(),
        "not for other users"
    );

    // A wrong confirmation changes nothing; the glob deletes it.
    assert!(
        root.call("delete_push_rule", json!({"rule": id, "confirm": "refs/heads/*"}))
            .await
            .is_err()
    );
    root.call(
        "delete_push_rule",
        json!({"rule": id, "confirm": "refs/heads/release/*"}),
    )
    .await
    .unwrap();
    let listed = root.call("list_push_rules", json!({})).await.unwrap();
    assert!(!listed.to_string().contains("refs/heads/release/*"), "{listed}");
}
