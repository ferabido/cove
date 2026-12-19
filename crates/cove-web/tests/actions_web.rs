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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn artifacts_are_listed_downloaded_and_deleted_on_the_run_page() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    create_repo(ctx, "alice", "ci", Visibility::Public).await;
    let work = Work::new(&git, &server, &token, "alice", "ci");
    work.commit("w", &[(".gitea/workflows/ci.yml", WORKFLOW.as_bytes())]);
    work.push(&["main"]);
    ctx.events().wait_idle().await;
    let registration = runners::reset_registration_token(ctx, &Actor::System, RunnerScope::Instance)
        .await
        .unwrap()
        .value;
    let runner = FakeRunner::register(&server, &registration, "fake", &["ubuntu-latest"])
        .await
        .unwrap();
    let task = runner.fetch_task(0).await.task.expect("a task");

    // The job uploads an artifact through the toolkit's service.
    let auth =
        cove_core::actions::results::authenticate(ctx, task.context["gitea_runtime_token"].as_str().unwrap())
            .await
            .unwrap();
    let ids = serde_json::json!({
        "workflow_run_backend_id": auth.run.get().to_string(),
        "workflow_job_run_backend_id": auth.job.get().to_string(),
    });
    let call = |method: &'static str, mut body: serde_json::Value| {
        let ids = ids.clone();
        async move {
            body["workflow_run_backend_id"] = ids["workflow_run_backend_id"].clone();
            let out =
                cove_core::actions::results::artifact_call(ctx, &auth, method, body.to_string().as_bytes())
                    .await
                    .unwrap();
            serde_json::from_slice::<serde_json::Value>(&out).unwrap()
        }
    };
    let created = call("CreateArtifact", serde_json::json!({"name": "report"})).await;
    let url = created["signedUploadUrl"].as_str().unwrap();
    let query = url.split_once('?').unwrap().1;
    let pick = |name: &str| {
        query
            .split('&')
            .find_map(|p| p.strip_prefix(&format!("{name}=")))
            .unwrap()
            .to_owned()
    };
    let signed = cove_core::actions::results::verify_signed(
        ctx,
        "UploadArtifact",
        &cove_core::actions::results::SignedQuery {
            sig: pick("sig"),
            expires: pick("expires"),
            artifact_name: pick("artifactName"),
            task_id: pick("taskID"),
        },
    )
    .await
    .unwrap();
    let mut writer = cove_core::actions::results::begin_chunk(ctx).await.unwrap();
    writer.write(b"PK-zip-bytes").await.unwrap();
    cove_core::actions::results::put_chunk(ctx, &signed, "block", None, writer)
        .await
        .unwrap();
    call("FinalizeArtifact", serde_json::json!({"name": "report"})).await;

    let anon = server.client();
    let page = anon.get("/alice/ci/actions/runs/1").await;
    page.page().assert_exists("#artifact-list");
    assert!(page.text().contains("report"));
    let download = anon.get("/alice/ci/actions/runs/1/artifacts/1").await;
    download.assert_status(200);
    assert_eq!(download.body(), b"PK-zip-bytes");
    assert!(
        download
            .header("content-disposition")
            .unwrap()
            .contains("report.zip")
    );
    assert_eq!(
        anon.get("/alice/ci/actions/runs/2/artifacts/1").await.status(),
        404
    );
    // Only a writer sees and uses the delete button.
    let bob = server.client();
    sign_in(&bob, "bob").await;
    assert!(
        !bob.get("/alice/ci/actions/runs/1")
            .await
            .text()
            .contains("/delete")
    );
    let alice = server.client();
    sign_in(&alice, "alice").await;
    assert!(
        alice
            .get("/alice/ci/actions/runs/1")
            .await
            .text()
            .contains("/artifacts/1/delete")
    );
    let csrf = alice.csrf_token("/alice/ci/actions/runs/1").await;
    alice
        .post_form_csrf("/alice/ci/actions/runs/1/artifacts/1/delete", &csrf, &[])
        .await
        .assert_status(303);
    alice
        .get("/alice/ci/actions/runs/1")
        .await
        .page()
        .assert_exists("#no-artifacts");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_actions_settings_switch_the_tab_manage_secrets_and_runners() {
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    create_repo(ctx, "alice", "ci", Visibility::Public).await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let bob = server.client();
    sign_in(&bob, "bob").await;

    let page = alice.get("/alice/ci/settings/actions").await;
    page.assert_status(200);
    page.page().assert_exists("#actions-switch");
    page.page().assert_exists("a.tab[href='/alice/ci/actions']");
    assert_eq!(bob.get("/alice/ci/settings/actions").await.status(), 403);

    // A secret is saved, listed by name and never shown with its value.
    let csrf = alice.csrf_token("/alice/ci/settings/actions").await;
    alice
        .post_form_csrf(
            "/alice/ci/settings/actions/secrets",
            &csrf,
            &[("name", "deploy_key"), ("value", "hunter2-secret")],
        )
        .await
        .assert_status(303);
    let page = alice.get("/alice/ci/settings/actions").await;
    assert!(page.text().contains("DEPLOY_KEY"));
    assert!(!page.text().contains("hunter2-secret"));
    alice
        .post_form_csrf(
            "/alice/ci/settings/actions/variables",
            &csrf,
            &[("name", "mode"), ("value", "fast")],
        )
        .await
        .assert_status(303);
    assert!(
        alice
            .get("/alice/ci/settings/actions")
            .await
            .text()
            .contains("fast")
    );
    // A bad name is refused with the form.
    alice
        .post_form_csrf(
            "/alice/ci/settings/actions/secrets",
            &csrf,
            &[("name", "GITHUB_X"), ("value", "v")],
        )
        .await
        .assert_status(422);

    // The registration token is shown once, on the answer.
    let reset = alice
        .post_form_csrf("/alice/ci/settings/actions/runners/token", &csrf, &[])
        .await;
    reset.assert_status(200);
    reset.page().assert_exists("#registration-token");
    assert!(
        !alice
            .get("/alice/ci/settings/actions")
            .await
            .page()
            .exists("#registration-token")
    );

    // Switching Actions off removes the tab and the pages.
    alice
        .post_form_csrf("/alice/ci/settings/actions", &csrf, &[])
        .await
        .assert_status(303);
    assert_eq!(alice.get("/alice/ci/actions").await.status(), 404);
    let code = alice.get("/alice/ci").await;
    assert!(!code.page().exists("a.tab[href='/alice/ci/actions']"));
    // Back on.
    alice
        .post_form_csrf("/alice/ci/settings/actions", &csrf, &[("enabled", "1")])
        .await
        .assert_status(303);
    alice.get("/alice/ci/actions").await.assert_status(200);

    // The instance page is for administrators.
    assert_eq!(bob.get("/-/admin/actions").await.status(), 404);
    let root = server.client();
    sign_in(&root, "root").await;
    let admin_page = root.get("/-/admin/actions").await;
    admin_page.assert_status(200);
    admin_page.page().assert_exists("#actions-settings");
    let csrf = root.csrf_token("/-/admin/actions").await;
    root.post_form_csrf(
        "/-/admin/actions",
        &csrf,
        &[
            ("artifact_retention_days", "30"),
            ("artifact_max_mb", "100"),
            ("cache_retention_days", "3"),
            ("cache_limit_mb", "50"),
            ("run_retention_days", "60"),
        ],
    )
    .await
    .assert_status(303);
    assert!(root.get("/-/admin/actions").await.text().contains("value=\"30\""));
    root.post_form_csrf(
        "/-/admin/actions",
        &csrf,
        &[
            ("artifact_retention_days", "0"),
            ("artifact_max_mb", "100"),
            ("cache_retention_days", "3"),
            ("cache_limit_mb", "50"),
            ("run_retention_days", "60"),
        ],
    )
    .await
    .assert_status(422);
    server.shutdown().await;
}

/// E22.18: the runners, secrets and variables of an owner, on the settings pages of a user and of an
/// organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_settings_manage_runners_secrets_and_variables_of_a_user_and_an_organization() {
    use cove_core::orgs::{self, CreateOrganization};
    use cove_core::users::UserRef;
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: "acme".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let bob = server.client();
    sign_in(&bob, "bob").await;

    for (base, page_path) in [
        ("/user/settings/actions", "/user/settings/actions"),
        ("/org/acme/settings/actions", "/org/acme/settings/actions"),
    ] {
        let page = alice.get(page_path).await;
        page.assert_status(200);
        page.page().assert_exists("#action-secrets");
        page.page().assert_exists("#action-runners");
        // The other paths of the page show it too; an unknown one does not exist.
        alice.get(&format!("{base}/secrets")).await.assert_status(200);
        alice.get(&format!("{base}/runners")).await.assert_status(200);
        assert_eq!(alice.get(&format!("{base}/nothing")).await.status(), 404);

        let csrf = alice.csrf_token(page_path).await;
        alice
            .post_form_csrf(
                &format!("{base}/secrets"),
                &csrf,
                &[("name", "deploy_key"), ("value", "hunter2-secret")],
            )
            .await
            .assert_status(303);
        let page = alice.get(page_path).await;
        assert!(page.text().contains("DEPLOY_KEY"));
        assert!(!page.text().contains("hunter2-secret"));
        alice
            .post_form_csrf(
                &format!("{base}/variables"),
                &csrf,
                &[("name", "mode"), ("value", "fast")],
            )
            .await
            .assert_status(303);
        assert!(alice.get(page_path).await.text().contains("fast"));
        // A bad name is refused with the form.
        alice
            .post_form_csrf(
                &format!("{base}/secrets"),
                &csrf,
                &[("name", "GITHUB_X"), ("value", "v")],
            )
            .await
            .assert_status(422);
        // The registration token is shown once, on the answer.
        let reset = alice
            .post_form_csrf(&format!("{base}/runners/token"), &csrf, &[])
            .await;
        reset.assert_status(200);
        reset.page().assert_exists("#registration-token");
        assert!(!alice.get(page_path).await.page().exists("#registration-token"));
        // Delete.
        alice
            .post_form_csrf(
                &format!("{base}/secrets/delete"),
                &csrf,
                &[("name", "DEPLOY_KEY")],
            )
            .await
            .assert_status(303);
        alice
            .post_form_csrf(&format!("{base}/variables/delete"), &csrf, &[("name", "MODE")])
            .await
            .assert_status(303);
        let page = alice.get(page_path).await;
        assert!(!page.text().contains("DEPLOY_KEY"));
        page.page().assert_exists("#secrets-none");
        page.page().assert_exists("#variables-none");
    }
    // The organization page links from its settings.
    alice
        .get("/org/acme/settings")
        .await
        .page()
        .assert_exists("#org-actions-link");
    // A user's page is theirs alone, and bob does not manage acme.
    assert!(matches!(
        bob.get("/org/acme/settings/actions").await.status(),
        403 | 404
    ));
    let csrf = bob.csrf_token("/user/settings/actions").await;
    let refused = bob
        .post_form_csrf(
            "/org/acme/settings/actions/secrets",
            &csrf,
            &[("name", "X"), ("value", "v")],
        )
        .await
        .status();
    assert!(matches!(refused, 403 | 404), "{refused}");
    // Bob's own page does not list alice's scope.
    bob.get("/user/settings/actions").await.assert_status(200);
    server.shutdown().await;
}
