//! E11.23: the pull request page, its tabs, the timeline of pushes and the live state endpoint.

mod code_files_support;
mod pull_support;

use pull_support::{pull_path, world};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn issue_and_pull_urls_redirect_to_the_right_page() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\ntwo\n3\n", "Feature");
    let pull = w.open("feat", "Feature").await;
    let n = pull.issue.number;
    let alice = w.client("alice").await;

    let response = alice.get(&format!("/alice/demo/issues/{n}?x=1")).await;
    response.assert_status(303);
    assert_eq!(response.location().unwrap(), format!("/alice/demo/pulls/{n}?x=1"));

    // An issue's page does not exist under /pulls.
    let issue = cove_core::issues::create_issue(
        w.ctx(),
        &w.alice,
        cove_core::issues::CreateIssue {
            repo: cove_core::repos::RepoRef::name("alice", "demo"),
            title: "A bug".to_owned(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    let response = alice.get(&format!("/alice/demo/pulls/{}", issue.number)).await;
    response.assert_status(303);
    assert_eq!(
        response.location().unwrap(),
        format!("/alice/demo/issues/{}", issue.number)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_conversation_has_tabs_branches_and_the_description() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\ntwo\n3\n", "Feature");
    let pull = w.open("feat", "Feature").await;
    let page = w
        .client("bob")
        .await
        .get_page(&pull_path(pull.issue.number))
        .await;
    page.assert_exists("#pull-tabs");
    page.assert_count("#pull-tabs a.tab", 3);
    assert_eq!(
        page.attr("#pull-tabs a[aria-current=page]", "href").unwrap(),
        pull_path(pull.issue.number)
    );
    assert!(page.text("#pull-branches").contains("feat"));
    assert!(page.text("#pull-branches").contains("main"));
    assert_eq!(page.attr("#pull-state", "data-state").unwrap(), "open");
    page.assert_exists("#pull-live");

    let commits = w
        .client("bob")
        .await
        .get_page(&format!("{}/commits", pull_path(pull.issue.number)))
        .await;
    assert!(commits.text("#pull-commits").contains("Feature"));
    commits.assert_count("#pull-commits tr", 1);

    let files = w
        .client("bob")
        .await
        .get_page(&format!("{}/files", pull_path(pull.issue.number)))
        .await;
    files.assert_exists("#pull-tabs");
    assert!(files.html("body").join("").contains("a.txt"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pushes_and_force_pushes_show_in_the_timeline_and_change_the_live_tag() {
    let Some(w) = world().await else { return };
    w.branch("feat", "a.txt", "one\ntwo\n3\n", "Feature");
    let pull = w.open("feat", "Feature").await;
    let path = pull_path(pull.issue.number);
    let state = format!("{path}/-/state");
    let alice = w.client("alice").await;

    let first = alice.get(&state).await;
    first.assert_status(200);
    let tag = first.header("etag").unwrap().to_owned();
    // The same tag answers 304.
    let again = alice
        .send(
            alice
                .reqwest()
                .get(alice.url(&state))
                .header("If-None-Match", &tag),
        )
        .await;
    again.assert_status(304);

    // A push.
    w.more("feat", "b.txt", "b\n", "Add b");
    let moved = alice
        .send(
            alice
                .reqwest()
                .get(alice.url(&state))
                .header("If-None-Match", &tag),
        )
        .await;
    moved.assert_status(200);
    let tag2 = moved.header("etag").unwrap().to_owned();
    assert_ne!(tag, tag2);
    // Background work after a push (the mergeability job, the event feed) may move the tag again: the page
    // carries the tag of the state it was rendered from, so compare once the state holds still.
    let mut page = alice.get_page(&path).await;
    for _ in 0..50 {
        let before = alice.get(&state).await.header("etag").unwrap().to_owned();
        page = alice.get_page(&path).await;
        let after = alice.get(&state).await.header("etag").unwrap().to_owned();
        if before == after {
            assert_eq!(page.attr("#pull-live", "data-etag").unwrap(), after);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        page.text(".timeline").contains("pushed"),
        "{}",
        page.text(".timeline")
    );

    // A force push.
    w.work.git(&["checkout", "-q", "feat"]);
    w.work.git(&["reset", "-q", "--hard", "HEAD~1"]);
    w.work.git(&["commit", "-q", "--allow-empty", "-m", "Rewritten"]);
    w.work.git(&["push", "-q", "--force", &w.work.url, "feat"]);
    w.work.git(&["checkout", "-q", "main"]);
    let page = alice.get_page(&path).await;
    assert!(
        page.text(".timeline").contains("force-pushed"),
        "{}",
        page.text(".timeline")
    );
    assert_ne!(page.attr("#pull-live", "data-etag").unwrap(), tag2);
}
