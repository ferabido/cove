//! The admin, block, team and markup tools of E09.16 through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

#[tokio::test]
async fn admins_rename_delete_and_award_badges() {
    let server = TestServer::start().await;
    create_user(server.services(), "root", None, true).await;
    create_user(server.services(), "alice", None, false).await;
    create_user(server.services(), "bob", None, false).await;
    let root = client_of(&server, "root").await;
    let alice = client_of(&server, "alice").await;

    assert!(
        alice
            .call("rename_user", json!({"user": "bob", "new_name": "robert"}))
            .await
            .is_err()
    );
    root.call("rename_user", json!({"user": "bob", "new_name": "robert"}))
        .await
        .unwrap();
    let user = root.call("get_user", json!({"user": "robert"})).await.unwrap();
    assert_eq!(user["name"], "robert");

    root.call(
        "add_user_badges",
        json!({"user": "alice", "slugs": ["tester", "early-adopter"]}),
    )
    .await
    .unwrap();
    let badges = alice
        .call("list_user_badges", json!({"user": "alice"}))
        .await
        .unwrap();
    assert_eq!(badges["items"].as_array().unwrap().len(), 2);
    assert!(
        root.call(
            "remove_user_badges",
            json!({"user": "alice", "slugs": ["tester"], "confirm": "wrong"})
        )
        .await
        .is_err()
    );
    root.call(
        "remove_user_badges",
        json!({"user": "alice", "slugs": ["tester"], "confirm": "alice"}),
    )
    .await
    .unwrap();

    let emails = root
        .call("list_all_email_addresses", json!({"query": "alice"}))
        .await
        .unwrap();
    assert_eq!(emails["items"].as_array().unwrap().len(), 1);
    assert!(alice.call("list_all_email_addresses", json!({})).await.is_err());

    assert!(
        root.call("delete_user", json!({"user": "robert", "confirm": "nope"}))
            .await
            .is_err()
    );
    root.call("delete_user", json!({"user": "robert", "confirm": "robert"}))
        .await
        .unwrap();
    assert!(root.call("get_user", json!({"user": "robert"})).await.is_err());
}

#[tokio::test]
async fn blocks_teams_and_markdown_work_through_the_tools() {
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let alice = client_of(&server, "alice").await;
    let bob = client_of(&server, "bob").await;

    alice
        .call("block_user", json!({"user": "bob", "note": "spam"}))
        .await
        .unwrap();
    let blocked = alice.call("list_blocked_users", json!({})).await.unwrap();
    assert_eq!(blocked["items"][0]["user"], "bob");
    assert!(bob.call("follow_user", json!({"user": "alice"})).await.is_err());
    alice.call("unblock_user", json!({"user": "bob"})).await.unwrap();
    bob.call("follow_user", json!({"user": "alice"})).await.unwrap();

    alice
        .call("create_organization", json!({"name": "acme"}))
        .await
        .unwrap();
    alice
        .call(
            "create_team",
            json!({"organization": "acme", "name": "Docs", "role": "read", "description": "Writers"}),
        )
        .await
        .unwrap();
    let found = alice
        .call(
            "search_teams",
            json!({"organization": "acme", "query": "writ", "include_description": true}),
        )
        .await
        .unwrap();
    assert_eq!(found["items"][0]["name"], "Docs");
    let mine = alice.call("list_my_teams", json!({})).await.unwrap();
    assert_eq!(mine["items"].as_array().unwrap().len(), 1);

    let html = alice
        .call(
            "render_markdown",
            json!({"text": "# Title\n\n<script>x</script>"}),
        )
        .await
        .unwrap();
    let text = html["html"]["text"].as_str().unwrap();
    assert!(text.contains("<h1") && !text.contains("<script"), "{text}");
}
