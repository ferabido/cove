//! E07.25 through a real server: the branch and tag pages (ahead/behind, active and stale groups, search,
//! annotated tags) and the create and delete forms with their permissions.

mod history_support;

use cove_core::code::{self, ListBranches, ListTags};
use cove_core::repos::RepoRef;
use cove_core::{Actor, PageRequest};
use history_support::{sign_in, world};

fn names(page: &cove_test::Page, selector: &str) -> Vec<String> {
    page.texts(selector)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branches_are_grouped_with_ahead_behind_and_searchable() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/hist/branches").await;
    // The default branch on top with its last commit; it is not in the groups.
    assert_eq!(page.text("#default-branch .ref-row-name"), "main");
    assert!(page.text("#default-branch").contains("main moves on"));
    assert_eq!(names(&page, "#active-branches .ref-row-name"), ["feature/x"]);
    assert_eq!(names(&page, "#stale-branches .ref-row-name"), ["old/stale"]);
    // feature/x: one commit of its own, one behind main.
    let active = page.text("#active-branches .ref-row-divergence");
    assert!(
        active.contains("1 behind") && active.contains("1 ahead"),
        "{active}"
    );
    // old/stale: one commit of its own, four behind.
    let stale = page.text("#stale-branches .ref-row-divergence");
    assert!(stale.contains("4 behind") && stale.contains("1 ahead"), "{stale}");
    // Rows link to the tree, the history and the comparison; anonymous visitors cannot create or delete.
    assert_eq!(
        page.attr("#active-branches .ref-row-name", "href").as_deref(),
        Some("/alice/hist/src/branch/feature/x")
    );
    assert_eq!(
        page.attr("#active-branches a[aria-label=History]", "href")
            .as_deref(),
        Some("/alice/hist/commits/branch/feature/x")
    );
    assert_eq!(
        page.attr("#active-branches .ref-row-actions a", "href")
            .as_deref(),
        Some("/alice/hist/compare/main...feature/x")
    );
    page.assert_missing("#new-branch").assert_missing(".btn-danger");
    page.assert_exists("#tab-tags");
    // Search.
    let found = client.get_page("/alice/hist/branches?q=feat").await;
    assert_eq!(names(&found, ".ref-row-name"), ["feature/x"]);
    found
        .assert_missing("#default-branch")
        .assert_exists("#branch-reset");
    let none = client.get_page("/alice/hist/branches?q=zzz").await;
    none.assert_exists("#branches-empty");
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tags_show_messages_and_dates_of_annotated_tags() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/hist/tags").await;
    assert_eq!(names(&page, ".ref-row-name"), ["v1", "v2"]);
    let rows = page.html(".ref-row");
    assert!(!rows[0].contains("Annotated"));
    assert!(rows[1].contains("Annotated"), "{}", rows[1]);
    assert_eq!(page.text(".tag-message"), "Release two");
    assert!(
        page.text(".ref-row[data-name=v2] .ref-row-meta")
            .contains("tagged by")
    );
    assert_eq!(
        page.attr(".ref-row[data-name=v2] .ref-row-name", "href")
            .as_deref(),
        Some("/alice/hist/src/tag/v2")
    );
    // The service carries the same: the message and the tagger.
    let list = code::list_tags(
        w.server.services(),
        &Actor::System,
        ListTags {
            repo: RepoRef::name("alice", "hist"),
            query: None,
            divergence: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    let note = list.items[1].annotation.as_ref().unwrap();
    assert_eq!(note.message, "Release two");
    assert!(note.tagger_time.is_some());
    assert!(list.items[0].annotation.is_none());
    let found = client.get_page("/alice/hist/tags?q=2").await;
    assert_eq!(names(&found, ".ref-row-name"), ["v2"]);
    w.server.shutdown().await;
}

async fn branch_names(w: &history_support::World) -> Vec<String> {
    code::list_branches(
        w.server.services(),
        &Actor::System,
        ListBranches {
            repo: RepoRef::name("alice", "hist"),
            query: None,
            divergence: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap()
    .items
    .into_iter()
    .map(|b| b.name)
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_creates_and_deletes_branches() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    sign_in(&client, "alice").await;
    let page = client.get_page("/alice/hist/branches").await;
    page.assert_exists("#new-branch-form");
    assert_eq!(page.attr("#new-branch-from", "value").as_deref(), Some("main"));
    // Create at a tag.
    let created = client
        .submit_form(
            "/alice/hist/branches",
            "/alice/hist/branches",
            &[("name", "topic/new"), ("from", "v1")],
        )
        .await;
    created.assert_status(303);
    assert_eq!(created.location(), Some("/alice/hist/branches?done=created"));
    client
        .get_page("/alice/hist/branches?done=created")
        .await
        .assert_exists("#done");
    assert!(branch_names(&w).await.contains(&"topic/new".to_owned()));
    // The same name again, an invalid name and an unknown start are refused with a note, the form stays.
    let again = client
        .submit_form(
            "/alice/hist/branches",
            "/alice/hist/branches",
            &[("name", "topic/new"), ("from", "")],
        )
        .await;
    again.assert_status(422);
    assert!(again.page().text("#form-error").contains("exists already"));
    let bad = client
        .submit_form(
            "/alice/hist/branches",
            "/alice/hist/branches",
            &[("name", "a..b"), ("from", "")],
        )
        .await;
    bad.assert_status(422);
    bad.page().assert_exists("#name-error");
    assert_eq!(
        bad.page().attr("#new-branch-name", "value").as_deref(),
        Some("a..b")
    );
    let unknown = client
        .submit_form(
            "/alice/hist/branches",
            "/alice/hist/branches",
            &[("name", "x1"), ("from", "nope")],
        )
        .await;
    unknown.assert_status(422);
    unknown.page().assert_exists("#from-error");
    // Delete asks first; the confirmation carries the tip.
    let list = client.get_page("/alice/hist/branches").await;
    let delete_link = list
        .attr(".ref-row[data-name='topic/new'] .btn-danger", "href")
        .expect("a delete link");
    assert_eq!(delete_link, "/alice/hist/branches/delete?name=topic%2Fnew");
    let confirm = client.get_page(&delete_link).await;
    confirm.assert_exists("#confirm-delete");
    let tip = confirm.attr("input[name=expected]", "value").expect("the tip");
    assert_eq!(tip.len(), 40);
    // The branch moves meanwhile: the old confirmation does not delete it.
    let repo_dir = w.server.repo_dir(w.repo);
    w.git.run(&w.work, ["checkout", "-q", "-b", "move-topic", "main"]);
    history_support::write(&w.work, "moved.txt", "x\n");
    w.git.run(&w.work, ["add", "-A"]);
    history_support::commit(
        &w.git,
        &w.work,
        "moved",
        ("T", "t@example.org"),
        history_support::now(),
    );
    w.git.run(
        &w.work,
        [
            "push",
            "-q",
            "-f",
            repo_dir.to_str().unwrap(),
            "move-topic:refs/heads/topic/new",
        ],
    );
    let stale = client
        .submit_form(
            &delete_link,
            "/alice/hist/branches/delete",
            &[("name", "topic/new"), ("expected", &tip)],
        )
        .await;
    stale.assert_status(422);
    assert!(
        stale
            .page()
            .text("#form-error")
            .contains("changed in the meantime")
    );
    assert!(branch_names(&w).await.contains(&"topic/new".to_owned()));
    // With the fresh tip it is deleted.
    let fresh = client.get_page(&delete_link).await;
    let tip = fresh.attr("input[name=expected]", "value").unwrap();
    let deleted = client
        .submit_form(
            &delete_link,
            "/alice/hist/branches/delete",
            &[("name", "topic/new"), ("expected", &tip)],
        )
        .await;
    deleted.assert_status(303);
    assert_eq!(deleted.location(), Some("/alice/hist/branches?done=deleted"));
    assert!(!branch_names(&w).await.contains(&"topic/new".to_owned()));
    // The default branch has no delete link, and posting one is refused.
    let list = client.get_page("/alice/hist/branches").await;
    list.assert_missing("#default-branch .btn-danger");
    let refused = client
        .submit_form(
            &delete_link_for("main"),
            "/alice/hist/branches/delete",
            &[("name", "main")],
        )
        .await;
    refused.assert_status(422);
    assert!(refused.page().text("#form-error").contains("default branch"));
    // An unknown branch is a 404.
    client.get(&delete_link_for("nope")).await.assert_status(404);
    w.server.shutdown().await;
}

fn delete_link_for(name: &str) -> String {
    format!("/alice/hist/branches/delete?name={name}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_creates_and_deletes_tags() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    sign_in(&client, "alice").await;
    client
        .get_page("/alice/hist/tags")
        .await
        .assert_exists("#new-tag-form");
    let light = client
        .submit_form(
            "/alice/hist/tags",
            "/alice/hist/tags",
            &[("name", "v3"), ("from", "main"), ("message", "")],
        )
        .await;
    light.assert_status(303);
    let annotated = client
        .submit_form(
            "/alice/hist/tags",
            "/alice/hist/tags",
            &[
                ("name", "v4"),
                ("from", "feature/x"),
                ("message", "Fourth release\n\nwith notes"),
            ],
        )
        .await;
    annotated.assert_status(303);
    let page = client.get_page("/alice/hist/tags").await;
    assert_eq!(names(&page, ".ref-row-name"), ["v1", "v2", "v3", "v4"]);
    assert!(page.html(".ref-row[data-name=v4]")[0].contains("Annotated"));
    assert!(
        page.text(".ref-row[data-name=v4] .tag-message")
            .starts_with("Fourth release")
    );
    assert!(
        page.text(".ref-row[data-name=v4] .ref-row-meta")
            .contains("tagged by alice")
    );
    assert!(!page.html(".ref-row[data-name=v3]")[0].contains("Annotated"));
    // A tag name that exists, and one that is invalid.
    let again = client
        .submit_form(
            "/alice/hist/tags",
            "/alice/hist/tags",
            &[("name", "v3"), ("from", ""), ("message", "")],
        )
        .await;
    again.assert_status(422);
    assert!(again.page().text("#form-error").contains("exists already"));
    client
        .submit_form(
            "/alice/hist/tags",
            "/alice/hist/tags",
            &[("name", "bad name"), ("from", ""), ("message", "")],
        )
        .await
        .assert_status(422);
    // Delete with confirmation.
    let confirm = client.get_page("/alice/hist/tags/delete?name=v3").await;
    confirm.assert_exists("#confirm-delete");
    let deleted = client
        .submit_form(
            "/alice/hist/tags/delete?name=v3",
            "/alice/hist/tags/delete",
            &[("name", "v3")],
        )
        .await;
    deleted.assert_status(303);
    let page = client.get_page("/alice/hist/tags?done=deleted").await;
    assert_eq!(names(&page, ".ref-row-name"), ["v1", "v2", "v4"]);
    page.assert_exists("#done");
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readers_and_anonymous_visitors_cannot_change_references() {
    let Some(w) = world().await else { return };
    // bob may read the public repository but not write to it.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page("/alice/hist/branches").await;
    page.assert_missing("#new-branch").assert_missing(".btn-danger");
    bob.get_page("/alice/hist/tags").await.assert_missing("#new-tag");
    bob.post_form_csrf(
        "/alice/hist/branches",
        &bob.csrf_token("/alice/hist/branches").await,
        &[("name", "evil"), ("from", "")],
    )
    .await
    .assert_status(403);
    bob.get("/alice/hist/branches/delete?name=old%2Fstale")
        .await
        .assert_status(403);
    bob.post_form_csrf(
        "/alice/hist/tags/delete",
        &bob.csrf_token("/alice/hist/tags").await,
        &[("name", "v1")],
    )
    .await
    .assert_status(403);
    // Anonymous: no form, and posting leads to the sign-in page (or is refused), never creates anything.
    let anonymous = w.server.client();
    let response = anonymous
        .post_form("/alice/hist/branches", &[("name", "evil"), ("from", "")])
        .await;
    assert_ne!(response.status(), 200);
    let names = branch_names(&w).await;
    assert!(!names.contains(&"evil".to_owned()));
    assert!(names.contains(&"old/stale".to_owned()));
    w.server.shutdown().await;
}
