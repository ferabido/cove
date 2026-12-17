//! The import form and the mirror settings (E18.1 to E18.3) through a real server: forms are posted the way a
//! browser does. The remote is a second test server with a public repository.

use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, Password};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn user(ctx: &Ctx, name: &str) {
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.com"),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn start(server: TestServer) -> TestServer {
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
    server
}

async fn sign_in(server: &TestServer, login: &str) -> TestClient {
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    client
}

async fn remote() -> TestServer {
    let server = start(TestServer::start().await).await;
    user(server.services(), "alice").await;
    let repo = repos::create_repository(
        server.services(),
        &Actor::System,
        CreateRepository {
            owner: Some("alice".into()),
            name: "proj".into(),
            visibility: Visibility::Public,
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
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("a".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "one".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    server
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_and_the_mirror_settings_work_in_the_browser() {
    let up = remote().await;
    let down = start(
        TestServer::builder()
            .settings(|s| {
                s.webhooks.allowed_hosts = vec!["127.0.0.1".into()];
                s.jobs.poll_interval_ms = 50;
            })
            .start()
            .await,
    )
    .await;
    user(down.services(), "bob").await;
    let bob = sign_in(&down, "bob").await;
    let url = up.url("/alice/proj.git");

    bob.get_page("/repo/new").await.assert_exists("#import-link");
    bob.get_page("/repo/import")
        .await
        .assert_exists("#import-repository-form");

    // A bad address is refused with a field error.
    let bad = bob
        .submit_form(
            "/repo/import",
            "/repo/import",
            &[
                ("owner", "bob"),
                ("name", "x"),
                ("url", "ftp://example.org/x.git"),
            ],
        )
        .await;
    bad.assert_status(422);
    bad.page().assert_exists("#url-error");

    // A good one imports and leads to the repository, which is a mirror.
    bob.submit_form(
        "/repo/import",
        "/repo/import",
        &[("owner", "bob"), ("name", "copy"), ("url", &url), ("mirror", "1")],
    )
    .await
    .assert_status(303);
    let settings = "/bob/copy/settings/mirrors";
    let page = bob.get_page(settings).await;
    page.assert_exists("#pull-mirror");
    page.assert_exists("#pull-state[data-state=ok]");
    bob.submit_form(settings, "/bob/copy/settings/mirrors/pull/sync", &[])
        .await
        .assert_status(303);
    bob.get_page(&format!("{settings}?saved=queued"))
        .await
        .assert_exists("#queued");
    bob.submit_form(
        settings,
        "/bob/copy/settings/mirrors/pull",
        &[("url", &url), ("interval_seconds", "0"), ("enabled", "1")],
    )
    .await
    .assert_status(422);

    // Push mirrors: add, list, delete.
    bob.submit_form(
        settings,
        "/bob/copy/settings/mirrors/push",
        &[("url", "ftp://example.org/x.git")],
    )
    .await
    .assert_status(422);
    bob.submit_form(
        settings,
        "/bob/copy/settings/mirrors/push",
        &[("url", &url), ("sync_on_push", "1")],
    )
    .await
    .assert_status(303);
    let page = bob.get_page(settings).await;
    page.assert_exists(".push-mirror");
    page.assert_missing("#push-empty");
    let delete = page.attr(".push-mirror form:last-child", "action").unwrap();
    bob.submit_form(settings, &delete, &[]).await.assert_status(303);
    bob.get_page(settings).await.assert_exists("#push-empty");

    // Ending the mirror removes the box.
    bob.submit_form(settings, "/bob/copy/settings/mirrors/pull/detach", &[])
        .await
        .assert_status(303);
    bob.get_page(settings).await.assert_missing("#pull-mirror");

    // Others see nothing of it; a host that is not allowed is refused.
    user(down.services(), "carol").await;
    let carol = sign_in(&down, "carol").await;
    carol.get(settings).await.assert_status(404);
    let strict = start(TestServer::start().await).await;
    user(strict.services(), "dave").await;
    let dave = sign_in(&strict, "dave").await;
    let refused = dave
        .submit_form(
            "/repo/import",
            "/repo/import",
            &[("owner", "dave"), ("name", "c"), ("url", &url)],
        )
        .await;
    refused.assert_status(422);
    refused.page().assert_exists("#url-error");
    strict.shutdown().await;
    down.shutdown().await;
    up.shutdown().await;
}
