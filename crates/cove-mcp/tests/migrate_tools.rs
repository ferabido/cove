//! The migration tools of E18.5 through an MCP client: a project of a second test server (which speaks the
//! Gitea API) is migrated, followed, listed, resumed and cancelled.

mod support;

use std::time::Duration;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gitea_project_is_migrated_through_the_tools() {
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
    let token = create_token(local.services(), "bob", "all").await;
    let bob = connect(&local.url("/mcp?toolsets=all"), Some(&token)).await;

    let started = bob
        .call(
            "migrate_repository",
            json!({"service": "gitea", "url": remote.url("/alice/proj"), "token": secret, "name": "copy"}),
        )
        .await
        .unwrap();
    let id = started["migration"]["id"]
        .as_i64()
        .or_else(|| started["id"].as_i64())
        .unwrap_or_else(|| panic!("no migration id in {started}"));
    assert!(!started.to_string().contains(&secret), "the token is never shown");

    // The migration ends, one way or the other, and get_migration follows it.
    let mut last = Value::Null;
    for _ in 0..400 {
        last = bob.call("get_migration", json!({"migration": id})).await.unwrap();
        let state = last["state"]
            .as_str()
            .or_else(|| last["migration"]["state"].as_str());
        if matches!(state, Some("done" | "failed" | "cancelled")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let state = last["state"]
        .as_str()
        .or_else(|| last["migration"]["state"].as_str());
    assert_eq!(state, Some("done"), "{last}");

    let listed = bob.call("list_migrations", json!({})).await.unwrap();
    assert!(listed.to_string().contains(&format!("{id}")), "{listed}");

    // Resuming and cancelling answer with the migration or a stated conflict, never a failure of the tool.
    let resumed = bob.call("resume_migration", json!({"migration": id})).await;
    let cancelled = bob.call("cancel_migration", json!({"migration": id})).await;
    for (tool, answer) in [("resume_migration", resumed), ("cancel_migration", cancelled)] {
        match answer {
            Ok(answer) => assert!(answer.is_object(), "{tool}: {answer}"),
            Err(err) => assert!(
                err.get("conflict").is_some() || err.get("code").is_some(),
                "{tool}: {err}"
            ),
        }
    }
    // Someone else's migration does not exist for them.
    create_user(local.services(), "carol", None, false).await;
    let carol_token = create_token(local.services(), "carol", "all").await;
    let carol = connect(&local.url("/mcp?toolsets=all"), Some(&carol_token)).await;
    assert!(
        carol
            .call("get_migration", json!({"migration": id}))
            .await
            .is_err()
    );
}
