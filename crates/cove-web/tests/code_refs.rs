//! E07.24: commit ids and `owner/repo@id` in commit messages become links when the commit exists and the viewer
//! may read its repository.

mod code_files_support;

use code_files_support::{Work, admin, create_repo, sign_in, token, user};
use cove_core::repos::Visibility;
use cove_test::{GitClient, TestServer};

struct World {
    server: TestServer,
    base: String,
    message_commit: String,
    secret: String,
}

async fn world() -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    create_repo(ctx, "alice", "secret", Visibility::Private).await;
    let hidden = Work::new(&git, &server, &token, "alice", "secret");
    let secret = hidden.commit("secret work", &[("s.txt", b"only here\n")]);
    hidden.push(&["main"]);
    let work = Work::new(&git, &server, &token, "alice", "site");
    let base = work.commit("base", &[("a.txt", b"a\n")]);
    let message = format!(
        "Fix, see {} and alice/site@{} and alice/secret@{} and 0123abc9 (unknown), `{}`\n\nBody: {}",
        &base[..10],
        &base[..7],
        &secret[..10],
        &base[..9],
        &base[..8]
    );
    let message_commit = work.commit(&message, &[("a.txt", b"b\n")]);
    work.push(&["main"]);
    Some(World {
        server,
        base,
        message_commit,
        secret,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn references_are_linked_for_what_the_viewer_may_read() {
    let Some(w) = world().await else { return };
    let path = format!("/alice/site/commit/{}", w.message_commit);
    let target = format!("/alice/site/commit/{}", w.base);
    let secret = format!("/alice/secret/commit/{}", w.secret);

    // Anonymous: the commits of the public repository are links (the local form and the `owner/repo@` form, in
    // the subject and in the body); the private one and the unknown id are text.
    let anonymous = w.server.client();
    let page = anonymous.get_page(&path).await;
    assert_eq!(
        page.count(&format!("#commit-subject a.commit-ref[href='{target}']")),
        2
    );
    assert_eq!(
        page.count(&format!("#commit-body a.commit-ref[href='{target}']")),
        1
    );
    page.assert_missing(&format!("a[href='{secret}']"));
    assert!(page.text("#commit-subject").contains("alice/secret@"));
    assert!(page.text("#commit-subject").contains("0123abc9"));
    // The text of a link is what was typed.
    assert_eq!(
        page.texts(&format!("#commit-subject a[href='{target}']")),
        vec![w.base[..10].to_owned(), format!("alice/site@{}", &w.base[..7])]
    );

    // Somebody without access to the private repository sees no link to it either.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    bob.get_page(&path)
        .await
        .assert_missing(&format!("a[href='{secret}']"));

    // Its owner does.
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let page = alice.get_page(&path).await;
    assert_eq!(
        page.count(&format!("#commit-subject a.commit-ref[href='{secret}']")),
        1
    );
}
