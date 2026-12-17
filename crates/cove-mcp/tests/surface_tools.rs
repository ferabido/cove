//! The `surface` tools of E09.16 through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

#[tokio::test]
async fn deleting_an_issue_needs_an_admin_and_a_confirmation() {
    let server = TestServer::start().await;
    for name in ["owner", "bob", "carol"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner = client_of(&server, "owner").await;
    let bob = client_of(&server, "bob").await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call(
            "add_collaborator",
            json!({"repository": id, "user": "bob", "role": "write"}),
        )
        .await
        .unwrap();
    owner
        .call("create_issue", json!({"repository": id, "title": "spam"}))
        .await
        .unwrap();

    // Who can be assigned: the owner and the writer, not carol.
    let people = owner
        .call("list_assignable_users", json!({"repository": id}))
        .await
        .unwrap();
    let names: Vec<&str> = people["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["owner", "bob"], "{people}");
    let reviewers = owner
        .call(
            "list_assignable_users",
            json!({"repository": id, "purpose": "review"}),
        )
        .await
        .unwrap();
    assert!(reviewers["items"].as_array().unwrap().len() >= 2);

    // Wrong confirmation, then a writer who is no admin, then the owner.
    let wrong = owner
        .call(
            "delete_issue",
            json!({"repository": id, "number": 1, "confirm": "2"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    bob.call(
        "delete_issue",
        json!({"repository": id, "number": 1, "confirm": "1"}),
    )
    .await
    .unwrap_err();
    owner
        .call(
            "delete_issue",
            json!({"repository": id, "number": 1, "confirm": "1"}),
        )
        .await
        .unwrap();
    owner
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap_err();

    // The tracked time of a repository without any.
    let times = owner
        .call("list_repository_time", json!({"repository": id}))
        .await
        .unwrap();
    assert!(times["items"].as_array().unwrap().is_empty(), "{times}");

    // A review that is not dismissed cannot be undismissed (and an unknown pull request is not found).
    owner
        .call(
            "undismiss_review",
            json!({"repository": id, "number": 9, "review": 1}),
        )
        .await
        .unwrap_err();
}
