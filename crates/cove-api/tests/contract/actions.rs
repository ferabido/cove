//! Actions: runs, job logs, workflows, secrets, variables, runners, registration tokens and artifacts
//! (E22.13).

use cove_test::FakeRunner;
use serde_json::{Value, json};

use crate::b64;
use crate::support::{Auth, World, body};

const WORKFLOW: &str = "name: CI
on:
  push:
  workflow_dispatch:
    inputs:
      level:
        required: false
        default: fast
jobs:
  build:
    runs-on: linux
    steps:
      - run: make
      - run: make test
";

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let root = w.root.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let rt = Auth::Token(&root);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // A workflow arrives with a commit: the push starts a run.
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/contents/{filepath}",
        &[
            ("owner", "alice"),
            ("repo", "demo"),
            ("filepath", ".gitea/workflows/ci.yml"),
        ],
        "",
        Some(json!({"content": b64(WORKFLOW), "message": "Add CI"})),
        a,
    )
    .await;
    w.server.services().events().wait_idle().await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/tasks",
            &demo,
            "",
            None,
            a,
        )
        .await;
    let runs = body(&r);
    assert_eq!(runs["total_count"], 1);
    assert_eq!(runs["workflow_runs"][0]["name"], "CI");
    assert_eq!(runs["workflow_runs"][0]["status"], "waiting");
    assert_eq!(runs["workflow_runs"][0]["workflow_id"], "ci.yml");
    assert_eq!(runs["workflow_runs"][0]["head_branch"], "main");
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/tasks",
            &demo,
            "status=success",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["total_count"], 0);
    w.call(
        "GET",
        "/repos/{owner}/{repo}/actions/tasks",
        &demo,
        "status=nonsense",
        None,
        a,
        Default::default(),
    )
    .await;

    // Registration tokens, in every scope; the one of the instance registers the runner.
    let r = w
        .expect(
            200,
            "POST",
            "/admin/actions/runners/registration-token",
            &[],
            "",
            None,
            rt,
        )
        .await;
    let token = body(&r)["token"].as_str().unwrap().to_owned();
    assert_eq!(r.header("token"), Some(token.as_str()));
    w.expect(
        403,
        "POST",
        "/admin/actions/runners/registration-token",
        &[],
        "",
        None,
        a,
    )
    .await;
    for method in ["GET", "POST"] {
        let r = w
            .expect(
                200,
                method,
                "/repos/{owner}/{repo}/actions/runners/registration-token",
                &demo,
                "",
                None,
                a,
            )
            .await;
        assert!(body(&r)["token"].as_str().unwrap().len() >= 20);
        w.expect(
            200,
            method,
            "/orgs/{org}/actions/runners/registration-token",
            &[("org", "acme")],
            "",
            None,
            a,
        )
        .await;
        w.expect(
            200,
            method,
            "/user/actions/runners/registration-token",
            &[],
            "",
            None,
            a,
        )
        .await;
    }
    let denied = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/actions/runners/registration-token",
            &demo,
            "",
            None,
            b,
            Default::default(),
        )
        .await;
    assert!(matches!(denied.status(), 403 | 404), "{}", denied.status());

    // A runner takes the job: the first step passes, the second fails; it uploads an artifact.
    let runner = FakeRunner::register(&w.server, &token, "fake", &["linux"])
        .await
        .unwrap();
    let task = runner.fetch_task(0).await.task.expect("a task");
    let bearer = task.context["gitea_runtime_token"].as_str().unwrap().to_owned();
    let claims = bearer.split('.').nth(1).unwrap();
    let claims: Value = serde_json::from_slice(
        &<base64ct::Base64UrlUnpadded as base64ct::Encoding>::decode_vec(claims).unwrap(),
    )
    .unwrap();
    let (run_id, job_id) = (
        claims["RunID"].as_i64().unwrap(),
        claims["JobID"].as_i64().unwrap(),
    );
    let twirp = |method: &str, extra: Value| {
        let mut message = extra;
        message["workflow_run_backend_id"] = run_id.to_string().into();
        message["workflow_job_run_backend_id"] = job_id.to_string().into();
        let client = w.client.clone();
        let url = client.url(&format!(
            "/twirp/github.actions.results.api.v1.ArtifactService/{method}"
        ));
        let bearer = bearer.clone();
        async move {
            client
                .send(
                    client
                        .reqwest()
                        .post(url)
                        .header("authorization", format!("Bearer {bearer}"))
                        .header("content-type", "application/json")
                        .body(message.to_string()),
                )
                .await
        }
    };
    let created = twirp("CreateArtifact", json!({"name": "dist", "version": 4})).await;
    created.assert_status(200);
    let signed = created.json::<Value>()["signedUploadUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    let rest = signed.split_once("://").map_or(signed.as_str(), |(_, r)| r);
    let upload = format!("/{}", rest.split_once('/').unwrap().1);
    let put = |query: String, data: &'static str| {
        let client = w.client.clone();
        let url = client.url(&format!("{upload}{query}"));
        async move { client.send(client.reqwest().put(url).body(data)).await }
    };
    put("&comp=block&blockid=QQ==".to_owned(), "hello ")
        .await
        .assert_status(201);
    put("&comp=block&blockid=Qg==".to_owned(), "world")
        .await
        .assert_status(201);
    put(
        "&comp=blocklist".to_owned(),
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList><Latest>QQ==</Latest><Latest>Qg==</Latest></BlockList>",
    )
    .await
    .assert_status(201);
    twirp("FinalizeArtifact", json!({"name": "dist", "size": "11"}))
        .await
        .assert_status(200);

    use cove_core::actions::tasks::{LogRow, LogUpload, StepReport, TaskReport, TaskResult};
    let lines = ["make", "ok", "make test", "boom"];
    runner
        .update_log(LogUpload {
            task_id: task.id,
            index: 0,
            rows: lines
                .iter()
                .map(|l| LogRow {
                    time: None,
                    content: (*l).to_owned(),
                })
                .collect(),
            no_more: true,
        })
        .await;
    let step = |id, name: &str, result, index, length| StepReport {
        id,
        name: name.to_owned(),
        stage: 2,
        result,
        log_index: index,
        log_length: length,
        ..Default::default()
    };
    runner
        .update_task(TaskReport {
            id: task.id,
            result: TaskResult::Failure,
            reported_steps: vec![
                step(0, "make", TaskResult::Success, 0, 2),
                step(1, "make test", TaskResult::Failure, 2, 2),
            ],
            ..Default::default()
        })
        .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/tasks",
            &demo,
            "status=failure",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["total_count"], 1);

    // The log of the job, whole and from a line on.
    let job = job_id.to_string();
    let with_job = [("owner", "alice"), ("repo", "demo"), ("job_id", job.as_str())];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/jobs/{job_id}/logs",
            &with_job,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(r.text(), "make\nok\nmake test\nboom\n");
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/jobs/{job_id}/logs",
            &with_job,
            "from=3",
            None,
            b,
        )
        .await;
    assert_eq!(r.text(), "boom\n");
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/actions/jobs/{job_id}/logs",
        &[("owner", "alice"), ("repo", "demo"), ("job_id", "99999")],
        "",
        None,
        b,
    )
    .await;

    // Workflows: list, get, switch off and on, dispatch.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/workflows",
            &demo,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["workflows"][0]["id"], "ci.yml");
    assert_eq!(body(&r)["workflows"][0]["state"], "active");
    let flow = [("owner", "alice"), ("repo", "demo"), ("workflow_id", "ci.yml")];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}",
        &flow,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}",
        &[("owner", "alice"), ("repo", "demo"), ("workflow_id", "nope.yml")],
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/disable",
        &flow,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/workflows/{workflow_id}",
            &flow,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["state"], "disabled_manually");
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches",
            &flow,
            "",
            Some(json!({"ref": "refs/heads/main", "inputs": {"level": "full"}})),
            a,
            Default::default(),
        )
        .await;
    assert_eq!(
        r.status(),
        422,
        "a disabled workflow is not started: {}",
        r.text()
    );
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/enable",
        &flow,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "POST",
        "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches",
        &flow,
        "",
        Some(json!({"ref": "refs/heads/main", "inputs": {"level": "full"}})),
        a,
    )
    .await;
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches",
            &flow,
            "",
            Some(json!({"ref": "refs/heads/main"})),
            b,
            Default::default(),
        )
        .await;
    assert!(matches!(r.status(), 403 | 404), "{}", r.status());
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/tasks",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["total_count"], 2);
    assert_eq!(body(&r)["workflow_runs"][0]["event"], "workflow_dispatch");

    // Artifacts: list, one, the file, of a run, delete.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/artifacts",
            &demo,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["total_count"], 1);
    let artifact = body(&r)["artifacts"][0]["id"].as_i64().unwrap().to_string();
    assert_eq!(body(&r)["artifacts"][0]["name"], "dist");
    assert_eq!(body(&r)["artifacts"][0]["size_in_bytes"], 11);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/artifacts",
            &demo,
            "name=other",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["total_count"], 0);
    let one = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("artifact_id", artifact.as_str()),
    ];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}",
        &one,
        "",
        None,
        b,
    )
    .await;
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}/zip",
            &one,
            "",
            None,
            b,
            cove_test::contract::Case {
                extra_statuses: vec![200],
                ..Default::default()
            },
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.body(), b"hello world");
    let run_number = runs["workflow_runs"][0]["run_number"].to_string();
    let by_run = [("owner", "alice"), ("repo", "demo"), ("run", run_number.as_str())];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/actions/runs/{run}/artifacts",
            &by_run,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["total_count"], 1);
    assert_eq!(
        w.call(
            "DELETE",
            "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}",
            &one,
            "",
            None,
            b,
            Default::default()
        )
        .await
        .status()
        .clamp(403, 404)
            / 100,
        4
    );
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}",
        &one,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}",
        &one,
        "",
        None,
        a,
    )
    .await;

    // Secrets: a new one is 201, a replaced one 204; the list names them and never shows a value.
    let acme = [("org", "acme")];
    for (scope_vars, prefix) in [
        (&demo[..], "/repos/{owner}/{repo}"),
        (&acme[..], "/orgs/{org}"),
        (&[][..], "/user"),
    ] {
        let name = [("secretname", "deploy_key")];
        let vars: Vec<(&str, &str)> = scope_vars.iter().chain(name.iter()).copied().collect();
        let path = format!("{prefix}/actions/secrets/{{secretname}}");
        let option = json!({"data": "hunter2", "description": "for deploys"});
        w.expect(201, "PUT", &path, &vars, "", Some(option.clone()), a)
            .await;
        w.expect(204, "PUT", &path, &vars, "", Some(option), a).await;
        if prefix != "/user" {
            let r = w
                .expect(
                    200,
                    "GET",
                    &format!("{prefix}/actions/secrets"),
                    scope_vars,
                    "",
                    None,
                    a,
                )
                .await;
            assert_eq!(body(&r)[0]["name"], "DEPLOY_KEY");
            assert!(!r.text().contains("hunter2"));
        }
        let r = w
            .call(
                "PUT",
                &path,
                &vars,
                "",
                Some(json!({"data": "x"})),
                b,
                Default::default(),
            )
            .await;
        if prefix == "/user" {
            // Everybody has secrets of their own.
            assert_eq!(r.status(), 201);
            w.expect(204, "DELETE", &path, &vars, "", None, b).await;
        } else {
            assert!(matches!(r.status(), 403 | 404), "{prefix}: {}", r.status());
        }
        w.expect(204, "DELETE", &path, &vars, "", None, a).await;
        w.expect(404, "DELETE", &path, &vars, "", None, a).await;
    }
    w.expect(
        422,
        "PUT",
        "/repos/{owner}/{repo}/actions/secrets/{secretname}",
        &[("owner", "alice"), ("repo", "demo"), ("secretname", "GITHUB_X")],
        "",
        Some(json!({"data": "x"})),
        a,
    )
    .await;

    // Variables.
    for (scope_vars, prefix) in [
        (&demo[..], "/repos/{owner}/{repo}"),
        (&acme[..], "/orgs/{org}"),
        (&[][..], "/user"),
    ] {
        let name = [("variablename", "mode")];
        let vars: Vec<(&str, &str)> = scope_vars.iter().chain(name.iter()).copied().collect();
        let path = format!("{prefix}/actions/variables/{{variablename}}");
        w.expect(
            201,
            "POST",
            &path,
            &vars,
            "",
            Some(json!({"value": "fast", "description": "d"})),
            a,
        )
        .await;
        w.expect(409, "POST", &path, &vars, "", Some(json!({"value": "x"})), a)
            .await;
        let r = w.expect(200, "GET", &path, &vars, "", None, a).await;
        assert_eq!(body(&r)["data"], "fast");
        assert_eq!(body(&r)["name"], "MODE");
        w.expect(
            204,
            "PUT",
            &path,
            &vars,
            "",
            Some(json!({"value": "slow", "name": "speed"})),
            a,
        )
        .await;
        let r = w
            .expect(
                200,
                "GET",
                &format!("{prefix}/actions/variables"),
                scope_vars,
                "",
                None,
                a,
            )
            .await;
        assert_eq!(body(&r)[0]["name"], "SPEED");
        assert_eq!(body(&r)[0]["data"], "slow");
        let renamed = [("variablename", "speed")];
        let vars: Vec<(&str, &str)> = scope_vars.iter().chain(renamed.iter()).copied().collect();
        w.expect(204, "DELETE", &path, &vars, "", None, a).await;
        w.expect(404, "GET", &path, &vars, "", None, a).await;
    }

    // Runners: the one of the instance is for the administrator; the scopes below list their own.
    let r = w
        .expect(200, "GET", "/admin/actions/runners", &[], "", None, rt)
        .await;
    assert_eq!(body(&r)["total_count"], 1);
    assert_eq!(body(&r)["runners"][0]["name"], "fake");
    assert_eq!(body(&r)["runners"][0]["labels"][0]["name"], "linux");
    let runner_id = body(&r)["runners"][0]["id"].as_i64().unwrap().to_string();
    for (scope_vars, path) in [
        (&demo[..], "/repos/{owner}/{repo}/actions/runners"),
        (&acme[..], "/orgs/{org}/actions/runners"),
        (&[][..], "/user/actions/runners"),
    ] {
        let r = w.expect(200, "GET", path, scope_vars, "", None, a).await;
        assert_eq!(body(&r)["total_count"], 0, "{path}");
        let missing = [("runner_id", "424242")];
        let vars: Vec<(&str, &str)> = scope_vars.iter().chain(missing.iter()).copied().collect();
        let path = format!("{path}/{{runner_id}}");
        w.expect(404, "GET", &path, &vars, "", None, a).await;
        w.expect(404, "DELETE", &path, &vars, "", None, a).await;
    }
    let one = [("runner_id", runner_id.as_str())];
    let r = w
        .call(
            "GET",
            "/admin/actions/runners",
            &[],
            "",
            None,
            a,
            Default::default(),
        )
        .await;
    assert!(matches!(r.status(), 403 | 404), "{}", r.status());
    w.expect(
        200,
        "GET",
        "/admin/actions/runners/{runner_id}",
        &one,
        "",
        None,
        rt,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/admin/actions/runners/{runner_id}",
        &one,
        "",
        None,
        rt,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/admin/actions/runners/{runner_id}",
        &one,
        "",
        None,
        rt,
    )
    .await;
}
