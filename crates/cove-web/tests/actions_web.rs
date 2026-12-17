//! E22.4 through a real server: a push starts a run, a fake runner takes the job and sends steps and log
//! lines, and the run pages show them (colours, folded steps, search), the live stream follows the running
//! job to its end, the badge shows the state, and the buttons need write access.

mod code_files_support;

use std::time::Duration;

use code_files_support::{Work, admin, create_repo, sign_in, token, user};
use cove_core::Actor;
use cove_core::actions::RunnerScope;
use cove_core::actions::runners;
use cove_core::actions::tasks::{LogRow, LogUpload, StepReport, TaskReport, TaskResult};
use cove_core::repos::Visibility;
use cove_test::{FakeRunner, GitClient, TestServer};

const WORKFLOW: &str = "name: CI
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: make
";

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
        started_at: Some(cove_core::Timestamp::from_unix_millis(1_767_225_600_000)),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_runs_a_job_whose_log_the_pages_show_and_follow() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    create_repo(ctx, "alice", "ci", Visibility::Public).await;
    let work = Work::new(&git, &server, &token, "alice", "ci");
    work.commit(
        "add the workflow",
        &[
            (".gitea/workflows/ci.yml", WORKFLOW.as_bytes()),
            ("README.md", b"# ci\n"),
        ],
    );
    work.push(&["main"]);
    ctx.events().wait_idle().await;

    let alice = server.client();
    sign_in(&alice, "alice").await;
    let bob = server.client();
    sign_in(&bob, "bob").await;
    let anon = server.client();

    // The run is there, waiting for a runner; the tab is in the header.
    let list = anon.get("/alice/ci/actions").await;
    list.assert_status(200);
    list.page().assert_exists("#run-1");
    list.page().assert_exists("a.tab[href='/alice/ci/actions']");
    let page = anon.get("/alice/ci/actions/runs/1").await;
    page.assert_status(200);
    page.page().assert_text("#run-status", "Waiting");
    anon.get("/alice/ci/actions?status=failure")
        .await
        .page()
        .assert_exists("#empty");
    anon.get("/alice/ci/actions?status=waiting")
        .await
        .page()
        .assert_exists("#run-1");

    // A runner takes the job and logs; the colours, the escaping and the steps show.
    let registration = runners::reset_registration_token(ctx, &Actor::System, RunnerScope::Instance)
        .await
        .unwrap()
        .value;
    let runner = FakeRunner::register(&server, &registration, "fake", &["ubuntu-latest"])
        .await
        .unwrap();
    let task = runner.fetch_task(0).await.task.expect("a task");

    // The job token works for git over HTTP: it reads the repository and cannot push.
    let job_token = task.context["token"].as_str().unwrap().to_owned();
    let job_url =
        server
            .url("/alice/ci.git")
            .replacen("http://", &format!("http://x-access-token:{job_token}@"), 1);
    assert!(
        git.run(&work.dir, ["ls-remote", job_url.as_str()])
            .contains("refs/heads/main")
    );
    work.commit("more", &[("b.txt", b"b\n")]);
    assert!(
        !git.output(&work.dir, ["push", "-q", job_url.as_str(), "main"])
            .success(),
        "a job token cannot push"
    );
    runner
        .update_log(LogUpload {
            task_id: task.id,
            index: 0,
            rows: rows(&["preparing", "\u{1b}[31mboom\u{1b}[0m <b>x</b>", "make: done"]),
            no_more: false,
        })
        .await;
    runner
        .update_task(TaskReport {
            id: task.id,
            reported_steps: vec![
                step(0, "Set up job", TaskResult::Success, 0, 1),
                step(1, "Build it", TaskResult::Unspecified, 1, 0),
            ],
            ..Default::default()
        })
        .await;
    let page = anon.get("/alice/ci/actions/runs/1").await;
    page.page().assert_text("#run-status", "Running");
    page.page().assert_exists("#step-0");
    page.page().assert_exists("#step-1[open]");
    page.page().assert_exists("#step-1 .ansi-f1");
    page.page().assert_text("#step-1 .ansi-f1", "boom");
    assert!(page.text().contains("&lt;b&gt;x&lt;/b&gt;"), "escaped");
    assert!(!page.text().contains("<b>x</b>"));
    let stream = page.text();
    assert!(stream.contains("data-log-stream="), "a running job is followed");

    // Search shows only the lines that match.
    let hits = anon.get("/alice/ci/actions/runs/1?job=1&q=MAKE").await;
    hits.page()
        .assert_text("#hit-count", "Lines containing this text: 1");
    assert!(hits.text().contains("make: done"));
    assert!(!hits.text().contains("preparing"));

    // The stream follows the job: the runner finishes while the browser listens.
    let finisher = {
        let runner = runner.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            runner
                .update_log(LogUpload {
                    task_id: task.id,
                    index: 3,
                    rows: rows(&["later line", "last line"]),
                    no_more: true,
                })
                .await;
            runner
                .update_task(TaskReport {
                    id: task.id,
                    result: TaskResult::Success,
                    reported_steps: vec![
                        step(0, "Set up job", TaskResult::Success, 0, 1),
                        step(1, "Build it", TaskResult::Success, 1, 4),
                    ],
                    ..Default::default()
                })
                .await;
        })
    };
    let streamed = tokio::time::timeout(
        Duration::from_secs(20),
        anon.get("/alice/ci/actions/runs/1/jobs/1/stream?from=3"),
    )
    .await
    .expect("the stream ends when the log is complete");
    finisher.await.unwrap();
    streamed.assert_status(200);
    assert_eq!(streamed.header("content-type"), Some("text/event-stream"));
    let body = streamed.text();
    assert!(body.contains("event: lines"), "{body}");
    assert!(
        body.contains("later line") && body.contains("last line"),
        "{body}"
    );
    assert!(body.contains("event: done"), "{body}");
    assert!(!body.contains("preparing"), "only the lines after `from`");

    // Done: no stream any more, the run is a success, and the badge says so.
    let page = anon.get("/alice/ci/actions/runs/1").await;
    page.page().assert_text("#run-status", "Success");
    assert!(!page.text().contains("data-log-stream="));
    assert!(page.text().contains("last line"));
    let badge = anon.get("/alice/ci/actions/workflows/ci.yml/badge.svg").await;
    badge.assert_status(200);
    assert_eq!(badge.header("content-type"), Some("image/svg+xml"));
    assert!(badge.text().contains("passing"));
    assert!(
        anon.get("/alice/ci/actions/workflows/ci.yml/badge.svg?branch=dev")
            .await
            .text()
            .contains("no runs")
    );

    // Buttons: only writers see them; running again makes a new attempt.
    page.page().assert_missing("#rerun-run");
    bob.get("/alice/ci/actions/runs/1")
        .await
        .page()
        .assert_missing("#rerun-run");
    let own = alice.get("/alice/ci/actions/runs/1").await;
    own.page().assert_exists("#rerun-run");
    own.page().assert_missing("#cancel-run");
    let csrf = alice.csrf_token("/alice/ci/actions/runs/1").await;
    alice
        .post_form_csrf("/alice/ci/actions/runs/1/rerun", &csrf, &[])
        .await
        .assert_status(303);
    let again = alice.get("/alice/ci/actions/runs/1").await;
    again.page().assert_text("#run-status", "Waiting");
    assert!(again.text().contains("Attempt 2"));
    let bob_csrf = bob.csrf_token("/alice/ci/actions/runs/1").await;
    bob.post_form_csrf("/alice/ci/actions/runs/1/cancel", &bob_csrf, &[])
        .await
        .assert_status(403);
    alice
        .post_form_csrf("/alice/ci/actions/runs/1/cancel", &csrf, &[])
        .await
        .assert_status(303);
    alice
        .get("/alice/ci/actions/runs/1")
        .await
        .page()
        .assert_text("#run-status", "Cancelled");

    server.assert_no_child_processes();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pages_of_a_private_repository_are_not_for_strangers() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    create_repo(ctx, "alice", "secret", Visibility::Private).await;
    let work = Work::new(&git, &server, &token, "alice", "secret");
    work.commit("w", &[(".gitea/workflows/ci.yml", WORKFLOW.as_bytes())]);
    work.push(&["main"]);
    ctx.events().wait_idle().await;

    let bob = server.client();
    sign_in(&bob, "bob").await;
    for path in [
        "/alice/secret/actions",
        "/alice/secret/actions/runs/1",
        "/alice/secret/actions/runs/1/jobs/1/stream",
        "/alice/secret/actions/workflows/ci.yml/badge.svg",
    ] {
        assert_eq!(bob.get(path).await.status(), 404, "{path}");
    }
    let alice = server.client();
    sign_in(&alice, "alice").await;
    alice.get("/alice/secret/actions/runs/1").await.assert_status(200);
    server.shutdown().await;
}
