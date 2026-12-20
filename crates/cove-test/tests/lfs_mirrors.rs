//! Git LFS objects in imports, pull mirrors and push mirrors (E19.5), and in archives. The remote is a second
//! test server whose LFS endpoint is the local LFS server the objects come from and go to.

use std::time::Duration;

use cove_core::code::{self, ContentKind, ReadFile};
use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::mirrors::{self, NewPushMirror, RemoteCredentials};
use cove_core::repos::{self, CreateRepository, ImportRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::TestServer;
use serde_json::json;

fn oid_of(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn pointer(content: &[u8]) -> String {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
        oid_of(content),
        content.len()
    )
}

async fn user(server: &TestServer, name: &str) -> String {
    users::create_user(
        server.services(),
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: format!("{name}@example.org"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokens::create_token(
        server.services(),
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(name.into())),
            name: "t".into(),
            scopes: Scopes::parse("write:repository").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .secret
    .expose()
    .to_owned()
}

async fn repo(server: &TestServer, owner: &str, name: &str) -> cove_core::RepoId {
    repos::create_repository(
        server.services(),
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name(owner.into())),
            name: name.into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

async fn commit(server: &TestServer, repo: cove_core::RepoId, file: &str, text: &str, create: bool) {
    code_write::commit_files(
        server.services(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".into(),
            create_branch: create,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: file.into(),
                content: FileData::Text(text.into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: format!("write {file}"),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
}

/// Uploads an object to `owner/name` of `server` with the actions of a batch answer.
async fn upload(server: &TestServer, owner: &str, name: &str, token: &str, content: &[u8]) {
    let client = server.client();
    let oid = oid_of(content);
    let batch = client
        .send(
            client
                .reqwest()
                .post(server.url(&format!("/{owner}/{name}.git/info/lfs/objects/batch")))
                .basic_auth(owner, Some(token))
                .header("content-type", "application/vnd.git-lfs+json")
                .body(
                    json!({"operation": "upload", "transfers": ["basic"],
                        "objects": [{"oid": oid, "size": content.len()}]})
                    .to_string(),
                ),
        )
        .await;
    assert_eq!(batch.status(), 200);
    let reply: serde_json::Value = serde_json::from_slice(batch.body()).unwrap();
    let action = &reply["objects"][0]["actions"]["upload"];
    let mut put = client
        .reqwest()
        .put(action["href"].as_str().unwrap())
        .body(content.to_vec());
    for (key, value) in action["header"].as_object().unwrap() {
        put = put.header(key, value.as_str().unwrap());
    }
    assert_eq!(client.send(put).await.status(), 200);
}

async fn objects(server: &TestServer, owner: &str, name: &str) -> u64 {
    cove_core::lfs::summary(server.services(), &Actor::System, RepoRef::name(owner, name))
        .await
        .unwrap()
        .objects
}

async fn wait_for<F: std::future::Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    for _ in 0..400 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn local(settings: impl FnOnce(&mut ferabido_cove::config::Settings)) -> TestServer {
    TestServer::builder()
        .settings(|s| {
            s.webhooks.allowed_hosts = vec!["127.0.0.1".into()];
            s.mirrors.min_interval_secs = 1;
            s.jobs.poll_interval_ms = 50;
            settings(s);
        })
        .start()
        .await
}

const FIRST: &[u8] = b"the first large file\n";
const SECOND: &[u8] = b"the second large file, added later\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_and_a_pull_mirror_fetch_the_objects_of_the_remote() {
    let up = TestServer::start().await;
    let token = user(&up, "alice").await;
    let proj = repo(&up, "alice", "proj").await;
    commit(&up, proj, "first.bin", &pointer(FIRST), true).await;
    upload(&up, "alice", "proj", &token, FIRST).await;

    let down = local(|_| {}).await;
    user(&down, "bob").await;
    let ctx = down.services();
    let mirror = repos::import_repository(
        ctx,
        &Actor::System,
        ImportRepository {
            owner: Some(UserRef::Name("bob".into())),
            name: "copy".into(),
            url: up.url("/alice/proj.git"),
            credentials: Some(RemoteCredentials {
                username: "alice".into(),
                password: token.clone(),
            }),
            description: None,
            visibility: Visibility::Private,
            mirror: true,
            mirror_interval_seconds: Some(3600),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        objects(&down, "bob", "copy").await,
        1,
        "the import fetched the object"
    );
    let read = |path: &str| ReadFile {
        repo: RepoRef::Id(mirror.id),
        rev: Some("main".into()),
        path: path.into(),
        lines: None,
        max_bytes: None,
    };
    let file = code::read_file(ctx, &Actor::System, read("first.bin"))
        .await
        .unwrap();
    assert_eq!(file.kind, ContentKind::Text);
    assert_eq!(file.text.as_deref(), Some(std::str::from_utf8(FIRST).unwrap()));

    // A later commit with a new object comes with the next synchronisation.
    commit(&up, proj, "second.bin", &pointer(SECOND), false).await;
    upload(&up, "alice", "proj", &token, SECOND).await;
    mirrors::sync_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    wait_for("the second object", || async {
        objects(&down, "bob", "copy").await == 2
    })
    .await;
    let file = code::read_file(ctx, &Actor::System, read("second.bin"))
        .await
        .unwrap();
    assert_eq!(file.text.as_deref(), Some(std::str::from_utf8(SECOND).unwrap()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_remote_without_the_object_does_not_fail_the_import() {
    let up = TestServer::start().await;
    let token = user(&up, "alice").await;
    let proj = repo(&up, "alice", "proj").await;
    commit(&up, proj, "lost.bin", &pointer(FIRST), true).await;

    let down = local(|_| {}).await;
    user(&down, "bob").await;
    let copy = repos::import_repository(
        down.services(),
        &Actor::System,
        ImportRepository {
            owner: Some(UserRef::Name("bob".into())),
            name: "copy".into(),
            url: up.url("/alice/proj.git"),
            credentials: Some(RemoteCredentials {
                username: "alice".into(),
                password: token,
            }),
            description: None,
            visibility: Visibility::Private,
            mirror: false,
            mirror_interval_seconds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(objects(&down, "bob", "copy").await, 0);
    let file = code::read_file(
        down.services(),
        &Actor::System,
        ReadFile {
            repo: RepoRef::Id(copy.id),
            rev: Some("main".into()),
            path: "lost.bin".into(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(file.kind, ContentKind::LfsPointer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_mirror_sends_the_objects_before_the_commits() {
    let target = TestServer::start().await;
    let target_token = user(&target, "alice").await;
    repo(&target, "alice", "dst").await;

    let src = local(|_| {}).await;
    let bob_token = user(&src, "bob").await;
    let source = repo(&src, "bob", "source").await;
    commit(&src, source, "first.bin", &pointer(FIRST), true).await;
    upload(&src, "bob", "source", &bob_token, FIRST).await;
    let ctx = src.services();
    let mirror = mirrors::add_push_mirror(
        ctx,
        &Actor::System,
        NewPushMirror {
            repo: RepoRef::Id(source),
            url: target.url("/alice/dst.git"),
            credentials: Some(RemoteCredentials {
                username: "alice".into(),
                password: target_token,
            }),
            sync_on_push: Some(false),
            interval_seconds: None,
        },
    )
    .await
    .unwrap();
    mirrors::sync_push_mirror(ctx, &Actor::System, RepoRef::Id(source), mirror.id)
        .await
        .unwrap();
    wait_for("the object at the target", || async {
        objects(&target, "alice", "dst").await == 1
    })
    .await;
    // The target resolves the pointer as its own.
    wait_for("the commits at the target", || async {
        code::read_file(
            target.services(),
            &Actor::System,
            ReadFile {
                repo: RepoRef::name("alice", "dst"),
                rev: Some("main".into()),
                path: "first.bin".into(),
                lines: None,
                max_bytes: None,
            },
        )
        .await
        .is_ok_and(|f| f.kind == ContentKind::Text)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tar_archives_carry_the_content_when_the_setting_is_on() {
    use std::io::Read;
    for include in [false, true] {
        let server = local(|s| s.lfs.archive_include = include).await;
        let token = user(&server, "alice").await;
        let proj = repo(&server, "alice", "proj").await;
        commit(&server, proj, "big/first.bin", &pointer(FIRST), true).await;
        commit(&server, proj, "plain.txt", "plain\n", false).await;
        upload(&server, "alice", "proj", &token, FIRST).await;
        let download = cove_core::archives::open_archive(
            server.services(),
            &Actor::System,
            cove_core::archives::GetArchive::download(
                RepoRef::name("alice", "proj"),
                "main",
                cove_core::archives::ArchiveFormat::TarGz,
            ),
        )
        .await
        .unwrap();
        let mut bytes = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut download.into_reader(), &mut bytes)
            .await
            .unwrap();
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..]));
        let mut found = None;
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            if entry.path().unwrap().ends_with("first.bin") {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                found = Some(data);
            }
        }
        let data = found.expect("the file is in the archive");
        if include {
            assert_eq!(data, FIRST);
        } else {
            assert_eq!(data, pointer(FIRST).as_bytes());
        }
    }
}
