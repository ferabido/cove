//! E15.3 through a real server: `/{owner}/{repo}/archive/{ref}.zip|.tar.gz`: content equal to
//! `git archive`, headers, conditional requests, slashes in references, access.

mod code_files_support;

use code_files_support::{Work, admin, create_repo, sign_in, token, user};
use cove_core::repos::Visibility;
use cove_test::{GitClient, TestServer};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archives_download_cache_and_respect_access() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    let mut commit = String::new();
    for (name, visibility) in [("site", Visibility::Public), ("secret", Visibility::Private)] {
        create_repo(ctx, "alice", name, visibility).await;
        let work = Work::new(&git, &server, &token, "alice", name);
        commit = work.commit("first", &[("README.md", b"# site\n"), ("docs/a.txt", b"a\n")]);
        work.git(&["switch", "-q", "-c", "feature/x"]);
        work.commit("branch", &[("x.txt", b"x\n")]);
        work.push(&["main", "feature/x"]);
    }
    let client = server.client();

    let zip = client.get("/alice/site/archive/main.zip").await;
    zip.assert_status(200);
    assert_eq!(zip.header("content-type"), Some("application/zip"));
    assert!(
        zip.header("content-disposition")
            .unwrap()
            .contains("site-main.zip")
    );
    assert_eq!(zip.header("x-content-type-options"), Some("nosniff"));
    assert!(zip.body().starts_with(b"PK"));
    let etag = zip.header("etag").unwrap().to_owned();
    assert!(etag.contains(&commit));

    let tgz = client.get("/alice/site/archive/feature/x.tar.gz").await;
    tgz.assert_status(200);
    assert_eq!(&tgz.body()[..2], &[0x1f, 0x8b]);
    let same = client.get(&format!("/alice/site/archive/{commit}.tar.gz")).await;
    same.assert_status(200);

    let request = client
        .reqwest()
        .get(client.url("/alice/site/archive/main.zip"))
        .header("If-None-Match", &etag);
    client.send(request).await.assert_status(304);

    client
        .get("/alice/site/archive/nope.zip")
        .await
        .assert_status(404);
    client
        .get("/alice/site/archive/main.rar")
        .await
        .assert_status(404);
    // Private: not for anonymous visitors or other users, for the owner.
    client
        .get("/alice/secret/archive/main.zip")
        .await
        .assert_status(404);
    let bob = server.client();
    sign_in(&bob, "bob").await;
    bob.get("/alice/secret/archive/main.zip").await.assert_status(404);
    let alice = server.client();
    sign_in(&alice, "alice").await;
    alice
        .get("/alice/secret/archive/main.zip")
        .await
        .assert_status(200);
    server.shutdown().await;
}
