//! Git LFS in the code services, the web UI and the MCP tools (E19.4): a pointer whose object the repository
//! holds is read as the real file; raw and media downloads; the settings page; the object tools; the cleanup of
//! objects no commit refers to.

use std::time::Duration;

use cove_core::code::{self, ContentKind, ReadFile, ReadRaw};
use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::{McpClient, TestServer};
use serde_json::json;

const PASSWORD: &str = "a long setup passphrase";
const CONTENT: &[u8] = b"hello from the large file\nsecond line\n";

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

struct World {
    server: TestServer,
    token: String,
}

async fn world() -> World {
    let server = TestServer::start().await;
    users::bootstrap_admin(
        server.services(),
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    users::create_user(
        server.services(),
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo = repos::create_repository(
        server.services(),
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "proj".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    code_write::commit_files(
        server.services(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo.id),
            branch: "main".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![
                FileOp::Write {
                    path: "model.txt".into(),
                    content: FileData::Text(pointer(CONTENT)),
                    mode: None,
                    expect: ExpectedFile::Any,
                },
                FileOp::Write {
                    path: "plain.txt".into(),
                    content: FileData::Text("plain\n".into()),
                    mode: None,
                    expect: ExpectedFile::Any,
                },
            ],
            message: "add".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    let token = tokens::create_token(
        server.services(),
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("alice".into())),
            name: "all".into(),
            scopes: Scopes::parse("all").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .secret
    .expose()
    .to_owned();
    World { server, token }
}

impl World {
    /// Uploads `content` the way a client does: batch, PUT, verify.
    async fn upload(&self, content: &[u8]) {
        let client = self.server.client();
        let oid = oid_of(content);
        let base = "/alice/proj.git/info/lfs";
        let batch = client
            .send(
                client
                    .reqwest()
                    .post(self.server.url(&format!("{base}/objects/batch")))
                    .basic_auth("alice", Some(&self.token))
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
        let upload = &reply["objects"][0]["actions"]["upload"];
        let mut put = client
            .reqwest()
            .put(upload["href"].as_str().unwrap())
            .body(content.to_vec());
        for (name, value) in upload["header"].as_object().unwrap() {
            put = put.header(name, value.as_str().unwrap());
        }
        assert_eq!(client.send(put).await.status(), 200);
    }

    async fn sign_in(&self) -> cove_test::TestClient {
        let client = self.server.client();
        client
            .submit_form(
                "/user/login",
                "/user/login",
                &[("login", "alice"), ("password", PASSWORD), ("redirect_to", "/")],
            )
            .await
            .assert_status(303);
        client
    }
}

async fn drain(mut stream: code::RawStream) -> Vec<u8> {
    use futures_util::StreamExt;
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.unwrap());
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_services_read_a_pointer_as_its_object_when_the_repository_holds_it() {
    let w = world().await;
    let ctx = w.server.services();
    let read = |lines| ReadFile {
        repo: RepoRef::name("alice", "proj"),
        rev: Some("main".into()),
        path: "model.txt".into(),
        lines,
        max_bytes: None,
    };
    let before = code::read_file(ctx, &Actor::System, read(None)).await.unwrap();
    assert_eq!(before.kind, ContentKind::LfsPointer);
    assert!(!before.lfs.as_ref().unwrap().available);

    w.upload(CONTENT).await;

    let after = code::read_file(ctx, &Actor::System, read(None)).await.unwrap();
    assert_eq!(after.kind, ContentKind::Text);
    assert_eq!(after.text.as_deref(), Some(std::str::from_utf8(CONTENT).unwrap()));
    assert_eq!(after.size, CONTENT.len() as u64);
    assert!(after.lfs.as_ref().unwrap().available);

    // Ranges of the raw bytes come from the object.
    let raw = code::read_raw(
        ctx,
        &Actor::System,
        ReadRaw {
            repo: RepoRef::name("alice", "proj"),
            rev: Some("main".into()),
            path: "model.txt".into(),
            offset: Some(6),
            length: Some(4),
        },
    )
    .await
    .unwrap();
    assert_eq!(raw.length, 4);
    assert_eq!(drain(raw.stream).await, b"from");

    // A file that is no pointer is unaffected.
    let plain = code::read_file(
        ctx,
        &Actor::System,
        ReadFile {
            path: "plain.txt".into(),
            ..read(None)
        },
    )
    .await
    .unwrap();
    assert_eq!(plain.text.as_deref(), Some("plain\n"));
    assert!(plain.lfs.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_browser_shows_the_content_and_the_settings_page_lists_the_objects() {
    let w = world().await;
    let client = w.sign_in().await;

    let page = client.get_page("/alice/proj/src/branch/main/model.txt").await;
    assert!(!page.text("#lfs").is_empty(), "the pointer is explained");

    w.upload(CONTENT).await;
    let page = client.get_page("/alice/proj/src/branch/main/model.txt").await;
    page.assert_missing("#lfs");
    assert!(page.text("#code").contains("hello from the large file"));
    for route in ["raw", "media"] {
        let got = client
            .get(&format!("/alice/proj/{route}/branch/main/model.txt"))
            .await;
        got.assert_status(200);
        assert_eq!(got.body(), CONTENT, "{route}");
    }
    // The editor does not take a pointer file.
    let edit = client.get("/alice/proj/_edit/branch/main/model.txt").await;
    assert!(
        edit.status() != 200 || edit.text().contains("Git LFS"),
        "{}",
        edit.status()
    );

    let settings = client.get_page("/alice/proj/settings/lfs").await;
    settings.assert_count(".lfs-row", 1);
    assert!(
        settings.text("#lfs-usage").contains("1 objects"),
        "{}",
        settings.text("#lfs-usage")
    );
    settings.assert_count(".lock-row", 0);

    // A lock is listed and can be broken.
    let locked = client
        .send(
            client
                .reqwest()
                .post(w.server.url("/alice/proj.git/info/lfs/locks"))
                .basic_auth("alice", Some(&w.token))
                .body(json!({"path": "model.txt"}).to_string()),
        )
        .await;
    assert_eq!(locked.status(), 201);
    let settings = client.get_page("/alice/proj/settings/lfs").await;
    settings.assert_count(".lock-row", 1);
    let form = settings.attr(".lock-row form", "action").unwrap();
    let token = client.csrf_token("/alice/proj/settings/lfs").await;
    client.post_form_csrf(&form, &token, &[]).await.assert_status(303);
    client
        .get_page("/alice/proj/settings/lfs")
        .await
        .assert_count(".lock-row", 0);

    // Deleting the object turns the file back into a pointer.
    let form = client
        .get_page("/alice/proj/settings/lfs")
        .await
        .attr(".lfs-row form", "action")
        .unwrap();
    let token = client.csrf_token("/alice/proj/settings/lfs").await;
    client.post_form_csrf(&form, &token, &[]).await.assert_status(303);
    client
        .get_page("/alice/proj/settings/lfs")
        .await
        .assert_count(".lfs-row", 0);
    assert!(
        !client
            .get_page("/alice/proj/src/branch/main/model.txt")
            .await
            .text("#lfs")
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tools_read_the_content_and_manage_the_objects() {
    let w = world().await;
    let mcp = McpClient::connect(&w.server.url("/mcp?toolsets=all"), Some(&w.token)).await;
    let repo = json!({"owner": "alice", "name": "proj"});
    w.upload(CONTENT).await;

    let file = mcp
        .call(
            "read_file",
            json!({"repository": repo, "path": "model.txt", "rev": "main"}),
        )
        .await
        .unwrap();
    assert!(file.to_string().contains("second line"), "{file}");
    assert_eq!(file["lfs"]["available"], true);

    let usage = mcp
        .call("get_lfs_usage", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(usage["objects"], 1);
    assert_eq!(usage["bytes"], CONTENT.len());
    let listed = mcp
        .call("list_lfs_objects", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(listed["items"][0]["oid"], oid_of(CONTENT).as_str());

    mcp.call(
        "delete_lfs_object",
        json!({"repository": repo, "oid": oid_of(CONTENT), "confirm": oid_of(CONTENT)}),
    )
    .await
    .unwrap();
    assert!(
        mcp.call(
            "delete_lfs_object",
            json!({"repository": repo, "oid": oid_of(CONTENT), "confirm": oid_of(CONTENT)})
        )
        .await
        .is_err()
    );
    let again = mcp
        .call(
            "read_file",
            json!({"repository": repo, "path": "model.txt", "rev": "main"}),
        )
        .await
        .unwrap();
    assert_eq!(again["lfs"]["available"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cleanup_removes_objects_no_commit_refers_to() {
    let w = world().await;
    let ctx = w.server.services();
    let stray = b"nobody points here";
    w.upload(CONTENT).await;
    w.upload(stray).await;

    // Young objects stay, whatever they are.
    let young = cove_core::lfs::cleanup_objects(ctx, &Actor::System)
        .await
        .unwrap();
    assert_eq!((young.removed, young.skipped), (0, 0));

    let done = cove_core::lfs::cleanup_older_than(ctx, &Actor::System, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(done.removed, 1, "{done:?}");
    assert_eq!(done.bytes, stray.len() as u64);
    let summary = cove_core::lfs::summary(ctx, &Actor::System, RepoRef::name("alice", "proj"))
        .await
        .unwrap();
    assert_eq!(summary.objects, 1);
    assert!(
        cove_core::lfs::cleanup_objects(ctx, &Actor::Anonymous)
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_holds_the_objects_of_its_parent() {
    let w = world().await;
    let ctx = w.server.services();
    w.upload(CONTENT).await;
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "bob".into(),
            email: "bob@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let fork = repos::fork_repository(
        ctx,
        &Actor::System,
        repos::ForkRepository {
            repo: RepoRef::name("alice", "proj"),
            owner: Some(UserRef::Name("bob".into())),
            name: None,
        },
    )
    .await
    .unwrap();
    let file = code::read_file(
        ctx,
        &Actor::System,
        ReadFile {
            repo: RepoRef::Id(fork.id),
            rev: Some("main".into()),
            path: "model.txt".into(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(file.kind, ContentKind::Text);
}
