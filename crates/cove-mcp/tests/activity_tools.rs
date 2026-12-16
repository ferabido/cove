//! The activity tools of E17.5 through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str, scopes: &str) -> support::Client {
    let token = create_token(server.services(), user, scopes).await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

#[tokio::test]
async fn activity_lists_summaries_and_privacy() {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner = client_of(&server, "owner", "all").await;
    let bob = client_of(&server, "bob", "all").await;
    owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    owner
        .call(
            "create_repository",
            json!({"name": "vault", "visibility": "private"}),
        )
        .await
        .unwrap();
    owner
        .call(
            "create_issue",
            json!({"repository": {"owner": "owner", "name": "site"}, "title": "First"}),
        )
        .await
        .unwrap();

    let own = owner.call("list_activity", json!({})).await.unwrap();
    let kinds: Vec<_> = own["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        kinds,
        ["issue_opened", "repository_created", "repository_created"]
    );
    assert_eq!(own["items"][0]["title"]["text"], "First");

    // Bob sees the public repository's actions only.
    let theirs = bob.call("list_activity", json!({"user": "owner"})).await.unwrap();
    assert_eq!(theirs["items"].as_array().unwrap().len(), 2);
    assert!(
        theirs["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["repository"] == "owner/site")
    );
    let vault = bob
        .call(
            "list_activity",
            json!({"repository": {"owner": "owner", "name": "vault"}}),
        )
        .await;
    assert!(vault.is_err());
    let filtered = owner
        .call("list_activity", json!({"kinds": ["issue_opened"]}))
        .await
        .unwrap();
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert!(
        owner
            .call("list_activity", json!({"kinds": ["nonsense"]}))
            .await
            .is_err()
    );
    assert!(
        owner
            .call("list_activity", json!({"user": "owner", "organization": "x"}))
            .await
            .is_err()
    );

    let summary = bob
        .call(
            "get_repository_activity",
            json!({"repository": {"owner": "owner", "name": "site"}, "period": "day"}),
        )
        .await
        .unwrap();
    assert_eq!(summary["issues_opened"], 1);
    assert_eq!(summary["active_users"][0]["user"], "owner");

    let state = owner
        .call("set_activity_privacy", json!({"private": true}))
        .await
        .unwrap();
    assert_eq!(state["private"], true);
    let hidden = bob.call("list_activity", json!({"user": "owner"})).await.unwrap();
    assert!(hidden["items"].as_array().unwrap().is_empty());

    // The heatmap counts the actions of the day and respects private activity (switched on above).
    let own = owner
        .call("get_contribution_heatmap", json!({"user": "owner"}))
        .await
        .unwrap();
    assert_eq!(own["total"], 3);
    assert_eq!(own["days"].as_array().unwrap().len(), 1);
    let theirs = bob
        .call("get_contribution_heatmap", json!({"user": "owner"}))
        .await
        .unwrap();
    assert_eq!(theirs["total"], 0);
    let none = bob
        .call("get_profile_readme", json!({"user": "owner"}))
        .await
        .unwrap();
    assert_eq!(none["found"], false);
}
