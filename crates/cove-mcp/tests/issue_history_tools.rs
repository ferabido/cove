//! The edit-history tools (E10.20) through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn history_is_listed_and_a_version_deleted() {
    let server = TestServer::start().await;
    create_user(server.services(), "owner", None, false).await;
    create_user(server.services(), "bob", None, false).await;
    let token = create_token(server.services(), "owner", "all").await;
    let owner = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let repo = owner
        .call("create_repository", json!({"name": "site"}))
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call(
            "create_issue",
            json!({"repository": id, "title": "T", "body": "first"}),
        )
        .await
        .unwrap();
    let none = owner
        .call("list_content_history", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert!(none["items"].as_array().unwrap().is_empty());
    for body in ["second", "third"] {
        owner
            .call(
                "update_issue",
                json!({"repository": id, "number": 1, "body": body}),
            )
            .await
            .unwrap();
    }
    let list = owner
        .call("list_content_history", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["body"]["untrusted"], true);
    assert_eq!(items[0]["body"]["text"], "third");
    let newest = items[0]["id"].as_i64().unwrap();
    let middle = items[1]["id"].as_i64().unwrap();

    let wrong = owner
        .call(
            "delete_content_version",
            json!({"repository": id, "number": 1, "version": middle, "confirm": "0"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let current = owner
        .call(
            "delete_content_version",
            json!({"repository": id, "number": 1, "version": newest, "confirm": newest.to_string()}),
        )
        .await
        .unwrap_err();
    assert_eq!(current["conflict"], "current_version");
    owner
        .call(
            "delete_content_version",
            json!({"repository": id, "number": 1, "version": middle, "confirm": middle.to_string()}),
        )
        .await
        .unwrap();
    let list = owner
        .call("list_content_history", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
}
