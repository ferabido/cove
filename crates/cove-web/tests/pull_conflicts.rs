//! E11.35: the conflicts of a pull request are resolved in the browser.

mod code_files_support;
mod pull_support;

use cove_core::pulls;
use pull_support::{pull_path, world};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_conflicted_files_are_resolved_in_the_browser() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\nFEATURE\nthree\n", "Feature a");
    w.more("feat", "README.md", "# feature\n", "Feature readme");
    let n = w.open("feat", "Feature").await.issue.number;
    w.advance_main("a.txt", "one\nMAIN\nthree\n", "Main a");
    w.advance_main("README.md", "# main\n", "Main readme");
    let alice = w.client("alice").await;
    // The conflicts are known to the pull request page once the job has run.
    let found = pulls::get_merge_conflicts(w.ctx(), &w.alice, w.pull_ref(n))
        .await
        .unwrap();
    assert_eq!(found.total, 2);

    let url = format!("{}/conflicts", pull_path(n));
    let page = alice.get_page(&url).await;
    page.assert_exists("#conflicts-form");
    assert_eq!(page.count(".conflict-file"), 2);
    assert!(
        page.text("#content-0").contains("<<<<<<<"),
        "{}",
        page.text("#content-0")
    );
    let token = alice.csrf_token(&url).await;
    let response = alice
        .post_form_csrf(
            &url,
            &token,
            &[
                ("head", found.head.as_str()),
                ("count", "2"),
                ("path_0", "README.md"),
                ("choice_0", "base"),
                ("content_0", ""),
                ("path_1", "a.txt"),
                ("choice_1", "content"),
                ("content_1", "one\r\nBOTH\r\nthree\r\n"),
            ],
        )
        .await;
    response.assert_status(303);

    // Nothing conflicts any more; the merge goes through.
    let again = alice.get_page(&url).await;
    again.assert_exists("#conflicts-note");
    let pull = pulls::get_pull_request(w.ctx(), &w.alice, w.pull_ref(n))
        .await
        .unwrap();
    assert_ne!(pull.head_commit, found.head);
}
