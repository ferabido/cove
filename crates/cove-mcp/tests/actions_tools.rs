//! The `actions` tools (E22.12) through an MCP client: a run that fails is found step by step, workflows
//! are started and listed, runs are cancelled and repeated, and secrets are saved without ever coming back.

mod support;

use cove_core::Actor;
use cove_core::actions::RunnerScope;
use cove_core::actions::runners;
use cove_core::actions::tasks::{LogRow, LogUpload, StepReport, TaskReport, TaskResult};
use cove_test::{FakeRunner, TestServer};
use serde_json::{Value, json};
use support::{Client, connect, create_token, create_user};

const WORKFLOW: &str = "name: CI
on:
  push:
  workflow_dispatch:
    inputs:
      level:
        required: true
        type: choice
        options: [fast, full]
jobs:
  test:
    runs-on: linux
    steps:
      - run: cargo build
      - run: cargo test
";

async fn client_of(server: &TestServer, user: &str) -> Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

fn rows(lines: &[&str]) -> Vec<LogRow> {
    lines
        .iter()
        .map(|l| LogRow {
            time: None,
            content: (*l).to_owned(),
        })
        .collect()
}

fn step(id: i64, name: &str, result: TaskResult, index: i64, length: i64) -> StepReport {
    StepReport {
        id,
        name: name.to_owned(),
        stage: 2,
        result,
        log_index: index,
        log_length: length,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_failing_step_of_a_run_is_found_through_the_tools() {
    let server = TestServer::start().await;
    let ctx = server.services();
    for name in ["alice", "bob"] {
        create_user(ctx, name, None, false).await;
    }
    let alice = client_of(&server, "alice").await;
    let bob = client_of(&server, "bob").await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    // The workflow arrives with a commit; that push starts a run.
    alice
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "ci", "files": [
                {"action": "write", "path": ".gitea/workflows/ci.yml", "content": WORKFLOW},
            ]}),
        )
        .await
        .unwrap();
    ctx.events().wait_idle().await;

    let workflows = alice
        .call("list_workflows", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(workflows["workflows"][0]["dispatchable"], true);
    assert_eq!(
        workflows["workflows"][0]["events"],
        json!(["push", "workflow_dispatch"])
    );

    let runs = bob
        .call("list_workflow_runs", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(runs["items"].as_array().unwrap().len(), 1);
    assert_eq!(runs["items"][0]["status"], "waiting");
    assert_eq!(runs["items"][0]["event"], "push");

    // A runner takes the job: the first step passes, the second fails with the reason in its log.
    let registration = runners::reset_registration_token(ctx, &Actor::System, RunnerScope::Instance)
        .await
        .unwrap()
        .value;
    let runner = FakeRunner::register(&server, &registration, "fake", &["linux"])
        .await
        .unwrap();
    let task = runner.fetch_task(0).await.task.expect("a task");
    runner
        .update_log(LogUpload {
            task_id: task.id,
            index: 0,
            rows: rows(&[
                "Compiling app",
                "Finished build",
                "running 3 tests",
                "test parse ... ok",
                "test add ... FAILED",
                "assertion failed: 2 + 2 == 5",
            ]),
            no_more: true,
        })
        .await;
    runner
        .update_task(TaskReport {
            id: task.id,
            result: TaskResult::Failure,
            reported_steps: vec![
                step(0, "cargo build", TaskResult::Success, 0, 2),
                step(1, "cargo test", TaskResult::Failure, 2, 4),
            ],
            ..Default::default()
        })
        .await;

    let run = bob
        .call("get_workflow_run", json!({"repository": repo, "run": 1}))
        .await
        .unwrap();
    assert_eq!(run["status"], "failure");
    let failed = run["failed_jobs"][0].as_i64().expect("a failed job");
    assert_eq!(run["jobs"][0]["id"], failed);

    let log = bob
        .call(
            "get_job_log",
            json!({"repository": repo, "run": 1, "job": failed}),
        )
        .await
        .unwrap();
    assert_eq!(log["failed_steps"][0]["text"], "cargo test");
    assert_eq!(log["steps"][1]["log_index"], 2);
    assert_eq!(log["total_lines"], 6);
    assert_eq!(log["log"]["untrusted"], true);

    // Read exactly the failing step's range, search, and the tail.
    let range = bob
        .call(
            "get_job_log",
            json!({"repository": repo, "run": 1, "job": failed, "from": 2, "limit": 4}),
        )
        .await
        .unwrap();
    assert_eq!(range["first_line"], 2);
    assert!(
        range["log"]["text"]
            .as_str()
            .unwrap()
            .contains("4: test add ... FAILED")
    );
    let found = bob
        .call(
            "get_job_log",
            json!({"repository": repo, "run": 1, "job": failed, "search": "assertion"}),
        )
        .await
        .unwrap();
    assert_eq!(found["first_line"], 5);
    let tail = bob
        .call(
            "get_job_log",
            json!({"repository": repo, "run": 1, "job": failed, "tail": 1}),
        )
        .await
        .unwrap();
    assert_eq!(tail["log"]["text"], "5: assertion failed: 2 + 2 == 5\n");
    let both = bob
        .call(
            "get_job_log",
            json!({"repository": repo, "run": 1, "job": failed, "tail": 1, "search": "x"}),
        )
        .await
        .unwrap_err();
    assert_eq!(both["code"], "invalid");

    // Filters, and a run the reader may not change.
    let none = bob
        .call(
            "list_workflow_runs",
            json!({"repository": repo, "status": "success"}),
        )
        .await
        .unwrap();
    assert!(none["items"].as_array().unwrap().is_empty());
    assert_eq!(
        bob.call(
            "list_workflow_runs",
            json!({"repository": repo, "status": "nonsense"})
        )
        .await
        .unwrap_err()["code"],
        "invalid"
    );
    assert_eq!(
        bob.call("rerun_workflow_run", json!({"repository": repo, "run": 1}))
            .await
            .unwrap_err()["code"],
        "forbidden"
    );

    // Dispatch checks its inputs; rerun and cancel work for the owner.
    let bad = alice
        .call(
            "dispatch_workflow",
            json!({"repository": repo, "workflow": "ci.yml", "inputs": {"level": "x"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "inputs.level");
    let started = alice
        .call(
            "dispatch_workflow",
            json!({"repository": repo, "workflow": "ci.yml", "inputs": {"level": "fast"}}),
        )
        .await
        .unwrap();
    assert_eq!(started["run"], 2);
    let cancelled = alice
        .call("cancel_workflow_run", json!({"repository": repo, "run": 2}))
        .await
        .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    let again = alice
        .call("rerun_workflow_run", json!({"repository": repo, "run": 1}))
        .await
        .unwrap();
    assert_eq!(again["status"], "waiting");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_and_variables_are_saved_listed_by_name_and_deleted() {
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    create_user(server.services(), "root", None, true).await;
    let alice = client_of(&server, "alice").await;
    let bob = client_of(&server, "bob").await;
    let root = client_of(&server, "root").await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    let saved = alice
        .call(
            "set_action_secret",
            json!({"repository": repo, "name": "deploy_key", "value": "hunter2-very-secret"}),
        )
        .await
        .unwrap();
    assert_eq!(saved["name"], "DEPLOY_KEY");
    assert!(!saved.to_string().contains("hunter2"));
    let list = alice
        .call("list_action_secrets", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(list["items"][0]["name"], "DEPLOY_KEY");
    assert!(!list.to_string().contains("hunter2"));
    assert_eq!(
        bob.call("list_action_secrets", json!({"repository": repo}))
            .await
            .unwrap_err()["code"],
        "forbidden"
    );
    assert_eq!(
        alice
            .call(
                "set_action_secret",
                json!({"repository": repo, "name": "GITHUB_X", "value": "v"})
            )
            .await
            .unwrap_err()["code"],
        "invalid"
    );
    // The value never lands in the audit trail.
    let trail: Value = root
        .call("list_tool_calls", json!({"tool": "set_action_secret"}))
        .await
        .unwrap();
    assert!(!trail.to_string().contains("hunter2"));

    alice
        .call(
            "set_action_variable",
            json!({"repository": repo, "name": "mode", "value": "fast"}),
        )
        .await
        .unwrap();
    let vars = bob
        .call("list_action_variables", json!({"repository": repo}))
        .await;
    // Reading variables is for those who manage the repository.
    assert!(vars.is_err());
    let vars = alice
        .call("list_action_variables", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(vars["items"][0]["value"]["text"], "fast");

    // The instance scope is for administrators; the owner scope for the owner.
    assert_eq!(
        alice
            .call(
                "set_action_secret",
                json!({"instance": true, "name": "G", "value": "v"})
            )
            .await
            .unwrap_err()["code"],
        "forbidden"
    );
    root.call(
        "set_action_secret",
        json!({"instance": true, "name": "G", "value": "v"}),
    )
    .await
    .unwrap();
    alice
        .call(
            "set_action_secret",
            json!({"owner": "alice", "name": "OWN", "value": "v"}),
        )
        .await
        .unwrap();
    assert_eq!(
        alice
            .call(
                "delete_action_secret",
                json!({"owner": "alice", "name": "OWN", "confirm": "wrong"})
            )
            .await
            .unwrap_err()["code"],
        "invalid"
    );
    alice
        .call(
            "delete_action_secret",
            json!({"owner": "alice", "name": "OWN", "confirm": "own"}),
        )
        .await
        .unwrap();
    alice
        .call(
            "delete_action_variable",
            json!({"repository": repo, "name": "MODE", "confirm": "MODE"}),
        )
        .await
        .unwrap();
    assert!(
        alice
            .call("list_action_variables", json!({"repository": repo}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    server.shutdown().await;
}
