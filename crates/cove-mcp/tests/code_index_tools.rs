//! `search_code` without a repository (E16.2) through an MCP client, against a real server whose job runner
//! builds the index after a push: opt-in, updates on push, permission filtering.

mod support;

use std::time::{Duration, Instant};

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{Client, connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

/// `repository:path` of the files of a search across repositories.
fn files(result: &Value) -> Vec<String> {
    let mut files: Vec<String> = result["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            format!(
                "{}:{}",
                f["repository"].as_str().unwrap(),
                f["path"].as_str().unwrap()
            )
        })
        .collect();
    files.sort();
    files
}

/// Searches until the files are those expected: the index follows a push by the time of a job.
async fn eventually(client: &Client, args: Value, expected: &[&str]) -> Value {
    let started = Instant::now();
    loop {
        let result = client.call("search_code", args.clone()).await.unwrap();
        if files(&result) == expected {
            return result;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the index did not reach {expected:?}: {result}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_index_is_opt_in_follows_pushes_and_hides_private_repositories() {
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    create_user(server.services(), "root", None, true).await;
    let alice = client_of(&server, "alice").await;
    let bob = client_of(&server, "bob").await;
    let root = client_of(&server, "root").await;

    // Off by default.
    let off = alice
        .call("search_code", json!({"query": "widget"}))
        .await
        .unwrap_err();
    assert_eq!(off["code"], "conflict");
    assert_eq!(off["conflict"], "disabled");
    let settings = root.call("get_instance_settings", json!({})).await.unwrap();
    assert_eq!(settings["code_search_enabled"], false);
    root.call("update_instance_settings", json!({"code_search_enabled": true}))
        .await
        .unwrap();

    let open = alice
        .call(
            "create_repository",
            json!({"name": "open", "visibility": "public"}),
        )
        .await
        .unwrap();
    let secret = alice
        .call(
            "create_repository",
            json!({"name": "secret", "visibility": "private"}),
        )
        .await
        .unwrap();
    for repo in [&open, &secret] {
        alice
            .call(
                "commit_files",
                json!({"repository": repo["id"], "branch": "main", "message": "Add files", "files": [
                    {"action": "write", "path": "src/lib.rs", "content": "pub fn widget() {}\n"},
                    {"action": "write", "path": "README.md", "content": "# Widgets\n"},
                ]}),
            )
            .await
            .unwrap();
    }

    // The push queued the jobs; alice sees both repositories, bob and the filters only what they may.
    let both = [
        "alice/open:README.md",
        "alice/open:src/lib.rs",
        "alice/secret:README.md",
        "alice/secret:src/lib.rs",
    ];
    let result = eventually(&alice, json!({"query": "widget"}), &both).await;
    assert!(result.get("revision").is_none());
    assert_eq!(result["files"][0]["snippet"]["untrusted"], true);
    eventually(
        &bob,
        json!({"query": "WIDGET"}),
        &["alice/open:README.md", "alice/open:src/lib.rs"],
    )
    .await;
    eventually(
        &alice,
        json!({"query": "widget", "language": "rust", "owner": "alice"}),
        &["alice/open:src/lib.rs", "alice/secret:src/lib.rs"],
    )
    .await;
    eventually(
        &alice,
        json!({"query": "widget", "path": "readme"}),
        &["alice/open:README.md", "alice/secret:README.md"],
    )
    .await;

    // A later push changes the index.
    alice
        .call(
            "commit_files",
            json!({"repository": open["id"], "branch": "main", "message": "Rename", "files": [
                {"action": "write", "path": "src/lib.rs", "content": "pub fn gadget() {}\n"},
            ]}),
        )
        .await
        .unwrap();
    eventually(&bob, json!({"query": "gadget"}), &["alice/open:src/lib.rs"]).await;

    // Options that only exist for one repository are refused, not ignored.
    let refused = alice
        .call("search_code", json!({"query": "widget", "mode": "regex"}))
        .await
        .unwrap_err();
    assert_eq!(refused["code"], "invalid");
    assert_eq!(refused["fields"][0]["field"], "mode");
    // The search in one repository still works as before.
    let one = alice
        .call(
            "search_code",
            json!({"repository": open["id"], "query": "gadget"}),
        )
        .await
        .unwrap();
    assert_eq!(one["repository"], "alice/open");
    assert_eq!(one["files"][0]["path"], "src/lib.rs");
}
