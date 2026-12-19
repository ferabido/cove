//! The artifact and cache services of Actions over HTTP (E22.8, E22.9), called the way the toolkit's
//! `upload-artifact`, `download-artifact` and `cache` do: a push starts a run, a fake runner takes the job
//! and hands its step processes the runtime token, which they send as a bearer.

use cove_core::actions::RunnerScope;
use cove_core::actions::runners;
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::{FakeRunner, GitClient, TestClient, TestServer};

const WORKFLOW: &str = "name: CI
on: push
jobs:
  build:
    runs-on: linux
    steps: [{run: make}]
";

struct Job {
    server: TestServer,
    client: TestClient,
    bearer: String,
    run_id: i64,
    job_id: i64,
    _runner: FakeRunner,
}

async fn start() -> Option<Job> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "ci".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let token = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("alice".into())),
            name: "push".into(),
            scopes: Scopes::parse("write:repository").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .secret
    .expose()
    .to_owned();
    let dir = git.env().work_dir().join("work");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", dir.to_str().unwrap()],
    );
    std::fs::create_dir_all(dir.join(".gitea/workflows")).unwrap();
    std::fs::write(dir.join(".gitea/workflows/ci.yml"), WORKFLOW).unwrap();
    git.run(&dir, ["add", "-A"]);
    git.run(&dir, ["commit", "-q", "-m", "ci"]);
    let url = server
        .url("/alice/ci.git")
        .replacen("http://", &format!("http://alice:{token}@"), 1);
    git.run(&dir, ["push", "-q", url.as_str(), "main"]);
    ctx.events().wait_idle().await;

    let registration = runners::reset_registration_token(ctx, &Actor::System, RunnerScope::Instance)
        .await
        .unwrap()
        .value;
    let runner = FakeRunner::register(&server, &registration, "fake", &["linux"])
        .await
        .unwrap();
    let task = runner.fetch_task(0).await.task.expect("a task");
    let bearer = task.context["gitea_runtime_token"].as_str().unwrap().to_owned();
    let claims = bearer.split('.').nth(1).unwrap();
    let claims: serde_json::Value = serde_json::from_slice(
        &<base64ct::Base64UrlUnpadded as base64ct::Encoding>::decode_vec(claims).unwrap(),
    )
    .unwrap();
    let (run_id, job_id) = (
        claims["RunID"].as_i64().unwrap(),
        claims["JobID"].as_i64().unwrap(),
    );
    let client = server.client();
    Some(Job {
        server,
        client,
        bearer,
        run_id,
        job_id,
        _runner: runner,
    })
}

impl Job {
    /// The path and query of a URL the server gave (its host is the configured base, not the test's).
    fn local(&self, url: &str) -> String {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        format!("/{}", rest.split_once('/').unwrap().1)
    }

    async fn twirp(&self, method: &str, body: serde_json::Value) -> cove_test::TestResponse {
        let mut body = body;
        body["workflow_run_backend_id"] = self.run_id.to_string().into();
        body["workflow_job_run_backend_id"] = self.job_id.to_string().into();
        self.client
            .send(
                self.client
                    .reqwest()
                    .post(self.client.url(&format!(
                        "/twirp/github.actions.results.api.v1.ArtifactService/{method}"
                    )))
                    .header("authorization", format!("Bearer {}", self.bearer))
                    .header("content-type", "application/json")
                    .body(body.to_string()),
            )
            .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_artifact_and_download_artifact_work_over_http() {
    let Some(job) = start().await else { return };
    // Without the token nothing works.
    let anonymous = job
        .client
        .send(
            job.client
                .reqwest()
                .post(
                    job.client
                        .url("/twirp/github.actions.results.api.v1.ArtifactService/CreateArtifact"),
                )
                .body("{}"),
        )
        .await;
    anonymous.assert_status(401);

    // upload-artifact: create, put the blocks to the signed URL (no authorization), block list, finalize.
    let created = job
        .twirp(
            "CreateArtifact",
            serde_json::json!({"name": "dist", "version": 4}),
        )
        .await;
    created.assert_status(200);
    let url = job.local(
        created.json::<serde_json::Value>()["signedUploadUrl"]
            .as_str()
            .unwrap(),
    );
    for (id, data) in [("QQ==", "hello "), ("Qg==", "world")] {
        let put = job
            .client
            .send(
                job.client
                    .reqwest()
                    .put(job.client.url(&format!("{url}&comp=block&blockid={id}")))
                    .body(data),
            )
            .await;
        put.assert_status(201);
    }
    job.client
        .send(
            job.client
                .reqwest()
                .put(job.client.url(&format!("{url}&comp=blocklist")))
                .body("<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList><Latest>QQ==</Latest><Latest>Qg==</Latest></BlockList>"),
        )
        .await
        .assert_status(201);
    let digest: String = ring::digest::digest(&ring::digest::SHA256, b"hello world")
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    job.twirp(
        "FinalizeArtifact",
        serde_json::json!({"name": "dist", "size": "11", "hash": format!("sha256:{digest}")}),
    )
    .await
    .assert_status(200);
    // A bad signature does not upload.
    job.client
        .send(
            job.client
                .reqwest()
                .put(
                    job.client
                        .url(&format!("{}x&comp=block", url.replacen("sig=", "sig=A", 1))),
                )
                .body("x"),
        )
        .await
        .assert_status(401);

    // download-artifact: list, signed URL, plain GET.
    let listed = job.twirp("ListArtifacts", serde_json::json!({})).await;
    assert_eq!(listed.json::<serde_json::Value>()["artifacts"][0]["name"], "dist");
    let signed = job
        .twirp("GetSignedArtifactURL", serde_json::json!({"name": "dist"}))
        .await;
    let url = job.local(signed.json::<serde_json::Value>()["signedUrl"].as_str().unwrap());
    let download = job.client.get(&url).await;
    download.assert_status(200);
    assert_eq!(download.body(), b"hello world");

    // The artifact is on the run page's API for people too (public repository).
    let found = cove_core::actions::artifacts::list_run_artifacts(
        job.server.services(),
        &Actor::Anonymous,
        cove_core::repos::RepoRef::name("alice", "ci"),
        1,
    )
    .await
    .unwrap();
    assert_eq!(found[0].size, 11);
    job.server.assert_no_child_processes();
    job.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actions_cache_saves_and_restores_over_http() {
    let Some(job) = start().await else { return };
    let auth = format!("Bearer {}", job.bearer);
    let get = |path: String| {
        let request = job
            .client
            .reqwest()
            .get(job.client.url(&path))
            .header("authorization", auth.clone());
        job.client.send(request)
    };
    // A miss is 204.
    get("/_apis/artifactcache/cache?keys=npm-1&version=v1".into())
        .await
        .assert_status(204);
    // Save: reserve, patch two ranges, commit.
    let reserved = job
        .client
        .send(
            job.client
                .reqwest()
                .post(job.client.url("/api/actions_pipeline/_apis/artifactcache/caches"))
                .header("authorization", auth.clone())
                .header("content-type", "application/json")
                .body(r#"{"key":"npm-1","version":"v1","cacheSize":10}"#),
        )
        .await;
    reserved.assert_status(200);
    let id = reserved.json::<serde_json::Value>()["cacheId"].as_i64().unwrap();
    for (range, data) in [("bytes 5-9/*", "world"), ("bytes 0-4/*", "hello")] {
        job.client
            .send(
                job.client
                    .reqwest()
                    .patch(
                        job.client
                            .url(&format!("/api/actions_pipeline/_apis/artifactcache/caches/{id}")),
                    )
                    .header("authorization", auth.clone())
                    .header("content-type", "application/octet-stream")
                    .header("content-range", range)
                    .body(data),
            )
            .await
            .assert_status(200);
    }
    job.client
        .send(
            job.client
                .reqwest()
                .post(
                    job.client
                        .url(&format!("/api/actions_pipeline/_apis/artifactcache/caches/{id}")),
                )
                .header("authorization", auth.clone())
                .header("content-type", "application/json")
                .body(r#"{"size":10}"#),
        )
        .await
        .assert_status(200);
    // Restore: the lookup answers a signed URL that needs no authorization.
    let hit = get("/_apis/artifactcache/cache?keys=npm-2,npm-&version=v1".into()).await;
    hit.assert_status(200);
    let hit: serde_json::Value = hit.json();
    assert_eq!(hit["cacheKey"], "npm-1");
    let archive = job.local(hit["archiveLocation"].as_str().unwrap());
    let download = job.client.get(&archive).await;
    download.assert_status(200);
    assert_eq!(download.body(), b"helloworld");
    // The same key and version again: the toolkit is told it exists.
    job.client
        .send(
            job.client
                .reqwest()
                .post(job.client.url("/_apis/artifactcache/caches"))
                .header("authorization", auth.clone())
                .header("content-type", "application/json")
                .body(r#"{"key":"npm-1","version":"v1","cacheSize":10}"#),
        )
        .await
        .assert_status(409);
    job.server.shutdown().await;
}

/// The older protocol (`upload-artifact@v3`), called the way the toolkit's `upload-http-client` and
/// `download-http-client` do: create, PUT every file (a gzip file in two ranges), confirm, list, then list
/// the items and GET each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_artifact_v3_and_download_artifact_v3_work_over_http() {
    use std::io::Write;
    let Some(job) = start().await else { return };
    let base = format!(
        "/api/actions_pipeline/_apis/pipelines/workflows/{}/artifacts",
        job.run_id
    );
    let auth = format!("Bearer {}", job.bearer);
    let send =
        |request: reqwest::RequestBuilder| job.client.send(request.header("authorization", auth.clone()));

    // Anonymous and another run are refused.
    job.client
        .send(job.client.reqwest().post(job.client.url(&base)).body("{}"))
        .await
        .assert_status(401);
    send(
        job.client
            .reqwest()
            .post(job.client.url(&format!(
                "/api/actions_pipeline/_apis/pipelines/workflows/{}/artifacts",
                job.run_id + 1
            )))
            .body(r#"{"Type":"actions_storage","Name":"x"}"#),
    )
    .await
    .assert_status(403);

    let created = send(
        job.client
            .reqwest()
            .post(job.client.url(&base))
            .header("content-type", "application/json")
            .body(r#"{"Type":"actions_storage","Name":"dist","RetentionDays":3}"#),
    )
    .await;
    created.assert_status(200);
    let container = job.local(
        created.json::<serde_json::Value>()["fileContainerResourceUrl"]
            .as_str()
            .unwrap(),
    );

    // A plain file.
    send(
        job.client
            .reqwest()
            .put(job.client.url(&format!("{container}?itemPath=dist%2Fa.txt")))
            .header("content-range", "bytes 0-4/5")
            .body("hello"),
    )
    .await
    .assert_status(200);
    // A gzip file in two ranges; the second range first.
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&b"line\n".repeat(200)).unwrap();
    let gz = encoder.finish().unwrap();
    let (first, second) = gz.split_at(10);
    for (range, part) in [
        (format!("bytes 10-{}/{}", gz.len() - 1, gz.len()), second),
        (format!("bytes 0-9/{}", gz.len()), first),
    ] {
        send(
            job.client
                .reqwest()
                .put(job.client.url(&format!("{container}?itemPath=dist/sub/b.log")))
                .header("content-range", range)
                .header("content-encoding", "gzip")
                .body(part.to_vec()),
        )
        .await
        .assert_status(200);
    }
    // A path that leaves the artifact is refused.
    send(
        job.client
            .reqwest()
            .put(job.client.url(&format!("{container}?itemPath=dist/../x")))
            .body("x"),
    )
    .await
    .assert_status(400);
    // Not listed before it is confirmed.
    let listed = send(job.client.reqwest().get(job.client.url(&base))).await;
    assert_eq!(listed.json::<serde_json::Value>()["count"], 0);
    send(
        job.client
            .reqwest()
            .patch(job.client.url(&format!("{base}?artifactName=dist")))
            .body(r#"{"Size":1005}"#),
    )
    .await
    .assert_status(200);

    let listed = send(job.client.reqwest().get(job.client.url(&base))).await;
    let listed: serde_json::Value = listed.json();
    assert_eq!(listed["value"][0]["name"], "dist");
    let url = job.local(listed["value"][0]["fileContainerResourceUrl"].as_str().unwrap());
    let items = send(
        job.client
            .reqwest()
            .get(job.client.url(&format!("{url}?itemPath=dist"))),
    )
    .await;
    let items: serde_json::Value = items.json();
    assert_eq!(items["count"], 2);
    let mut bodies = Vec::new();
    for item in items["value"].as_array().unwrap() {
        assert_eq!(item["itemType"], "file");
        let got = send(
            job.client.reqwest().get(
                job.client
                    .url(&job.local(item["contentLocation"].as_str().unwrap())),
            ),
        )
        .await;
        got.assert_status(200);
        bodies.push((item["path"].as_str().unwrap().to_owned(), got.body().to_vec()));
    }
    bodies.sort();
    assert_eq!(bodies[0], ("dist/a.txt".to_owned(), b"hello".to_vec()));
    assert_eq!(bodies[1], ("dist/sub/b.log".to_owned(), b"line\n".repeat(200)));

    // People get the same artifact as a zip with the paths below the name.
    let artifacts = cove_core::actions::artifacts::list_run_artifacts(
        job.server.services(),
        &Actor::Anonymous,
        cove_core::repos::RepoRef::name("alice", "ci"),
        1,
    )
    .await
    .unwrap();
    assert_eq!(artifacts.len(), 1);
    let (_, content) = cove_core::actions::artifacts::download_artifact(
        job.server.services(),
        &Actor::Anonymous,
        cove_core::repos::RepoRef::name("alice", "ci"),
        artifacts[0].id,
    )
    .await
    .unwrap();
    let mut stream = std::pin::pin!(content.into_stream());
    let mut bytes = Vec::new();
    while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    assert!(bytes.windows(9).any(|w| w == b"sub/b.log"));
    assert!(bytes.windows(5).any(|w| w == b"hello"));
    job.server.assert_no_child_processes();
    job.server.shutdown().await;
}
