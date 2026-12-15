//! The job tools (E01.11) through an MCP client: administrators list, count, retry and delete jobs.

mod support;

use std::time::Duration;

use cove_core::Actor;
use cove_core::jobs::{self, NewJob};
use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn administrators_inspect_retry_and_delete_dead_jobs() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let url = server.url("/mcp?toolsets=admin");
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;

    // No handler is registered for this name: the worker parks the job as dead at once.
    let job = NewJob::new("no.such.handler")
        .payload(&json!({"to": "a@example.com"}))
        .unwrap();
    let id = jobs::enqueue(ctx, &Actor::System, &job).await.unwrap().id();
    let mut dead = json!(null);
    for _ in 0..100 {
        let listing = root.call("list_jobs", json!({"state": "dead"})).await.unwrap();
        if !listing["items"].as_array().unwrap().is_empty() {
            dead = listing["items"][0].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(dead["id"], id);
    assert_eq!(dead["name"], "no.such.handler");
    assert_eq!(dead["state"], "dead");
    assert_eq!(dead["attempts"], 1);
    assert!(
        dead["last_error"]["text"]
            .as_str()
            .unwrap()
            .contains("no handler")
    );
    assert!(
        dead["payload"]["text"]
            .as_str()
            .unwrap()
            .contains("a@example.com")
    );

    let counts = root.call("get_job_counts", json!({})).await.unwrap();
    assert_eq!(counts["counts"][0]["name"], "no.such.handler");
    assert_eq!(counts["counts"][0]["state"], "dead");
    assert_eq!(counts["counts"][0]["count"], 1);

    // Retrying makes it pending with fresh attempts (it dies again without a handler).
    let retried = root.call("retry_job", json!({"job": id})).await.unwrap();
    assert_eq!(retried["attempts"], 0);
    assert_eq!(retried["state"], "pending");

    // Deleting needs the job's name.
    let wrong = root
        .call("delete_job", json!({"job": id, "confirm": "other"}))
        .await
        .unwrap_err();
    assert_eq!(wrong["code"], "invalid");
    let mut deleted = None;
    for _ in 0..100 {
        match root
            .call("delete_job", json!({"job": id, "confirm": "no.such.handler"}))
            .await
        {
            Ok(done) => {
                deleted = Some(done);
                break;
            }
            // Running right now: wait for it to die again.
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    assert_eq!(deleted.unwrap()["id"], id);
    let after = root.call("list_jobs", json!({})).await.unwrap();
    assert!(after["items"].as_array().unwrap().is_empty());

    // Not for others.
    for tool in ["list_jobs", "get_job_counts"] {
        assert_eq!(
            alice.call(tool, json!({})).await.unwrap_err()["code"],
            "forbidden"
        );
    }
    let gone = root.call("retry_job", json!({"job": id})).await.unwrap_err();
    assert_eq!(gone["code"], "not_found");
}
