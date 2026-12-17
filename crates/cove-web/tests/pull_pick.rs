//! E11.31: revert a merged pull request and cherry-pick a commit from the commit page.

mod code_files_support;
mod pull_support;

use cove_core::pulls;
use cove_core::repos::RepoRef;
use pull_support::{PullWorld, pull_path, world};

async fn settle(w: &PullWorld, n: i64) {
    let pull = pulls::get_pull_request(w.ctx(), &w.alice, w.pull_ref(n))
        .await
        .unwrap();
    let repo = cove_core::repos::get_repository(w.ctx(), &w.alice, RepoRef::name("alice", "demo"))
        .await
        .unwrap();
    let payload = format!(
        r#"{{"repo":{},"base":"{}","head":"{}"}}"#,
        repo.id.get(),
        pull.base_commit,
        pull.head_commit
    );
    pulls::mergeability::run_job(w.ctx(), &payload).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merged_pull_request_is_reverted_and_a_commit_is_cherry_picked() {
    let Some(w) = world().await else { return };
    let commit = w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;
    let alice = w.client("alice").await;
    // Nothing to revert before the merge.
    alice.get_page(&pull_path(n)).await.assert_missing("#revert-pull");
    settle(&w, n).await;
    alice
        .submit_form(
            &pull_path(n),
            &format!("{}/merge", pull_path(n)),
            &[("style", "squash")],
        )
        .await
        .assert_status(303);
    let page = alice.get_page(&pull_path(n)).await;
    page.assert_exists("#merge-merged");
    page.assert_exists("#revert-pull");

    // The revert makes a branch and a pull request, and the browser lands on it.
    let response = alice
        .submit_form(&pull_path(n), &format!("{}/revert", pull_path(n)), &[])
        .await;
    response.assert_status(303);
    let location = response.header("location").unwrap().to_owned();
    assert_eq!(location, pull_path(n + 1), "the new pull request");
    let page = alice.get_page(&location).await;
    assert!(
        page.text("#issue-title").contains("Revert"),
        "{}",
        page.text("#issue-title")
    );

    // The commit page cherry-picks onto another branch; a second attempt with a taken name is refused.
    let commit_path = format!("/alice/demo/commit/{commit}");
    alice.get_page(&commit_path).await.assert_exists("#commit-pick");
    let fields = [
        ("action", "cherry_pick"),
        ("onto", "main"),
        ("new_branch", "backport"),
        ("open_pull_request", "1"),
    ];
    alice
        .submit_form(&commit_path, &format!("{commit_path}/pick"), &fields)
        .await
        .assert_status(303);
    let again = alice
        .submit_form(&commit_path, &format!("{commit_path}/pick"), &fields)
        .await;
    again.assert_status(303);
    let page = alice.get_page(again.header("location").unwrap()).await;
    page.assert_exists("#pick-notice");
    w.client("carol")
        .await
        .get_page(&commit_path)
        .await
        .assert_missing("#commit-pick");
}
