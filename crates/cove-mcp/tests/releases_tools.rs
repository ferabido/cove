//! The release tools of E15.2 and E15.4 through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

async fn start() -> (TestServer, support::Client, support::Client, serde_json::Value) {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner = client_of(&server, "owner").await;
    let bob = client_of(&server, "bob").await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .clone();
    owner
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "Start", "files": [
                {"action": "write", "path": "README.md", "content": "# app\n"}]}),
        )
        .await
        .unwrap();
    (server, owner, bob, repo)
}

#[tokio::test]
async fn a_release_with_a_file_is_created_published_and_listed() {
    let (_server, owner, bob, repo) = start().await;
    let draft = owner
        .call(
            "create_release",
            json!({"repository": repo, "tag_name": "v1.0", "title": "First", "body": "Notes", "draft": true}),
        )
        .await
        .unwrap();
    assert_eq!(draft["draft"], true);
    assert_eq!(draft["title"]["untrusted"], true);
    let id = draft["id"].as_i64().unwrap();

    // The draft is invisible to others and makes no tag.
    let hidden = bob
        .call(
            "list_releases",
            json!({"repository": repo, "include_drafts": true}),
        )
        .await
        .unwrap();
    assert_eq!(hidden["items"].as_array().unwrap().len(), 0);
    assert_eq!(
        bob.call("get_release", json!({"repository": repo, "id": id}))
            .await
            .unwrap_err()["code"],
        "not_found"
    );
    let tags = owner
        .call("list_unreleased_tags", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(tags["items"].as_array().unwrap().len(), 0);

    let asset = owner
        .call(
            "upload_release_asset",
            json!({"repository": repo, "release": id, "name": "notes.txt", "content": "hi"}),
        )
        .await
        .unwrap();
    assert_eq!(asset["size"], 2);
    let duplicate = owner
        .call(
            "upload_release_asset",
            json!({"repository": repo, "release": id, "name": "notes.txt", "content": "again"}),
        )
        .await
        .unwrap_err();
    assert_eq!(duplicate["conflict"], "attachment_exists", "{duplicate}");

    let extra = owner
        .call(
            "upload_release_asset",
            json!({"repository": repo, "release": id, "name": "b.bin", "content_base64": "AAEC"}),
        )
        .await
        .unwrap();
    owner
        .call(
            "delete_release_asset",
            json!({"repository": repo, "release": id, "asset": extra["id"], "confirm": extra["id"].to_string()}),
        )
        .await
        .unwrap();

    // Publishing makes the tag, and everyone sees the release, the file and the latest flag.
    let published = owner
        .call(
            "update_release",
            json!({"repository": repo, "id": id, "draft": false}),
        )
        .await
        .unwrap();
    assert_eq!(published["draft"], false);
    let seen = bob
        .call("get_release", json!({"repository": repo, "latest": true}))
        .await
        .unwrap();
    assert_eq!(seen["tag_name"], "v1.0");
    assert_eq!(seen["latest"], true);
    assert_eq!(seen["assets"][0]["name"]["text"], "notes.txt");
    assert!(seen["commit"].as_str().is_some());
    assert!(seen["zipball"].as_str().unwrap().ends_with("/archive/v1.0.zip"));

    // A second release for the tag is refused; a reader cannot write.
    let twice = owner
        .call("create_release", json!({"repository": repo, "tag_name": "v1.0"}))
        .await
        .unwrap_err();
    assert_eq!(twice["conflict"], "release_exists", "{twice}");
    let forbidden = bob
        .call("create_release", json!({"repository": repo, "tag_name": "v2"}))
        .await
        .unwrap_err();
    assert!(
        matches!(forbidden["code"].as_str(), Some("forbidden" | "not_found")),
        "{forbidden}"
    );

    let wrong = owner
        .call(
            "delete_release",
            json!({"repository": repo, "id": id, "confirm": "nope"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        wrong["fields"][0]["field"], "confirm",
        "a wrong confirmation changes nothing"
    );
    owner
        .call(
            "delete_release",
            json!({"repository": repo, "id": id, "confirm": id.to_string()}),
        )
        .await
        .unwrap();
    let tags = owner
        .call("list_unreleased_tags", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(tags["items"][0]["name"], "v1.0");
}

#[tokio::test]
async fn release_notes_list_the_commits_since_the_previous_tag() {
    let (_server, owner, _bob, repo) = start().await;
    owner
        .call("create_release", json!({"repository": repo, "tag_name": "v1"}))
        .await
        .unwrap();
    owner
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "Add feature", "files": [
                {"action": "write", "path": "f.txt", "content": "f\n"}]}),
        )
        .await
        .unwrap();
    let notes = owner
        .call(
            "generate_release_notes",
            json!({"repository": repo, "tag_name": "v2"}),
        )
        .await
        .unwrap();
    assert_eq!(notes["previous_tag"], "v1");
    assert_eq!(notes["entries"], 1);
    assert!(notes["body"]["text"].as_str().unwrap().contains("Add feature"));
}
