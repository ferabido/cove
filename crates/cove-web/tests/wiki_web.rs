//! E17.2 through a real server: the wiki pages, creating and editing with the conflict check, the
//! preview, links and pictures, the sidebar, deleting, readers and writers, and the unit switch.

mod code_files_support;

use code_files_support::{admin, create_repo, sign_in, user};
use cove_core::repos::Visibility;
use cove_test::TestServer;

const PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_wiki_is_written_on_pages_and_read_by_everyone() {
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let bob = server.client();
    sign_in(&bob, "bob").await;
    let anonymous = server.client();

    // An empty wiki: the tab, the empty state, the button for writers only.
    let page = alice.get_page("/alice/site/wiki").await;
    page.assert_exists("a.tab[href=\"/alice/site/wiki\"]");
    page.assert_exists("#wiki-empty");
    page.assert_exists("#wiki-create");
    let page = bob.get_page("/alice/site/wiki").await;
    page.assert_exists("#wiki-empty");
    page.assert_missing("#wiki-create");
    page.assert_missing("#wiki-new");
    bob.get("/alice/site/wiki/_new").await.assert_status(403);
    anonymous.get("/alice/site/wiki/_pages").await.assert_status(200);

    // The editor: a form with the preview endpoint of the wiki.
    let form = alice.get_page("/alice/site/wiki/_new").await;
    form.assert_exists("#wiki-form");
    form.assert_exists("[data-preview-url=\"/alice/site/wiki/_preview\"]");

    // Create the front page with wiki links and a picture.
    let token = alice.csrf_token("/alice/site/wiki/_new").await;
    alice
        .post_form_csrf(
            "/alice/site/wiki/_new",
            &token,
            &[
                ("name", "Home"),
                (
                    "content",
                    "# Welcome\n\nSee [[Other page]] and [[Guide|guide/Install]].\n\n[[images/logo.png]]\n",
                ),
            ],
        )
        .await
        .assert_status(303);
    let shown = anonymous.get("/alice/site/wiki").await;
    shown.assert_status(200);
    let html = shown.text();
    assert!(html.contains("<h1"), "{html}");
    assert!(html.contains("href=\"/alice/site/wiki/Other-page\""), "{html}");
    assert!(html.contains("href=\"/alice/site/wiki/guide/Install\""), "{html}");
    assert!(
        html.contains("src=\"/alice/site/wiki/raw/images/logo.png\""),
        "{html}"
    );

    // The same name again is refused on the form, and nothing is lost.
    let refused = alice
        .post_form_csrf(
            "/alice/site/wiki/_new",
            &token,
            &[("name", "Home"), ("content", "second")],
        )
        .await;
    refused.assert_status(422);
    refused.page().assert_exists("#form-error");
    assert!(refused.text().contains("exists already"));

    // A missing page is a 404 that offers to create it (writers) and a plain 404 page for readers.
    let missing = alice.get("/alice/site/wiki/Other-page").await;
    missing.assert_status(404);
    missing.page().assert_exists("#wiki-create");
    bob.get("/alice/site/wiki/Other-page")
        .await
        .page()
        .assert_missing("#wiki-create");

    // A page in a folder, a sidebar and the list.
    for (name, content) in [
        ("guide/Install", "Install **it**."),
        ("_Sidebar", "[[Home]] | [[guide/Install]]"),
    ] {
        alice
            .post_form_csrf(
                "/alice/site/wiki/_new",
                &token,
                &[("name", name), ("content", content)],
            )
            .await
            .assert_status(303);
    }
    let page = bob.get_page("/alice/site/wiki/guide/Install").await;
    page.assert_exists("#wiki-sidebar");
    assert!(page.source().contains("<strong>it</strong>"));
    let list = bob.get_page("/alice/site/wiki/_pages").await;
    list.assert_count("#wiki-list li", 2);

    // Editing: a stale text is refused with the text kept, a fresh one is saved.
    let edit = alice.get_page("/alice/site/wiki/_edit/guide/Install").await;
    edit.assert_exists("#wiki-form");
    let sha = edit
        .source()
        .split("name=\"sha\" value=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap()
        .to_owned();
    assert_eq!(sha.len(), 40);
    alice
        .post_form_csrf(
            "/alice/site/wiki/_edit/guide/Install",
            &token,
            &[("content", "Changed."), ("sha", &sha)],
        )
        .await
        .assert_status(303);
    let stale = alice
        .post_form_csrf(
            "/alice/site/wiki/_edit/guide/Install",
            &token,
            &[("content", "Mine."), ("sha", &sha)],
        )
        .await;
    stale.assert_status(422);
    stale.page().assert_exists("#form-error");
    assert!(stale.text().contains("Mine."));
    bob.post_form_csrf(
        "/alice/site/wiki/_edit/guide/Install",
        &token,
        &[("content", "bob")],
    )
    .await
    .assert_status(403);

    // The preview expands wiki links; strangers cannot use it.
    let preview = alice
        .post_form_csrf("/alice/site/wiki/_preview", &token, &[("text", "[[Home]]")])
        .await;
    preview.assert_status(200);
    assert!(preview.text().contains("href=\"/alice/site/wiki/Home\""));
    bob.post_form_csrf("/alice/site/wiki/_preview", &token, &[("text", "x")])
        .await
        .assert_status(403);

    // A picture: upload (multipart, token in the query), then served to everyone; a page is no picture.
    let boundary = "XBX";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\nimages/logo.png\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"logo.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(PNG);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let request = alice
        .reqwest()
        .post(alice.url(&format!("/alice/site/wiki/_upload?_csrf={token}")))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    alice.send(request).await.assert_status(303);
    let picture = anonymous.get("/alice/site/wiki/raw/images/logo.png").await;
    picture.assert_status(200);
    assert_eq!(picture.body(), PNG);
    anonymous
        .get("/alice/site/wiki/raw/Home.md")
        .await
        .assert_status(404);

    // Deleting asks first, then removes.
    alice
        .get("/alice/site/wiki/_delete/guide/Install")
        .await
        .page()
        .assert_exists("#confirm-delete");
    bob.get("/alice/site/wiki/_delete/guide/Install")
        .await
        .assert_status(403);
    alice
        .post_form_csrf("/alice/site/wiki/_delete/guide/Install", &token, &[])
        .await
        .assert_status(303);
    bob.get("/alice/site/wiki/guide/Install").await.assert_status(404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wiki_that_is_switched_off_is_absent() {
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    alice
        .submit_form(
            "/alice/site/settings/features",
            "/alice/site/settings/features",
            &[("style", "merge"), ("default_style", "merge"), ("issues", "1")],
        )
        .await
        .assert_status(303);
    alice.get("/alice/site/wiki").await.assert_status(404);
    alice
        .get_page("/alice/site/stargazers")
        .await
        .assert_missing("a.tab[href=\"/alice/site/wiki\"]");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_history_of_a_page_is_shown_compared_and_restored() {
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let bob = server.client();
    sign_in(&bob, "bob").await;

    let token = alice.csrf_token("/alice/site/wiki/_new").await;
    alice
        .post_form_csrf(
            "/alice/site/wiki/_new",
            &token,
            &[("name", "Notes"), ("content", "one\n")],
        )
        .await
        .assert_status(303);
    let edit = alice.get_page("/alice/site/wiki/_edit/Notes").await;
    let blob = edit
        .source()
        .split("name=\"sha\" value=\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .unwrap()
        .to_owned();
    alice
        .post_form_csrf(
            "/alice/site/wiki/_edit/Notes",
            &token,
            &[("content", "one\ntwo\n"), ("sha", &blob)],
        )
        .await
        .assert_status(303);

    // The history lists both revisions, for everybody; the page links to it.
    alice
        .get_page("/alice/site/wiki/Notes")
        .await
        .assert_exists("#wiki-history");
    let history = bob.get_page("/alice/site/wiki/_history/Notes").await;
    history.assert_count("#wiki-revisions li", 2);
    bob.get("/alice/site/wiki/_history/Nope").await.assert_status(404);

    // The first revision: old text, no restore button for readers, a button for writers.
    let source = history.source().to_owned();
    let marker = "/wiki/_revision/";
    let mut revisions: Vec<String> = source
        .match_indices(marker)
        .map(|(i, _)| source[i + marker.len()..].split('/').next().unwrap().to_owned())
        .collect();
    revisions.dedup();
    assert_eq!(revisions.len(), 2);
    let oldest = revisions[1].clone();
    let old = bob
        .get_page(&format!("/alice/site/wiki/_revision/{oldest}/Notes"))
        .await;
    old.assert_exists("#wiki-old");
    old.assert_missing("#revert");
    alice
        .get_page(&format!("/alice/site/wiki/_revision/{oldest}/Notes"))
        .await
        .assert_exists("#revert");

    // The comparison.
    let diff = bob
        .get_page(&format!("/alice/site/wiki/_compare/Notes?from={oldest}"))
        .await;
    diff.assert_exists("#wiki-diff");
    assert!(diff.source().contains("diff-add"));
    assert!(diff.source().contains("two"));

    // Restoring: writers only, makes a new revision.
    bob.post_form_csrf("/alice/site/wiki/_revert/Notes", &token, &[("revision", &oldest)])
        .await
        .assert_status(403);
    alice
        .post_form_csrf("/alice/site/wiki/_revert/Notes", &token, &[("revision", &oldest)])
        .await
        .assert_status(303);
    bob.get_page("/alice/site/wiki/_history/Notes")
        .await
        .assert_count("#wiki-revisions li", 3);
    let now = bob.get("/alice/site/wiki/Notes").await;
    assert!(!now.text().contains("two"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_wiki_is_searched_from_a_page() {
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let anonymous = server.client();
    let token = alice.csrf_token("/alice/site/wiki/_new").await;
    for (name, content) in [("Home", "a Needle here"), ("Other", "nothing")] {
        alice
            .post_form_csrf(
                "/alice/site/wiki/_new",
                &token,
                &[("name", name), ("content", content)],
            )
            .await
            .assert_status(303);
    }
    anonymous
        .get_page("/alice/site/wiki")
        .await
        .assert_exists("#wiki-search-link");
    let page = anonymous.get_page("/alice/site/wiki/_search?q=needle").await;
    page.assert_count("#wiki-hits li", 1);
    assert!(page.source().contains("a Needle here"));
    anonymous
        .get_page("/alice/site/wiki/_search?q=absent")
        .await
        .assert_exists("#wiki-no-hits");
    anonymous
        .get_page("/alice/site/wiki/_search")
        .await
        .assert_exists("#wiki-search");
}
