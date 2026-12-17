//! Actions artifacts and cache (E22.8, E22.9) as the toolkit calls them: the runtime token, the artifact
//! service with signed URLs, blocks and block lists, the cache protocol, retention and limits.

use std::time::Duration;

use sha2::{Digest, Sha256};

use super::actions_runs::{Setup, fetch_task_payload, setup};
use super::repos::user;
use crate::actions::RunnerScope;
use crate::actions::artifacts;
use crate::actions::cache;
use crate::actions::cleanup;
use crate::actions::results::{self, ResultsAuth, SignedQuery};
use crate::actions::runners::RunnerAuth;
use crate::actions::settings::{self, ActionsSettings};
use crate::actions::tasks::{self, TaskPayload, TaskReport, TaskResult};
use crate::repos::RepoRef;
use crate::{Actor, Error};

const WORKFLOW: &str = "name: CI
on: push
jobs:
  build:
    runs-on: linux
    steps: [{run: make}]
";

struct Job {
    s: Setup,
    runner: RunnerAuth,
    task: TaskPayload,
    auth: ResultsAuth,
    token: String,
    run_id: i64,
    job_id: i64,
}

async fn running() -> Job {
    let s = setup(WORKFLOW).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let task = fetch_task_payload(&s.f, &runner).await.unwrap();
    let token = task.context["gitea_runtime_token"].as_str().unwrap().to_owned();
    let auth = results::authenticate(s.f.ctx(), &token).await.unwrap();
    let run = s.run(1).await;
    Job {
        run_id: run.id.get(),
        job_id: run.jobs[0].id.get(),
        s,
        runner,
        task,
        auth,
        token,
    }
}

fn sha(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// A call of the artifact service with the ids the toolkit reads from the token.
async fn call(j: &Job, method: &str, mut body: serde_json::Value) -> Result<serde_json::Value, Error> {
    body["workflow_run_backend_id"] = j.run_id.to_string().into();
    body["workflow_job_run_backend_id"] = j.job_id.to_string().into();
    let bytes = results::artifact_call(j.s.f.ctx(), &j.auth, method, body.to_string().as_bytes()).await?;
    Ok(serde_json::from_slice(&bytes).unwrap())
}

fn query_of(url: &str) -> SignedQuery {
    let query = url.split_once('?').unwrap().1;
    let pick = |name: &str| {
        query
            .split('&')
            .find_map(|p| p.strip_prefix(&format!("{name}=")))
            .unwrap()
            .to_owned()
    };
    SignedQuery {
        sig: pick("sig"),
        expires: pick("expires"),
        artifact_name: pick("artifactName"),
        task_id: pick("taskID"),
    }
}

async fn put(j: &Job, query: &SignedQuery, comp: &str, block: Option<&str>, data: &[u8]) {
    let ctx = j.s.f.ctx();
    let signed = results::verify_signed(ctx, "UploadArtifact", query)
        .await
        .unwrap();
    let mut writer = results::begin_chunk(ctx).await.unwrap();
    writer.write(data).await.unwrap();
    results::put_chunk(ctx, &signed, comp, block, writer)
        .await
        .unwrap();
}

/// Uploads the way the toolkit does: blocks in any order, then a block list and the finalize call.
async fn upload(j: &Job, name: &str, blocks: &[(&str, &[u8])], order: &[&str]) -> serde_json::Value {
    let created = call(
        j,
        "CreateArtifact",
        serde_json::json!({"name": name, "version": 4}),
    )
    .await
    .unwrap();
    assert_eq!(created["ok"], true);
    let query = query_of(created["signedUploadUrl"].as_str().unwrap());
    for (id, data) in blocks {
        put(j, &query, "block", Some(id), data).await;
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList>{}</BlockList>",
        order
            .iter()
            .map(|id| format!("<Latest>{id}</Latest>"))
            .collect::<String>()
    );
    let signed = results::verify_signed(j.s.f.ctx(), "UploadArtifact", &query)
        .await
        .unwrap();
    results::put_block_list(j.s.f.ctx(), &signed, xml.as_bytes())
        .await
        .unwrap();
    let all: Vec<u8> = order
        .iter()
        .flat_map(|id| blocks.iter().find(|(b, _)| b == id).unwrap().1.to_vec())
        .collect();
    call(
        j,
        "FinalizeArtifact",
        serde_json::json!({"name": name, "size": all.len().to_string(), "hash": format!("sha256:{}", sha(&all))}),
    )
    .await
    .unwrap()
}

async fn read_all(content: results::ArtifactContent) -> Vec<u8> {
    use futures_core::Stream;
    let mut stream = Box::pin(content.into_stream());
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        out.extend(chunk.unwrap());
    }
    out
}

fn report(task: i64, result: TaskResult) -> TaskReport {
    TaskReport {
        id: task,
        result,
        ..Default::default()
    }
}

#[tokio::test]
async fn the_runtime_token_belongs_to_a_running_task_only() {
    let j = running().await;
    let ctx = j.s.f.ctx();
    assert_eq!(j.auth.task.get(), j.task.id);
    // The claims are what the toolkit reads its ids from.
    let payload = j.token.split('.').nth(1).unwrap();
    let claims: serde_json::Value = serde_json::from_slice(
        &<base64ct::Base64UrlUnpadded as base64ct::Encoding>::decode_vec(payload).unwrap(),
    )
    .unwrap();
    assert_eq!(
        claims["scp"],
        format!("Actions.Results:{}:{}", j.run_id, j.job_id)
    );
    // The job token works too; garbage and a changed signature do not.
    let job_token = j.task.context["token"].as_str().unwrap();
    assert!(results::authenticate(ctx, job_token).await.is_ok());
    assert!(results::authenticate(ctx, "nonsense").await.is_err());
    let forged = format!("{}x", j.token);
    assert_eq!(
        results::authenticate(ctx, &forged).await.unwrap_err(),
        Error::Unauthenticated
    );
    // Once the task ended, so does the token.
    tasks::update_task(ctx, &j.runner, report(j.task.id, TaskResult::Success))
        .await
        .unwrap();
    assert_eq!(
        results::authenticate(ctx, &j.token).await.unwrap_err(),
        Error::Unauthenticated
    );
}

#[tokio::test]
async fn an_artifact_is_uploaded_in_blocks_listed_and_downloaded() {
    let j = running().await;
    let ctx = j.s.f.ctx();
    let done = upload(&j, "dist", &[("b2", b"world"), ("b1", b"hello ")], &["b1", "b2"]).await;
    assert_eq!(done["ok"], true);

    let listed = call(&j, "ListArtifacts", serde_json::json!({})).await.unwrap();
    assert_eq!(listed["artifacts"][0]["name"], "dist");
    assert_eq!(listed["artifacts"][0]["size"], "11");
    let none = call(&j, "ListArtifacts", serde_json::json!({"name_filter": "other"}))
        .await
        .unwrap();
    assert_eq!(none["artifacts"].as_array().unwrap().len(), 0);

    let signed = call(&j, "GetSignedArtifactURL", serde_json::json!({"name": "dist"}))
        .await
        .unwrap();
    let query = query_of(signed["signedUrl"].as_str().unwrap());
    let verified = results::verify_signed(ctx, "DownloadArtifact", &query)
        .await
        .unwrap();
    assert_eq!(
        read_all(results::open_download(ctx, &verified).await.unwrap()).await,
        b"hello world"
    );
    // A URL for one endpoint does not work for the other, nor with another name.
    assert!(
        results::verify_signed(ctx, "UploadArtifact", &query)
            .await
            .is_err()
    );
    let mut other = query.clone();
    other.artifact_name = "x".into();
    assert!(
        results::verify_signed(ctx, "DownloadArtifact", &other)
            .await
            .is_err()
    );

    // People see it on the run, in the repository, and can download it.
    let list = artifacts::list_run_artifacts(ctx, &Actor::Anonymous, RepoRef::Id(j.s.repo), 1)
        .await
        .unwrap();
    assert_eq!(
        (list[0].name.as_str(), list[0].size, list[0].run_number),
        ("dist", 11, 1)
    );
    let (art, content) =
        artifacts::download_artifact(ctx, &Actor::Anonymous, RepoRef::Id(j.s.repo), list[0].id)
            .await
            .unwrap();
    assert_eq!(art.name, "dist");
    assert_eq!(read_all(content).await, b"hello world");
    assert_eq!(
        artifacts::delete_artifact(ctx, &Actor::Anonymous, RepoRef::Id(j.s.repo), art.id)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    artifacts::delete_artifact(ctx, &user(j.s.f.alice, false), RepoRef::Id(j.s.repo), art.id)
        .await
        .unwrap();
    assert!(
        artifacts::list_run_artifacts(ctx, &Actor::Anonymous, RepoRef::Id(j.s.repo), 1)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_wrong_size_hash_or_run_is_refused() {
    let j = running().await;
    let created = call(&j, "CreateArtifact", serde_json::json!({"name": "a"}))
        .await
        .unwrap();
    let query = query_of(created["signedUploadUrl"].as_str().unwrap());
    put(&j, &query, "block", Some("x"), b"abc").await;
    for body in [
        serde_json::json!({"name": "a", "size": "4"}),
        serde_json::json!({"name": "a", "size": "3", "hash": "sha256:00"}),
    ] {
        assert!(matches!(
            call(&j, "FinalizeArtifact", body).await.unwrap_err(),
            Error::Invalid { .. }
        ));
    }
    // Still not finished, so it is not listed; the right one finishes it.
    assert!(
        artifacts::list_run_artifacts(j.s.f.ctx(), &Actor::Anonymous, RepoRef::Id(j.s.repo), 1)
            .await
            .unwrap()
            .is_empty()
    );
    call(
        &j,
        "FinalizeArtifact",
        serde_json::json!({"name": "a", "size": "3", "hash": format!("sha256:{}", sha(b"abc"))}),
    )
    .await
    .unwrap();
    // Another run id in the call is refused.
    let bytes = results::artifact_call(
        j.s.f.ctx(),
        &j.auth,
        "ListArtifacts",
        br#"{"workflow_run_backend_id":"999"}"#,
    )
    .await;
    assert!(matches!(bytes.unwrap_err(), Error::Invalid { .. }));
    assert_eq!(
        call(&j, "GetSignedArtifactURL", serde_json::json!({"name": "missing"}))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    // Names with a path are not names.
    assert!(matches!(
        call(&j, "CreateArtifact", serde_json::json!({"name": "a/b"}))
            .await
            .unwrap_err(),
        Error::Invalid { .. }
    ));
}

#[tokio::test]
async fn artifacts_expire_and_their_objects_go_when_no_row_uses_them() {
    let j = running().await;
    let ctx = j.s.f.ctx();
    upload(&j, "short", &[("a", b"keep me")], &["a"]).await;
    let expires = ctx
        .now()
        .checked_add(Duration::from_secs(2 * 24 * 3600))
        .unwrap()
        .to_string();
    let created = call(
        &j,
        "CreateArtifact",
        serde_json::json!({"name": "dated", "expires_at": expires}),
    )
    .await
    .unwrap();
    let query = query_of(created["signedUploadUrl"].as_str().unwrap());
    put(&j, &query, "block", Some("a"), b"keep me").await;
    // The same content is one object: deleting one row keeps it for the other.
    let key = sha(b"keep me");
    let exists = || async { crate::attachments::blob_open(ctx, &key).await.is_ok() };
    // Without a block list the pieces count in the order they came.
    call(&j, "FinalizeArtifact", serde_json::json!({"name": "dated"}))
        .await
        .unwrap();
    assert!(exists().await);
    // After three days only the one that asked for two has expired.
    j.s.f.t.clock.advance(Duration::from_secs(3 * 24 * 3600));
    assert_eq!(results::cleanup_artifacts(ctx).await.unwrap(), 1);
    let names: Vec<String> = artifacts::list_run_artifacts(ctx, &Actor::Anonymous, RepoRef::Id(j.s.repo), 1)
        .await
        .unwrap()
        .into_iter()
        .map(|a| a.name)
        .collect();
    assert_eq!(names, ["short"]);
    let report = crate::attachments::cleanup_older_than(ctx, &Actor::System, Duration::ZERO, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(report.objects, 0, "the other artifact still uses the object");
    assert!(exists().await);
    // Past the retention of the instance the rest goes, and the cleanup then removes the object.
    j.s.f.t.clock.advance(Duration::from_secs(100 * 24 * 3600));
    assert_eq!(results::cleanup_artifacts(ctx).await.unwrap(), 1);
    let report = crate::attachments::cleanup_older_than(ctx, &Actor::System, Duration::ZERO, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(report.objects, 1);
    assert!(!exists().await);
}

// ---- cache ----

async fn store_cache(j: &Job, key: &str, version: &str, data: &[u8]) -> Result<i64, Error> {
    let ctx = j.s.f.ctx();
    let id = cache::reserve(ctx, &j.auth, key, version, data.len() as i64).await?;
    // Two pieces, the second written first, as parallel uploads arrive.
    let half = data.len() / 2;
    for (start, bytes) in [(half, &data[half..]), (0, &data[..half])] {
        let mut writer = cache::begin_write(ctx, &j.auth, id, start as u64).await?;
        writer.write(bytes).await?;
        writer.finish().await?;
    }
    cache::commit(ctx, &j.auth, id, data.len() as i64).await?;
    Ok(id)
}

fn archive_parts(url: &str) -> (i64, i64, i64, String) {
    let (path, query) = url.split_once('?').unwrap();
    let id = path.rsplit('/').next().unwrap().parse().unwrap();
    let pick = |name: &str| {
        query
            .split('&')
            .find_map(|p| p.strip_prefix(&format!("{name}=")))
            .unwrap()
            .to_owned()
    };
    (
        pick("repository").parse().unwrap(),
        id,
        pick("expires").parse().unwrap(),
        pick("sig"),
    )
}

#[tokio::test]
async fn a_cache_entry_is_reserved_written_in_pieces_committed_and_found() {
    let j = running().await;
    let ctx = j.s.f.ctx();
    let data = b"node_modules content, long enough to cut in two";
    let id = store_cache(&j, "Linux-Npm-abc123", "v1", data).await.unwrap();

    let keys = |k: &[&str]| k.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    // Exact (the lookup lower-cases), then the prefix of a restore key; another version misses.
    let hit = cache::find(ctx, &j.auth, &keys(&["linux-npm-abc123"]), "v1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hit.key, "linux-npm-abc123");
    let prefix = cache::find(ctx, &j.auth, &keys(&["nothing", "Linux-Npm-"]), "v1")
        .await
        .unwrap();
    assert_eq!(prefix.unwrap().key, "linux-npm-abc123");
    assert!(
        cache::find(ctx, &j.auth, &keys(&["linux-npm-abc123"]), "v2")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        cache::find(ctx, &j.auth, &keys(&["win"]), "v1")
            .await
            .unwrap()
            .is_none()
    );

    // The signed archive URL gives the content, only with its signature.
    let (repository, archive, expires, sig) = archive_parts(&hit.archive_location);
    assert_eq!(archive, id);
    let content = cache::open_archive(ctx, repository, archive, expires, &sig)
        .await
        .unwrap();
    assert_eq!(read_all(content).await, data);
    assert_eq!(
        cache::open_archive(ctx, repository, archive, expires, "AAAA")
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );

    // The same key and version cannot be reserved again; a new version can.
    assert!(matches!(
        cache::reserve(ctx, &j.auth, "linux-npm-abc123", "v1", 1)
            .await
            .unwrap_err(),
        Error::Conflict { .. }
    ));
    store_cache(&j, "linux-npm-abc123", "v2", b"other").await.unwrap();
    // A commit with a wrong size is refused.
    let bad = cache::reserve(ctx, &j.auth, "k2", "v1", 4).await.unwrap();
    let mut writer = cache::begin_write(ctx, &j.auth, bad, 0).await.unwrap();
    writer.write(b"abcd").await.unwrap();
    writer.finish().await.unwrap();
    assert!(matches!(
        cache::commit(ctx, &j.auth, bad, 9).await.unwrap_err(),
        Error::Invalid { .. }
    ));
}

#[tokio::test]
async fn the_cache_has_a_size_limit_and_a_retention() {
    let j = running().await;
    let ctx = j.s.f.ctx();
    let admin = user(j.s.f.admin, true);
    settings::set_settings(
        ctx,
        &admin,
        ActionsSettings {
            cache_limit_mb: 1,
            cache_retention_days: 2,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // One entry larger than the limit is refused at once.
    assert!(matches!(
        cache::reserve(ctx, &j.auth, "huge", "v", 2 * 1024 * 1024)
            .await
            .unwrap_err(),
        Error::Invalid { .. }
    ));
    // Entries that together would not fit push out the least recently used one.
    let first = vec![1_u8; 600 * 1024];
    let second = vec![2_u8; 600 * 1024];
    store_cache(&j, "first", "v", &first).await.unwrap();
    j.s.f.t.clock.advance(Duration::from_secs(60));
    store_cache(&j, "second", "v", &second).await.unwrap();
    let find = |k: &str| {
        let k = vec![k.to_owned()];
        let auth = j.auth;
        async move { cache::find(ctx, &auth, &k, "v").await.unwrap().is_some() }
    };
    assert!(!find("first").await);
    assert!(find("second").await);
    // Unused for longer than the retention: gone.
    j.s.f.t.clock.advance(Duration::from_secs(3 * 24 * 3600));
    let (_, caches, _) = cleanup::run(ctx).await.unwrap();
    assert_eq!(caches, 1);
    assert!(!find("second").await);
    // A reservation nobody wrote to is dropped too, after an hour.
    cache::reserve(ctx, &j.auth, "never", "v", 10).await.unwrap();
    j.s.f.t.clock.advance(Duration::from_secs(2 * 3600));
    assert_eq!(cleanup::run(ctx).await.unwrap().1, 1);
}
