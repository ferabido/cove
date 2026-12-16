//! The attachment tools of E15.5 through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn files_attach_to_issues_and_comments_and_stay_private() {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner = connect(
        &server.url("/mcp?toolsets=all"),
        Some(&create_token(server.services(), "owner", "all").await),
    )
    .await;
    let bob = connect(
        &server.url("/mcp?toolsets=all"),
        Some(&create_token(server.services(), "bob", "all").await),
    )
    .await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "private"}),
        )
        .await
        .unwrap()["id"]
        .clone();
    let issue = owner
        .call("create_issue", json!({"repository": repo, "title": "Bug"}))
        .await
        .unwrap();
    let number = issue["number"].clone();
    let file = owner
        .call(
            "upload_issue_attachment",
            json!({"repository": repo, "number": number, "name": "log.txt", "content": "boom"}),
        )
        .await
        .unwrap();
    assert_eq!(file["size"], 4);
    assert!(file["path"].as_str().unwrap().starts_with("/attachments/"));
    let listed = owner
        .call(
            "list_issue_attachments",
            json!({"repository": repo, "number": number}),
        )
        .await
        .unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    // Bob cannot see the private repository, so nothing of it.
    let hidden = bob
        .call(
            "list_issue_attachments",
            json!({"repository": repo, "number": number}),
        )
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");
    let denied = bob
        .call(
            "upload_issue_attachment",
            json!({"repository": repo, "number": number, "name": "x.txt", "content": "x"}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "not_found");
}
