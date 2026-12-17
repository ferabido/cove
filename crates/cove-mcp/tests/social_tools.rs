//! The follow and topic tools of E17.7 through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

#[tokio::test]
async fn following_and_topics_work_through_the_tools() {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner = client_of(&server, "owner").await;
    let bob = client_of(&server, "bob").await;

    let state = bob.call("follow_user", json!({"user": "owner"})).await.unwrap();
    assert_eq!(
        (state["followers"].as_u64(), state["followed_by_you"].as_bool()),
        (Some(1), Some(true))
    );
    assert!(bob.call("follow_user", json!({"user": "bob"})).await.is_err());
    let followers = owner
        .call("list_followers", json!({"user": "owner"}))
        .await
        .unwrap();
    assert_eq!(followers["items"][0]["user"], "bob");
    let following = bob.call("list_following", json!({"user": "bob"})).await.unwrap();
    assert_eq!(following["items"][0]["user"], "owner");
    let state = bob.call("unfollow_user", json!({"user": "owner"})).await.unwrap();
    assert_eq!(state["followers"], 0);

    let repo = json!({"owner": "owner", "name": "site"});
    owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let set = owner
        .call(
            "set_repository_topics",
            json!({"repository": repo, "topics": ["Rust", "cli"]}),
        )
        .await
        .unwrap();
    assert_eq!(set["topics"], json!(["cli", "rust"]));
    assert!(
        bob.call(
            "set_repository_topics",
            json!({"repository": repo, "topics": ["x"]})
        )
        .await
        .is_err()
    );
    let listed = bob
        .call("list_repository_topics", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(listed["topics"], json!(["cli", "rust"]));
    let topics = bob.call("search_topics", json!({"text": "ru"})).await.unwrap();
    assert_eq!(topics["items"][0]["topic"], "rust");
    assert_eq!(topics["items"][0]["repositories"], 1);
    let found = bob
        .call("search_repositories", json!({"topic": "rust"}))
        .await
        .unwrap();
    assert_eq!(found["items"].as_array().unwrap().len(), 1);
    let insights = bob
        .call("get_repository_insights", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(insights["state"], "empty");
    assert_eq!(insights["contributors"], json!([]));
}
