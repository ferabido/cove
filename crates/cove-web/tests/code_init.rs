//! E07.30 through a real server: the initialization options of the new repository form.

mod history_support;

use cove_core::Actor;
use cove_core::code::{self, ReadFile};
use cove_core::repos::RepoRef;
use history_support::{sign_in, world};

async fn alice(w: &history_support::World) -> cove_test::TestClient {
    let client = w.server.client();
    sign_in(&client, "alice").await;
    client
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_new_repository_form_makes_the_first_commit() {
    let Some(w) = world().await else { return };
    let client = alice(&w).await;
    let page = client.get_page("/repo/new").await;
    page.assert_exists("input[name=readme]")
        .assert_exists("select[name=gitignore]")
        .assert_exists("select[name=license]");
    assert!(page.html("select[name=license] option").len() > 3);
    let token = client.csrf_token("/repo/new").await;
    let fields = [
        ("owner", "alice"),
        ("name", "fresh"),
        ("description", "Fresh start"),
        ("visibility", "public"),
        ("default_branch", "trunk"),
        ("readme", "1"),
        ("gitignore", "Rust"),
        ("gitignore", "Go"),
        ("license", "MIT"),
    ];
    client
        .post_form_csrf("/repo/new", &token, &fields)
        .await
        .assert_status(303);
    let ctx = w.server.services();
    let get = |path: &str| {
        let path = path.to_owned();
        async move {
            code::read_file(
                ctx,
                &Actor::System,
                ReadFile {
                    repo: RepoRef::name("alice", "fresh"),
                    rev: Some("trunk".to_owned()),
                    path,
                    lines: None,
                    max_bytes: None,
                },
            )
            .await
            .unwrap()
            .text
            .unwrap()
        }
    };
    assert!(get("README.md").await.contains("Fresh start"));
    assert!(get("LICENSE").await.starts_with("MIT License"));
    let ignore = get(".gitignore").await;
    assert!(ignore.contains("--- Rust ---") && ignore.contains("--- Go ---"));
    // An unknown template is a field error and creates nothing.
    let bad = [
        ("owner", "alice"),
        ("name", "broken"),
        ("visibility", "public"),
        ("license", "Nope"),
    ];
    let response = client.post_form_csrf("/repo/new", &token, &bad).await;
    response.assert_status(422);
    response.page().assert_exists("#license-error");
    client.get("/alice/broken").await.assert_status(404);
    // Without options the repository stays empty.
    let plain = [("owner", "alice"), ("name", "plain"), ("visibility", "public")];
    client
        .post_form_csrf("/repo/new", &token, &plain)
        .await
        .assert_status(303);
    client.get_page("/alice/plain").await.assert_exists("#empty-repo");
    w.server.shutdown().await;
}
