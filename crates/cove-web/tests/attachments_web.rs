//! E15.5 through a real server: upload from the editor, attaching with the saved text, serving files
//! as user content and keeping private repositories closed.

use cove_core::issues::{self, IssueRef};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, Password, UserRef};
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

async fn sign_in(client: &TestClient, login: &str) {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
}

async fn upload(client: &TestClient, repo: &str, name: &str, content: &[u8]) -> cove_test::TestResponse {
    let token = client.csrf_token("/alice/open/issues/new").await;
    let boundary = "XBOUNDARYX";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: text/plain\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let request = client
        .reqwest()
        .post(client.url(&format!("/{repo}/attachments")))
        .header("x-csrf-token", token)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    client.send(request).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_attach_with_the_text_and_follow_the_repository_access() {
    let server = TestServer::start().await;
    let ctx = server.services();
    users::bootstrap_admin(
        ctx,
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
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    for (name, visibility) in [("open", Visibility::Public), ("secret", Visibility::Private)] {
        repos::create_repository(
            ctx,
            &Actor::System,
            CreateRepository {
                owner: Some(UserRef::Name("alice".into())),
                name: name.into(),
                visibility,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let alice = server.client();
    sign_in(&alice, "alice").await;

    let up = upload(&alice, "alice/secret", "log.txt", b"boom").await;
    up.assert_status(200);
    let json: serde_json::Value = up.json();
    let uuid = json["uuid"].as_str().unwrap().to_owned();
    assert_eq!(json["url"], format!("/attachments/{uuid}"));

    // Not attached yet: only the uploader reads it.
    alice
        .get(&format!("/attachments/{uuid}"))
        .await
        .assert_status(200);
    let bob = server.client();
    sign_in(&bob, "bob").await;
    bob.get(&format!("/attachments/{uuid}")).await.assert_status(404);

    // The new issue form carries the uuid; the file is attached when the issue is saved.
    let token = alice.csrf_token("/alice/secret/issues/new").await;
    alice
        .post_form_csrf(
            "/alice/secret/issues/new",
            &token,
            &[("title", "Crash"), ("body", "see file"), ("attachments", &uuid)],
        )
        .await
        .assert_status(303);
    let attached = issues::list_thread_attachments(
        ctx,
        &Actor::System,
        IssueRef::new(RepoRef::name("alice", "secret"), 1),
    )
    .await
    .unwrap();
    assert_eq!(attached.len(), 1);

    // Served as user content: sandboxed, nosniff, a download for text.
    let served = alice.get(&format!("/attachments/{uuid}")).await;
    served.assert_status(200);
    assert_eq!(served.body(), b"boom");
    assert_eq!(served.header("x-content-type-options"), Some("nosniff"));
    assert!(
        served
            .header("content-security-policy")
            .unwrap()
            .contains("sandbox")
    );
    assert!(
        served
            .header("content-disposition")
            .unwrap()
            .starts_with("attachment")
    );
    bob.get(&format!("/attachments/{uuid}")).await.assert_status(404);
    server
        .client()
        .get(&format!("/attachments/{uuid}"))
        .await
        .assert_status(404);

    // A stranger cannot upload to the private repository; a malformed name is not found.
    upload(&bob, "alice/secret", "x.txt", b"x")
        .await
        .assert_status(404);
    alice.get("/attachments/not-a-uuid").await.assert_status(404);
    server.shutdown().await;
}
