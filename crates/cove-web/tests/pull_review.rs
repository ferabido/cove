//! E11.25 and E11.26: inline comments, threads, reviews, review requests, viewed marks and diff scopes.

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
async fn a_review_flow_from_line_comment_to_approval() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\ntwo\n3\n", "Change three");
    let n = w.open("feat", "Change three").await.issue.number;
    let bob = w.client("bob").await;

    // Lines offer a comment link; the link opens the form of that line.
    let page = bob.get_page(&files(n)).await;
    page.assert_exists("a.diff-comment");
    page.assert_missing("#review-form");
    let form = bob
        .get_page(&format!("{}?cpath=a.txt&side=new&line=3#review-form", files(n)))
        .await;
    form.assert_exists("#review-form");
    // Anonymous visitors see no comment links.
    w.server
        .client()
        .get_page(&files(n))
        .await
        .assert_missing("a.diff-comment");

    // The comment goes into a pending review that only bob sees.
    post(
        &w,
        "bob",
        n,
        "comments",
        &[
            ("path", "a.txt"),
            ("side", "new"),
            ("line", "3"),
            ("mode", "review"),
            ("body", "Why 3?"),
        ],
    )
    .await
    .assert_status(303);
    let page = bob.get_page(&files(n)).await;
    page.assert_exists("#pending-count");
    assert!(page.text(".review-threads").contains("Why 3?"));
    let alice = w.client("alice").await;
    alice.get_page(&files(n)).await.assert_missing(".review-threads");
    alice.get_page(&pull_path(n)).await.assert_count(".review", 0);

    // Submitting needs a verdict; the review shows in the conversation with its thread.
    let response = post(
        &w,
        "bob",
        n,
        "review",
        &[("verdict", "request_changes"), ("body", "Please explain.")],
    )
    .await;
    response.assert_status(303);
    let page = alice.get_page(&pull_path(n)).await;
    page.assert_exists(".review-changes_requested");
    assert!(page.text(".review-changes_requested").contains("Please explain."));
    assert!(page.text(".review-changes_requested").contains("Why 3?"));
    assert_eq!(
        page.attr("#review-decision", "class").unwrap(),
        "review-decision review-decision-changes_requested"
    );
    assert!(page.text("#reviewer-list").contains("bob"));

    // The author replies and resolves; the files tab shows both.
    let thread = alice
        .get_page(&files(n))
        .await
        .attr(".review-thread", "id")
        .unwrap();
    let id = thread.trim_start_matches("thread-").to_owned();
    post(
        &w,
        "alice",
        n,
        &format!("threads/{id}/reply"),
        &[("body", "It is three.")],
    )
    .await
    .assert_status(303);
    post(&w, "alice", n, &format!("threads/{id}/resolve"), &[])
        .await
        .assert_status(303);
    let page = alice.get_page(&files(n)).await;
    page.assert_exists(".review-thread.is-resolved");
    assert!(page.text(".review-thread").contains("It is three."));

    // Own pull request: no approval offered; bob approves.
    alice
        .get_page(&files(n))
        .await
        .assert_missing("input[value=approve]");
    post(&w, "bob", n, "review", &[("verdict", "approve"), ("body", "")])
        .await
        .assert_status(303);
    let page = alice.get_page(&pull_path(n)).await;
    assert!(
        page.attr("#review-decision", "class")
            .unwrap()
            .contains("approved")
    );
    page.assert_exists(".review-approved");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_comments_come_back_with_the_text_and_pending_reviews_can_be_discarded() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\ntwo\n3\n", "Change three");
    let n = w.open("feat", "Change three").await.issue.number;
    // A file that is not part of the diff.
    let response = post(
        &w,
        "bob",
        n,
        "comments",
        &[
            ("path", "README.md"),
            ("side", "new"),
            ("line", "1"),
            ("mode", "review"),
            ("body", "Typo kept"),
        ],
    )
    .await;
    assert_eq!(response.status(), 422);
    let page = response.page();
    page.assert_exists("#review-error");
    assert!(page.html("#line-body").join("").contains("Typo kept"));

    post(
        &w,
        "bob",
        n,
        "comments",
        &[
            ("path", "a.txt"),
            ("side", "new"),
            ("line", "3"),
            ("mode", "review"),
            ("body", "x"),
        ],
    )
    .await
    .assert_status(303);
    post(&w, "bob", n, "review/discard", &[]).await.assert_status(303);
    w.client("bob")
        .await
        .get_page(&files(n))
        .await
        .assert_missing("#pending-count");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_requests_show_in_the_sidebar() {
    let Some(w) = world().await else { return };
    w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;
    let bob = w.client("bob").await;
    bob.get_page(&pull_path(n))
        .await
        .assert_exists("#request-review-form");
    w.client("carol")
        .await
        .get_page(&pull_path(n))
        .await
        .assert_missing("#request-review-form");
    w.client("alice")
        .await
        .submit_form(
            &pull_path(n),
            &format!("{}/review-requests", pull_path(n)),
            &[("users", "bob")],
        )
        .await
        .assert_status(303);
    let page = bob.get_page(&pull_path(n)).await;
    assert!(page.text("#reviewer-list").contains("bob"));
    assert!(page.text("#reviewer-list").contains("requested"));
    w.client("alice")
        .await
        .submit_form(
            &pull_path(n),
            &format!("{}/review-requests", pull_path(n)),
            &[("action", "remove"), ("name", "bob")],
        )
        .await
        .assert_status(303);
    bob.get_page(&pull_path(n))
        .await
        .assert_missing(".reviewer-requested");
}
