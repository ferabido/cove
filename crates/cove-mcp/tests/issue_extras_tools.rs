//! Reactions, pins, locks, due dates and organization labels through an MCP client (E10.15, E10.16,
//! E10.21).

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn start() -> (TestServer, support::Client, support::Client) {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner_token = create_token(server.services(), "owner", "all").await;
    let bob_token = create_token(server.services(), "bob", "all").await;
    let owner = connect(&server.url("/mcp?toolsets=all"), Some(&owner_token)).await;
    let bob = connect(&server.url("/mcp?toolsets=all"), Some(&bob_token)).await;
    (server, owner, bob)
}

#[tokio::test]
async fn reactions() {
    let (_server, owner, bob) = start().await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call("create_issue", json!({"repository": id, "title": "One"}))
        .await
        .unwrap();
    let comment = owner
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 1, "body": "hello"}),
        )
        .await
        .unwrap();
    let comment = comment["id"].as_i64().unwrap();

    let added = bob
        .call(
            "add_reaction",
            json!({"repository": id, "number": 1, "reaction": "+1"}),
        )
        .await
        .unwrap();
    assert_eq!(added["reactions"][0]["reaction"], "+1");
    assert_eq!(added["reactions"][0]["count"], 1);
    assert_eq!(added["reactions"][0]["reacted"], true);
    assert_eq!(added["reactions"][0]["users"][0], "bob");
    bob.call(
        "add_reaction",
        json!({"repository": id, "number": 1, "comment": comment, "reaction": "heart"}),
    )
    .await
    .unwrap();
    let listed = owner
        .call("list_reactions", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert_eq!(listed["reactions"].as_array().unwrap().len(), 1);
    assert_eq!(listed["reactions"][0]["reacted"], false);
    let on_comment = owner
        .call(
            "list_reactions",
            json!({"repository": id, "number": 1, "comment": comment}),
        )
        .await
        .unwrap();
    assert_eq!(on_comment["reactions"][0]["reaction"], "heart");

    let unknown = bob
        .call(
            "add_reaction",
            json!({"repository": id, "number": 1, "reaction": "thumbsup"}),
        )
        .await
        .unwrap_err();
    assert_eq!(unknown["code"], "invalid");
    let missing = bob
        .call(
            "add_reaction",
            json!({"repository": id, "number": 1, "comment": 9999, "reaction": "eyes"}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");

    let removed = bob
        .call(
            "remove_reaction",
            json!({"repository": id, "number": 1, "reaction": "+1"}),
        )
        .await
        .unwrap();
    assert!(removed["reactions"].as_array().unwrap().is_empty());
}
