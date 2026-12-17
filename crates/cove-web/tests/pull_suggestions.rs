//! E11.30: a suggestion in a review comment is applied with one button.

mod code_files_support;
mod pull_support;

use pull_support::{pull_path, world};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_apply_button_commits_the_suggestion_and_goes_away() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\ntwo\n3\n", "Change three");
    let n = w.open("feat", "Change three").await.issue.number;
    let files = format!("{}/files", pull_path(n));
    let bob = w.client("bob").await;
    bob.submit_form(
        &files,
        &format!("{}/comments", pull_path(n)),
        &[
            ("path", "a.txt"),
            ("side", "new"),
            ("line", "3"),
            ("mode", "single"),
            ("body", "Spell it:\n```suggestion\nthree\n```"),
        ],
    )
    .await
    .assert_status(303);

    let alice = w.client("alice").await;
    let page = alice.get_page(&files).await;
    page.assert_count("button[id^=apply-suggestion-]", 1);
    let id = page
        .attr("button[id^=apply-suggestion-]", "id")
        .unwrap()
        .trim_start_matches("apply-suggestion-")
        .to_owned();
    let thread = page
        .attr(".review-thread", "id")
        .unwrap()
        .trim_start_matches("thread-")
        .to_owned();
    alice
        .submit_form(
            &files,
            &format!("{}/threads/{thread}/apply", pull_path(n)),
            &[("comment", &id)],
        )
        .await
        .assert_status(303);

    let page = alice.get_page(&files).await;
    page.assert_missing("button[id^=apply-suggestion-]");
    let file = cove_core::code::read_file(
        w.ctx(),
        &w.alice,
        cove_core::code::ReadFile {
            repo: cove_core::repos::RepoRef::name("alice", "demo"),
            rev: Some("feat".into()),
            path: "a.txt".into(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(file.text.unwrap(), "one\ntwo\nthree\n");
}
