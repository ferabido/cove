//! The operating tools (E14.10) through an MCP client: dashboard, scheduled tasks, log, maintenance, backup,
//! doctor.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn administrators_operate_the_instance() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let url = server.url("/mcp?toolsets=admin,repositories");
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;
    // A read-only token sees the reading tools and not the writing ones.
    let reader = connect(&url, Some(&create_token(ctx, "root", "read:admin").await)).await;

    let overview = root.call("get_system_overview", json!({})).await.unwrap();
    assert_eq!(overview["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(overview["users"], 2);
    assert_eq!(overview["instance_name"]["untrusted"], true);

    // The settings fixed at start are listed with their source (the test server starts without any).
    let fixed = root.call("list_fixed_settings", json!({})).await.unwrap();
    let listen = fixed["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "http.listen")
        .expect("http.listen is listed");
    assert!(listen["source"].is_string());

    // The scheduled tasks include the repository maintenance; "run now" makes a task due.
    let tasks = root.call("list_scheduled_tasks", json!({})).await.unwrap();
    let names: Vec<&str> = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"repositories.maintain"), "{names:?}");
    let requested = root
        .call("run_scheduled_task", json!({"name": "repositories.maintain"}))
        .await
        .unwrap();
    assert_eq!(requested["name"], "repositories.maintain");
    assert_eq!(
        root.call("run_scheduled_task", json!({"name": "no.such.task"}))
            .await
            .unwrap_err()["code"],
        "not_found"
    );

    // The log ring is filled by the server's own subscriber of the binary; here it can be empty. The call
    // validates its limit.
    let log = root
        .call("get_recent_log_entries", json!({"level": "warn", "limit": 5}))
        .await
        .unwrap();
    assert!(log["entries"].is_array());
    assert_eq!(
        root.call("get_recent_log_entries", json!({"limit": 501}))
            .await
            .unwrap_err()["code"],
        "invalid"
    );

    // Maintenance over all repositories (none yet) and the doctor.
    let maintained = root
        .call("run_repository_maintenance", json!({"task": "sizes"}))
        .await
        .unwrap();
    assert_eq!(maintained["repositories"], 0);
    assert_eq!(maintained["task"], "sizes");
    let missing = root
        .call(
            "run_repository_maintenance",
            json!({"repository": {"owner": "root", "name": "nope"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");
    let created = root
        .call("create_repository", json!({"name": "checked"}))
        .await
        .unwrap();
    let checked = root
        .call(
            "check_repository_integrity",
            json!({"repository": created["id"].clone()}),
        )
        .await
        .unwrap();
    assert_eq!(checked["ok"], true, "{checked}");
    assert_eq!(checked["errors"], 0);
    let doctor = root.call("run_doctor", json!({})).await.unwrap();
    assert!(doctor["findings"].is_array());
    assert_eq!(doctor["repositories_checked"], 1);
    let repaired = root.call("run_doctor", json!({"repair": true})).await.unwrap();
    assert!(repaired["findings"].is_array());

    // A SQLite instance is backed up into an archive; a PostgreSQL one with pg_dump.
    if !cove_core::POSTGRES {
        // A backup lands in the instance's own backups directory.
        let backup = root.call("create_backup", json!({})).await.unwrap();
        let path = backup["path"]["text"].as_str().unwrap();
        assert!(
            path.contains("/backups/ferabido-cove-backup-") && path.ends_with(".tar.gz"),
            "{path}"
        );
        assert!(std::path::Path::new(path).is_file());
        assert!(backup["bytes"].as_u64().unwrap() > 0);
        // The archive restores.
        let target = tempfile::tempdir().unwrap();
        let restored = target.path().join("restored");
        cove_core::backup::restore_archive(std::path::Path::new(path), &restored).unwrap();
        assert!(restored.join("ferabido-cove.db").is_file());
    }

    // Not for others; a token with read:admin only reads.
    for tool in [
        "get_system_overview",
        "list_scheduled_tasks",
        "get_recent_log_entries",
        "list_fixed_settings",
        "create_backup",
        "run_doctor",
        "run_repository_maintenance",
    ] {
        assert_eq!(
            alice.call(tool, json!({})).await.unwrap_err()["code"],
            "forbidden",
            "{tool}"
        );
    }
    assert!(reader.call("get_system_overview", json!({})).await.is_ok());
    server.shutdown().await;
}
