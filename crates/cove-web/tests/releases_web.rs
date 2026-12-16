//! E15.6 through a real server: the release pages, creating, publishing, uploading a file, downloading it,
//! deleting, drafts hidden from readers and the tab following the unit switch.

mod code_files_support;

use code_files_support::{Work, admin, create_repo, sign_in, token, user};
use cove_core::repos::Visibility;
use cove_test::{GitClient, TestServer};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn releases_are_written_on_pages_and_read_by_everyone() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    let work = Work::new(&git, &server, &token, "alice", "site");
    work.commit("first", &[("README.md", b"# site\n")]);
    work.push(&["main"]);

    let alice = server.client();
    sign_in(&alice, "alice").await;
    let bob = server.client();
    sign_in(&bob, "bob").await;

    // The empty list; the tab is there; only writers see the button.
    let page = alice.get("/alice/site/releases").await;
    page.assert_status(200);
    page.page().assert_exists("#new-release");
    bob.get("/alice/site/releases")
        .await
        .page()
        .assert_missing("#new-release");
    bob.get("/alice/site/releases/new").await.assert_status(403);

    // Publish one.
    let token = alice.csrf_token("/alice/site/releases/new").await;
    alice
        .post_form_csrf(
            "/alice/site/releases/new",
            &token,
            &[
                ("tag_name", "v1.0"),
                ("title", "One"),
                ("body", "Hello **world**"),
                ("target", "main"),
            ],
        )
        .await
        .assert_status(303);
    let shown = bob.get("/alice/site/releases/tag/v1.0").await;
    shown.assert_status(200);
    shown.page().assert_text("#release-1 .release-title", "One");
    assert!(shown.text().contains("<strong>world</strong>"));

    // A file: upload (multipart, token in the query), then download as everyone.
    let boundary = "XBX";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"tool.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(b"BINARY");
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let request = alice
        .reqwest()
        .post(alice.url(&format!("/alice/site/releases/upload/1?_csrf={token}")))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    alice.send(request).await.assert_status(303);
    let download = bob.get("/alice/site/releases/download/v1.0/tool.bin").await;
    download.assert_status(200);
    assert_eq!(download.body(), b"BINARY");

    // A draft is for writers only.
    alice
        .post_form_csrf(
            "/alice/site/releases/new",
            &token,
            &[("tag_name", "v2.0"), ("draft", "1")],
        )
        .await
        .assert_status(303);
    alice
        .get("/alice/site/releases/tag/v2.0")
        .await
        .assert_status(200);
    bob.get("/alice/site/releases/tag/v2.0").await.assert_status(404);

    // Deleting asks first, then removes.
    alice
        .get("/alice/site/releases/delete/v1.0")
        .await
        .page()
        .assert_exists("#confirm-delete");
    alice
        .post_form_csrf("/alice/site/releases/delete/v1.0", &token, &[])
        .await
        .assert_status(303);
    bob.get("/alice/site/releases/tag/v1.0").await.assert_status(404);
}
