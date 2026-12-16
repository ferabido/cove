//! The repository feature tools (E05.22) and the repository limit (E14.14) through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

#[tokio::test]
async fn features_are_read_and_changed_and_a_unit_that_is_off_is_absent() {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    create_user(server.services(), "root", None, true).await;
    let owner = client_of(&server, "owner").await;
    let bob = client_of(&server, "bob").await;
    let root = client_of(&server, "root").await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();

    let features = bob
        .call("get_repository_features", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(features["issues_enabled"], true);
    assert_eq!(features["wiki_enabled"], true);
    assert_eq!(features["is_template"], false);
    assert_eq!(features["size_limit_mb"], 0);
    assert_eq!(
        features["merge_styles"],
        json!(["merge", "squash", "rebase", "fast_forward_only"])
    );
    assert_eq!(features["default_merge_style"], "merge");

    // Strangers change nothing.
    let denied = bob
        .call(
            "update_repository_features",
            json!({"repository": id, "wiki_enabled": false}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");

    let changed = owner
        .call(
            "update_repository_features",
            json!({
                "repository": id,
                "issues_enabled": false,
                "is_template": true,
                "merge_styles": ["squash", "rebase"],
                "default_merge_style": "squash",
            }),
        )
        .await
        .unwrap();
    assert_eq!(changed["issues_enabled"], false);
    assert_eq!(changed["pull_requests_enabled"], true);
    assert_eq!(changed["is_template"], true);
    assert_eq!(changed["merge_styles"], json!(["squash", "rebase"]));
    assert_eq!(changed["default_merge_style"], "squash");

    // The issues unit does not exist any more: its tools answer not found.
    let gone = bob
        .call("list_issues", json!({"repository": id}))
        .await
        .unwrap_err();
    assert_eq!(gone["code"], "not_found", "{gone}");
    let gone = owner
        .call("create_issue", json!({"repository": id, "title": "x"}))
        .await
        .unwrap_err();
    assert_eq!(gone["code"], "not_found", "{gone}");

    // A wrong style changes nothing at all.
    let wrong = owner
        .call(
            "update_repository_features",
            json!({"repository": id, "issues_enabled": true, "merge_styles": ["nope"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["code"], "invalid");
    assert_eq!(
        bob.call("get_repository_features", json!({"repository": id}))
            .await
            .unwrap()["issues_enabled"],
        false
    );

    // The size limit is for administrators of the instance.
    let denied = owner
        .call(
            "update_repository_features",
            json!({"repository": id, "size_limit_mb": 10}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    let limited = root
        .call(
            "update_repository_features",
            json!({"repository": id, "size_limit_mb": 10, "issues_enabled": true}),
        )
        .await
        .unwrap();
    assert_eq!(limited["size_limit_mb"], 10);
    assert_eq!(limited["issues_enabled"], true);
    for client in [owner, bob, root] {
        client.close().await;
    }
    server.shutdown().await;
}
