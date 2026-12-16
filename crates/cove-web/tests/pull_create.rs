//! E11.22: the form on the compare view that opens a pull request, and the banner of recently pushed branches.

mod code_files_support;
mod pull_support;

use pull_support::{pull_path, world};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_compare_view_offers_a_form_prefilled_from_the_commits() {
    let Some(w) = world().await else { return };
    w.branch(
        "fix-typo",
        "a.txt",
        "one\ntwo\n3\n",
        "Fix the typo\n\nIt said three.",
    );
    let alice = w.client("alice").await;
    let page = alice.get_page("/alice/demo/compare/main...fix-typo").await;
    page.assert_exists("#pull-form");
    assert_eq!(page.attr("#pull-title", "value").unwrap(), "Fix the typo");
    assert!(page.html("#pull-body").join("").contains("It said three."));
    assert_eq!(page.attr("#pull-form input[name=base]", "value").unwrap(), "main");
    assert_eq!(
        page.attr("#pull-form input[name=head]", "value").unwrap(),
        "fix-typo"
    );
    page.assert_exists("#pull-draft");
    page.assert_exists("#compare-summary");

    // Anonymous visitors, the two-dot form and tags get no form.
    w.server
        .client()
        .get_page("/alice/demo/compare/main...fix-typo")
        .await
        .assert_missing("#pull-form");
    alice
        .get_page("/alice/demo/compare/main..fix-typo")
        .await
        .assert_missing("#pull-form");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_form_opens_the_pull_request_and_then_links_to_it() {
    let Some(w) = world().await else { return };
    w.branch("fix-typo", "a.txt", "one\ntwo\n3\n", "Fix the typo");
    let bob = w.client("bob").await;
    let response = bob
        .submit_form(
            "/alice/demo/compare/main...fix-typo",
            "/alice/demo/pulls/new",
            &[
                ("base", "main"),
                ("head", "fix-typo"),
                ("title", "Fix the typo, please"),
                ("body", "Details here."),
                ("draft", "1"),
            ],
        )
        .await;
    response.assert_status(303);
    assert_eq!(response.location().unwrap(), pull_path(1));
    let pull = cove_core::pulls::get_pull_request(w.ctx(), &w.alice, w.pull_ref(1))
        .await
        .unwrap();
    assert_eq!(pull.issue.title, "Fix the typo, please");
    assert!(pull.draft, "the draft box was ticked");
    // The compare page now links to the pull request instead of offering the form.
    let page = bob.get_page("/alice/demo/compare/main...fix-typo").await;
    page.assert_missing("#pull-form");
    assert_eq!(page.attr("#pull-existing a", "href").unwrap(), pull_path(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_form_keeps_what_was_typed() {
    let Some(w) = world().await else { return };
    w.branch("fix-typo", "a.txt", "one\ntwo\n3\n", "Fix the typo");
    let bob = w.client("bob").await;
    let response = bob
        .submit_form(
            "/alice/demo/compare/main...fix-typo",
            "/alice/demo/pulls/new",
            &[
                ("base", "main"),
                ("head", "fix-typo"),
                ("title", "  "),
                ("body", "My own words"),
                ("draft", "1"),
            ],
        )
        .await;
    response.assert_status(422);
    let page = response.page();
    page.assert_exists("#pull-title-error");
    assert!(page.html("#pull-body").join("").contains("My own words"));
    assert!(page.exists("#pull-draft[checked]"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_repository_page_lists_recently_pushed_branches_of_the_viewer() {
    let Some(w) = world().await else { return };
    w.branch("fix-typo", "a.txt", "one\ntwo\n3\n", "Fix the typo");
    let alice = w.client("alice").await;
    // The repository page defers the banner; without script it links to the fragment.
    let home = alice.get_page("/alice/demo").await;
    assert_eq!(
        home.attr("#recent-pushes", "data-defer").unwrap(),
        "/alice/demo/-/recent-pushes"
    );
    w.server
        .client()
        .get_page("/alice/demo")
        .await
        .assert_missing("#recent-pushes");
    let fragment = alice.get_page("/alice/demo/-/recent-pushes").await;
    fragment.assert_count("#recent-pushes .recent-push", 1);
    assert!(fragment.text("#recent-pushes").contains("fix-typo"));
    assert_eq!(
        fragment.attr("#recent-pushes a.btn", "href").unwrap(),
        "/alice/demo/compare/main...fix-typo"
    );
    // Others pushed nothing; a branch with an open pull request is not offered again.
    w.client("bob")
        .await
        .get_page("/alice/demo/-/recent-pushes")
        .await
        .assert_count(".recent-push", 0);
    w.server
        .client()
        .get_page("/alice/demo/-/recent-pushes")
        .await
        .assert_count(".recent-push", 0);
    w.open("fix-typo", "Fix").await;
    alice
        .get_page("/alice/demo/-/recent-pushes")
        .await
        .assert_count(".recent-push", 0);
}
