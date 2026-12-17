//! The LFS tools of E19.3 through an MCP client: listing and breaking file locks. The locks are made with the
//! HTTP API, as the git-lfs client does.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locks_are_listed_and_broken_through_tools() {
    let server = TestServer::start().await;
    create_user(server.services(), "alice", None, false).await;
    create_user(server.services(), "bob", None, false).await;
    let secret = create_token(server.services(), "alice", "all").await;
    let alice = connect(&server.url("/mcp?toolsets=all"), Some(&secret)).await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "proj", "visibility": "private"}),
        )
        .await
        .unwrap();

    // Alice's token locks a path over the LFS API.
    let client = server.client();
    let lock = client
        .send(
            client
                .reqwest()
                .post(server.url("/alice/proj.git/info/lfs/locks"))
                .basic_auth("alice", Some(&secret))
                .body(json!({"path": "art/logo.psd"}).to_string()),
        )
        .await;
    assert_eq!(lock.status(), 201);

    let listed = alice
        .call("list_lfs_locks", json!({"repository": repo["id"]}))
        .await
        .unwrap();
    assert_eq!(listed["items"][0]["path"], "art/logo.psd");
    assert_eq!(listed["items"][0]["owner"], "alice");
    let id = listed["items"][0]["id"].clone();

    // Somebody without access to the settings does not see or break it.
    let bob_secret = create_token(server.services(), "bob", "all").await;
    let bob = connect(&server.url("/mcp?toolsets=all"), Some(&bob_secret)).await;
    assert!(
        bob.call("list_lfs_locks", json!({"repository": repo["id"]}))
            .await
            .is_err()
    );
    assert!(
        bob.call("unlock_lfs_file", json!({"repository": repo["id"], "lock": id}))
            .await
            .is_err()
    );

    let done = alice
        .call("unlock_lfs_file", json!({"repository": repo["id"], "lock": id}))
        .await
        .unwrap();
    assert_eq!(done["path"], "art/logo.psd");
    let listed = alice
        .call("list_lfs_locks", json!({"repository": repo["id"]}))
        .await
        .unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 0);
}
