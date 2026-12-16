//! E11.26: server-side viewed marks and the scopes of the files tab (commit, range, since my last review).

mod code_files_support;
mod pull_support;

use pull_support::{PullWorld, pull_path, world};

fn files(n: i64) -> String {
    format!("{}/files", pull_path(n))
}

async fn post(
    w: &PullWorld,
    who: &str,
    n: i64,
    action: &str,
    fields: &[(&str, &str)],
) -> cove_test::TestResponse {
    w.client(who)
        .await
        .submit_form(&files(n), &format!("{}/{action}", pull_path(n)), fields)
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewed_marks_are_kept_and_expire_when_the_file_changes() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\ntwo\n3\n", "Change three");
    let n = w.open("feat", "Change three").await.issue.number;
    let bob = w.client("bob").await;
    let page = bob.get_page(&files(n)).await;
    page.assert_exists("[data-viewed-form] button[aria-pressed=false]");
    post(
        &w,
        "bob",
        n,
        "viewed",
        &[("path", "a.txt"), ("viewed", "1"), ("back", &files(n))],
    )
    .await
    .assert_status(303);
    let page = bob.get_page(&files(n)).await;
    page.assert_exists("[data-viewed-form] button[aria-pressed=true]");
    page.assert_exists("#viewed-count");
    // Marks are per user.
    w.client("alice")
        .await
        .get_page(&files(n))
        .await
        .assert_missing("[data-viewed-form] button[aria-pressed=true]");

    // The file changes: the mark is stale.
    w.more("feat", "a.txt", "one\ntwo\nthree!\n", "Change again");
    let page = bob.get_page(&files(n)).await;
    page.assert_exists("[data-viewed-stale]");
    page.assert_exists("[data-viewed-form] button[aria-pressed=false]");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scopes_show_a_commit_a_range_and_the_changes_since_the_last_review() {
    let Some(w) = world().await else { return };
    let first = w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;
    let bob = w.client("bob").await;
    // Without a review there is no "since" option.
    bob.get_page(&files(n))
        .await
        .assert_missing("option[value=since-review]");
    post(
        &w,
        "bob",
        n,
        "review",
        &[("verdict", "comment"), ("body", "Looks fine so far")],
    )
    .await
    .assert_status(303);
    let second = w.more("feat", "c.txt", "c\n", "Add c");

    let page = bob.get_page(&files(n)).await;
    page.assert_exists("option[value=since-review]");
    let since = bob.get_page(&format!("{}?scope=since-review", files(n))).await;
    assert!(since.html("#diff").join("").contains("c.txt"));
    assert!(!since.html("#diff").join("").contains("b.txt"));
    let commit = bob.get_page(&format!("{}?scope=commit:{first}", files(n))).await;
    assert!(commit.html("#diff").join("").contains("b.txt"));
    assert!(!commit.html("#diff").join("").contains("c.txt"));
    let range = bob
        .get_page(&format!("{}?from={first}&to={second}", files(n)))
        .await;
    assert!(range.html("#diff").join("").contains("c.txt"));
    assert!(!range.html("#diff").join("").contains("b.txt"));
    // Scoped views offer no comment links (lines belong to the whole diff).
    range.assert_missing("a.diff-comment");
}
