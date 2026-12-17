//! The mirror tools of E18 through an MCP client: import by URL, pull mirrors, push mirrors and the admin
//! tool that adopts repositories. The remote is a second test server.

mod support;

use std::time::Duration;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

async fn eventually<F: std::future::Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    for _ in 0..300 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_pull_and_push_mirrors_work_through_tools() {
    let remote = TestServer::start().await;
    create_user(remote.services(), "alice", None, false).await;
    let secret = create_token(remote.services(), "alice", "all").await;
    let alice = connect(&remote.url("/mcp?toolsets=all"), Some(&secret)).await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "proj", "visibility": "private"}),
        )
        .await
        .unwrap();
    alice
        .call(
            "commit_files",
            json!({"repository": repo["id"], "branch": "main", "message": "one",
                "files": [{"action": "write", "path": "a.txt", "content": "a\n"}]}),
        )
        .await
        .unwrap();

    let local = TestServer::builder()
        .settings(|s| {
            s.webhooks.allowed_hosts = vec!["127.0.0.1".into()];
            s.jobs.poll_interval_ms = 50;
        })
        .start()
        .await;
    create_user(local.services(), "bob", None, false).await;
    let bob = client_of(&local, "bob").await;
    let url = remote.url("/alice/proj.git");

    // An import needs the login; a refused one names the reason, not the password.
    let err = bob
        .call("import_repository", json!({"url": url, "name": "copy"}))
        .await
        .unwrap_err();
    assert_eq!(err["conflict"], "remote_login_refused", "{err}");
    let imported = bob
        .call(
            "import_repository",
            json!({"url": url, "name": "copy", "mirror": true, "mirror_interval_seconds": 3600,
                "credentials": {"username": "alice", "password": secret}}),
        )
        .await
        .unwrap();
    assert_eq!(imported["full_name"], "bob/copy");
    assert_eq!(imported["mirror"], true);
    assert!(!imported.to_string().contains(&secret));

    let info = bob
        .call("get_pull_mirror", json!({"repository": imported["id"]}))
        .await
        .unwrap();
    assert_eq!(info["state"], "ok");
    assert_eq!(info["has_password"], true);
    assert_eq!(info["remote_url"], url);
    assert!(!info.to_string().contains(&secret));

    // A mirror takes no commits.
    let refused = bob
        .call(
            "commit_files",
            json!({"repository": imported["id"], "branch": "main", "message": "x",
                "files": [{"action": "write", "path": "b.txt", "content": "b\n"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["conflict"], "repository_is_mirror", "{refused}");

    // The remote moves on; a synchronisation brings it over.
    alice
        .call(
            "commit_files",
            json!({"repository": repo["id"], "branch": "main", "message": "two",
                "files": [{"action": "write", "path": "b.txt", "content": "b\n"}]}),
        )
        .await
        .unwrap();
    let queued = bob
        .call("sync_pull_mirror", json!({"repository": imported["id"]}))
        .await
        .unwrap();
    assert_eq!(queued["queued"], true);
    eventually("the second commit", || async {
        let files = bob
            .call("list_commits", json!({"repository": imported["id"]}))
            .await;
        match files {
            Ok(v) => v["commits"].as_array().map_or(0, Vec::len) == 2,
            Err(e) => panic!("{e}"),
        }
    })
    .await;

    // Push mirrors: add, list, sync, delete. Without credentials the remote refuses; no secret shows.
    let added = bob
        .call(
            "add_push_mirror",
            json!({"repository": imported["id"], "url": url,
                "credentials": {"username": "alice", "password": secret}}),
        )
        .await
        .unwrap();
    assert_eq!(added["has_password"], true);
    assert!(!added.to_string().contains(&secret));
    let list = bob
        .call("list_push_mirrors", json!({"repository": imported["id"]}))
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains(&secret));
    bob.call(
        "sync_push_mirror",
        json!({"repository": imported["id"], "mirror": added["id"]}),
    )
    .await
    .unwrap();
    bob.call(
        "delete_push_mirror",
        json!({"repository": imported["id"], "mirror": added["id"]}),
    )
    .await
    .unwrap();

    let changed = bob
        .call(
            "update_pull_mirror",
            json!({"repository": imported["id"], "interval_seconds": 7200, "enabled": false}),
        )
        .await
        .unwrap();
    assert_eq!(changed["interval_seconds"], 7200);
    assert_eq!(changed["state"], "paused");

    // Ending the mirroring.
    bob.call("detach_pull_mirror", json!({"repository": imported["id"]}))
        .await
        .unwrap();
    let after = bob
        .call("get_pull_mirror", json!({"repository": imported["id"]}))
        .await
        .unwrap_err();
    assert_eq!(after["code"], "not_found", "{after}");

    // Internal addresses are refused where the host is not allowed.
    let strict = TestServer::start().await;
    create_user(strict.services(), "carol", None, false).await;
    let carol = client_of(&strict, "carol").await;
    let err = carol
        .call("import_repository", json!({"url": url, "name": "x"}))
        .await
        .unwrap_err();
    assert_eq!(err["fields"][0]["code"], "address_refused", "{err}");

    // The adopt tool needs an administrator.
    let denied = bob
        .call("adopt_repositories", json!({"source": "/nonexistent"}))
        .await
        .unwrap_err();
    assert!(
        denied.to_string().contains("forbidden") || denied.to_string().contains("not_found"),
        "{denied}"
    );
    local.shutdown().await;
    strict.shutdown().await;
    remote.shutdown().await;
}
