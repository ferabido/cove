//! The fork tools of E05.17 and pull requests from forks (E11.14) through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

async fn commit(
    client: &support::Client,
    repo: serde_json::Value,
    branch: &str,
    start: Option<&str>,
    file: &str,
) {
    let mut args = json!({"repository": repo, "branch": branch, "message": format!("Add {file}"),
        "files": [{"action": "write", "path": file, "content": "x\n"}]});
    if let Some(start) = start {
        args["create_branch"] = json!(true);
        args["start"] = json!(start);
    }
    client.call("commit_files", args).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fork_list_sync_and_a_pull_request_from_the_fork() {
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let alice = client_of(&server, "alice").await;
    let bob = client_of(&server, "bob").await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].clone();
    commit(&alice, id.clone(), "main", None, "README.md").await;

    // Fork, list.
    let fork = bob
        .call("fork_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(fork["full_name"], "bob/app");
    assert_eq!(fork["fork"], true);
    let again = bob
        .call("fork_repository", json!({"repository": id}))
        .await
        .unwrap_err();
    assert_eq!(again["conflict"], "fork_exists");
    let forks = alice.call("list_forks", json!({"repository": id})).await.unwrap();
    assert_eq!(forks["items"].as_array().unwrap().len(), 1);
    assert_eq!(forks["items"][0]["full_name"], "bob/app");

    // Sync: parent moves, fork follows.
    let fid = fork["id"].clone();
    let up = bob.call("sync_fork", json!({"repository": fid})).await.unwrap();
    assert_eq!(up["state"], "up_to_date");
    commit(&alice, id.clone(), "main", None, "news.md").await;
    let moved = bob.call("sync_fork", json!({"repository": fid})).await.unwrap();
    assert_eq!(moved["state"], "fast_forwarded");
    assert_eq!(moved["commits"], 1);

    // A pull request from the fork.
    commit(&bob, fid.clone(), "feature", Some("main"), "f.md").await;
    let pull = bob
        .call(
            "create_pull_request",
            json!({"repository": id, "head_repository": fid, "head": "feature"}),
        )
        .await
        .unwrap();
    assert_eq!(pull["head_repository"], "bob/app");
    assert_eq!(
        pull["checkout"],
        "git fetch origin pull/1/head:pr-1 && git switch pr-1"
    );
}
