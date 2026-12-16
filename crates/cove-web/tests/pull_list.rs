//! E11.27: the pull request lists of a repository and of the signed-in user.

mod code_files_support;
mod pull_support;

use cove_core::pulls::{self, ReviewVerdict, SubmitReview};
use pull_support::world;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_repository_list_filters_by_state_draft_review_and_author() {
    let Some(w) = world().await else { return };
    w.branch("open-one", "o.txt", "o\n", "Open one");
    w.branch("draft-one", "d.txt", "d\n", "Draft one");
    w.branch("merge-one", "m.txt", "m\n", "Merge one");
    w.branch("bob-one", "b.txt", "b\n", "Bob one");
    let open = w.open("open-one", "Open one").await.issue.number;
    let draft = w
        .open_as(&w.alice, "draft-one", "Draft one", true)
        .await
        .issue
        .number;
    let merged = w.open("merge-one", "Merge one").await.issue.number;
    let bobs = w.open_as(&w.bob, "bob-one", "Bob one", false).await.issue.number;
    pulls::merge_pull_request(
        w.ctx(),
        &w.alice,
        pulls::MergePullRequest {
            pull: w.pull_ref(merged),
            style: Some(pulls::MergeStyle::Merge),
            title: None,
            message: None,
            delete_branch: false,
            expected_head: None,
            expected_base: None,
            override_protection: false,
        },
    )
    .await
    .unwrap();
    pulls::submit_review(
        w.ctx(),
        &w.bob,
        SubmitReview {
            pull: w.pull_ref(open),
            review: None,
            verdict: ReviewVerdict::Approve,
            body: String::new(),
        },
    )
    .await
    .unwrap();

    let alice = w.client("alice").await;
    let numbers = |page: &cove_test::Page| -> Vec<String> { page.texts("#pull-rows .list-title") };
    let page = alice.get_page("/alice/demo/pulls").await;
    page.assert_exists("#pull-filter");
    let open_titles = numbers(&page);
    assert_eq!(open_titles.len(), 3, "{open_titles:?}");
    assert!(open_titles.contains(&"Draft one".to_owned()));
    assert!(!open_titles.contains(&"Merge one".to_owned()));
    assert_eq!(page.text("#tab-open .counter"), "3");
    assert_eq!(page.text("#tab-finished .counter"), "1");

    assert_eq!(
        numbers(&alice.get_page("/alice/demo/pulls?state=merged").await),
        ["Merge one"]
    );
    assert_eq!(
        numbers(&alice.get_page("/alice/demo/pulls?state=all").await).len(),
        4
    );
    assert_eq!(
        numbers(&alice.get_page("/alice/demo/pulls?draft=yes").await),
        ["Draft one"]
    );
    assert_eq!(
        numbers(&alice.get_page("/alice/demo/pulls?draft=no").await).len(),
        2
    );
    assert_eq!(
        numbers(&alice.get_page("/alice/demo/pulls?review=approved").await),
        ["Open one"]
    );
    assert_eq!(
        numbers(&alice.get_page("/alice/demo/pulls?review=required").await).len(),
        2
    );
    assert_eq!(
        numbers(&alice.get_page("/alice/demo/pulls?author=bob").await),
        ["Bob one"]
    );
    // The row links to the pull request page; the filter form keeps the values.
    let page = alice.get_page("/alice/demo/pulls?draft=yes&state=all").await;
    assert_eq!(
        page.attr("#pull-rows .list-title", "href").unwrap(),
        format!("/alice/demo/pulls/{draft}")
    );
    assert!(page.html("#filter-draft").join("").contains("selected"));
    let _ = bobs;
    // Garbage values do not fail the page.
    alice
        .get_page("/alice/demo/pulls?draft=maybe&state=x&review=y&cursor=zzz")
        .await
        .assert_exists("#pull-list");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn your_pull_requests_list_created_assigned_and_review_requested() {
    let Some(w) = world().await else { return };
    w.branch("a-one", "a1.txt", "x\n", "Alice one");
    w.branch("b-one", "b1.txt", "x\n", "Bob one");
    let a = w.open("a-one", "Alice one").await.issue.number;
    let b = w.open_as(&w.bob, "b-one", "Bob one", false).await.issue.number;
    // Alice asks bob for a review of hers.
    pulls::request_reviews(
        w.ctx(),
        &w.alice,
        pulls::ReviewRequestChange {
            pull: w.pull_ref(a),
            users: vec![cove_core::users::UserRef::Name("bob".into())],
            teams: Vec::new(),
        },
    )
    .await
    .unwrap();
    let _ = b;

    // Anonymous visitors are sent to sign in.
    let anon = w.server.client().get("/pulls").await;
    assert!(
        anon.status() == 303 || anon.status() == 302 || anon.status() == 401,
        "{}",
        anon.status()
    );

    let bob = w.client("bob").await;
    let created = bob.get_page("/pulls").await;
    assert_eq!(created.texts("#pull-rows .list-title"), ["Bob one"]);
    let review = bob.get_page("/pulls?tab=review").await;
    assert_eq!(review.texts("#pull-rows .list-title"), ["Alice one"]);
    let assigned = bob.get_page("/pulls?tab=assigned").await;
    assigned.assert_missing("#pull-rows");
    assigned.assert_exists("#empty");
    // Across repositories: the row names its repository.
    assert!(review.text("#pull-rows .list-meta").contains("alice/demo"));
}
