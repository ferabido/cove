//! E11.32: a reader edits a file in the browser and gets a pull request from their fork; the author switches
//! maintainer edits on the pull request.

mod code_files_support;
mod pull_support;

use pull_support::{pull_path, world};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_proposes_through_the_editor_and_switches_maintainer_edits() {
    let Some(w) = world().await else { return };
    let carol = w.client("carol").await;
    let edit = "/alice/demo/_edit/branch/main/README.md";
    let page = carol.get_page(edit).await;
    page.assert_exists("#propose-note");
    page.assert_missing("input[name=target]");
    let blob = page.attr("input[name=blob]", "value").expect("a blob field");
    let token = carol.csrf_token(edit).await;
    let response = carol
        .post_form_csrf(
            edit,
            &token,
            &[
                ("message", "Fix the title"),
                ("description", ""),
                ("content", "# demo, fixed\n"),
                ("blob", &blob),
            ],
        )
        .await;
    response.assert_status(303);
    assert_eq!(response.header("location").unwrap(), pull_path(1));

    // The pull request is from carol's fork, and carol may switch maintainer edits.
    let page = carol.get_page(&pull_path(1)).await;
    page.assert_exists("#maintainer-edits");
    assert!(page.text("#issue-title").contains("Fix the title"));
    assert_eq!(page.text("#maintainer-edits-toggle"), "Do not allow");
    carol
        .submit_form(
            &pull_path(1),
            &format!("{}/maintainer-edits", pull_path(1)),
            &[("allow", "0")],
        )
        .await
        .assert_status(303);
    let page = carol.get_page(&pull_path(1)).await;
    assert_eq!(page.text("#maintainer-edits-toggle"), "Allow maintainer edits");

    // The pull request of a writer has no such control.
    w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;
    w.client("alice")
        .await
        .get_page(&pull_path(n))
        .await
        .assert_missing("#maintainer-edits");
}
