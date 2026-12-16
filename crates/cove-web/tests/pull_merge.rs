//! E11.24: the merge box: blockers, styles, update branch, branch deletion.

mod code_files_support;
mod pull_support;

use cove_core::pulls::{self, MergeSettings, MergeStyle, PullState};
use cove_core::repos::RepoRef;
use pull_support::{PullWorld, pull_path, world};

/// Runs the mergeability job of the pull request's current pair of tips, as a worker would.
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

async fn page(w: &PullWorld, who: &str, n: i64) -> cove_test::Page {
    settle(w, n).await;
    w.client(who).await.get_page(&pull_path(n)).await
}

async fn post(
    w: &PullWorld,
    who: &str,
    n: i64,
    action: &str,
    fields: &[(&str, &str)],
) -> cove_test::TestResponse {
    settle(w, n).await;
    w.client(who)
        .await
        .submit_form(&pull_path(n), &format!("{}/{action}", pull_path(n)), fields)
        .await
}

async fn state(w: &PullWorld, n: i64) -> PullState {
    pulls::get_pull_request(w.ctx(), &w.alice, w.pull_ref(n))
        .await
        .unwrap()
        .pull_state
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clean_pull_request_offers_every_allowed_style() {
    let Some(w) = world().await else { return };
    w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;
    // Until the job ran the box says so and offers no form.
    // A worker may already have run it, so this holds only while the box still says so.
    let checking = w.client("bob").await.get_page(&pull_path(n)).await;
    if checking.exists("#blocker-checking") {
        checking.assert_missing(".merge-style");
    }
    let p = page(&w, "bob", n).await;
    p.assert_exists("#merge-box.merge-ready");
    p.assert_count(".blocker", 0);
    for style in ["merge", "squash", "rebase", "fast_forward_only"] {
        p.assert_exists(&format!("#merge-style-{style}"));
    }
    // Readers see no forms.
    let carol = page(&w, "carol", n).await;
    carol.assert_missing(".merge-style");
    carol.assert_exists("#merge-ready");

    // The repository restricts the styles.
    pulls::set_merge_settings(
        w.ctx(),
        &w.alice,
        RepoRef::name("alice", "demo"),
        MergeSettings {
            allowed: vec![MergeStyle::Squash],
            default_style: MergeStyle::Squash,
        },
    )
    .await
    .unwrap();
    let p = page(&w, "bob", n).await;
    p.assert_count(".merge-style", 1);
    p.assert_exists("#merge-style-squash");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_style_merges_and_the_page_shows_the_result() {
    let Some(w) = world().await else { return };
    for (i, style) in ["merge", "squash", "rebase"].into_iter().enumerate() {
        let branch = format!("feat-{style}");
        let file = format!("f{i}.txt");
        w.branch(&branch, &file, "x\n", &format!("Add {file}"));
        let n = w.open(&branch, &format!("Add {file}")).await.issue.number;
        let response = post(
            &w,
            "bob",
            n,
            "merge",
            &[
                ("style", style),
                ("title", "Custom title"),
                ("message", "Custom body"),
                ("delete_branch", "1"),
            ],
        )
        .await;
        response.assert_status(303);
        assert_eq!(state(&w, n).await, PullState::Merged, "{style}");
        let p = page(&w, "alice", n).await;
        p.assert_exists("#merge-merged");
        assert_eq!(p.attr("#pull-state", "data-state").unwrap(), "merged");
        // The branch was deleted along with the merge.
        p.assert_missing("#delete-branch-box");
        // Main moves on: the next branch starts from there.
        w.work.git(&["pull", "-q", &w.work.url, "main"]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fast_forward_only_merges_a_branch_that_is_ahead() {
    let Some(w) = world().await else { return };
    w.branch("ff", "ff.txt", "x\n", "Add ff");
    let n = w.open("ff", "Fast").await.issue.number;
    post(&w, "bob", n, "merge", &[("style", "fast_forward_only")])
        .await
        .assert_status(303);
    assert_eq!(state(&w, n).await, PullState::Merged);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blockers_hide_the_forms() {
    let Some(w) = world().await else { return };

    // Draft: a blocker with the ready button; marking it ready lifts it.
    w.branch("d", "d.txt", "x\n", "Draft work");
    let d = w.open_as(&w.alice, "d", "Draft work", true).await.issue.number;
    let p = page(&w, "alice", d).await;
    p.assert_exists("#blocker-draft");
    p.assert_missing(".merge-style");
    post(&w, "alice", d, "draft", &[("action", "ready")])
        .await
        .assert_status(303);
    let p = page(&w, "alice", d).await;
    p.assert_missing("#blocker-draft");
    p.assert_exists("#merge-style-merge");
    p.assert_exists("#convert-to-draft");

    // Conflicts: the files are listed, and a merge attempt is refused.
    w.branch("c", "a.txt", "one\nTWO\nthree\n", "Change two");
    let c = w.open("c", "Conflicting").await.issue.number;
    w.advance_main("a.txt", "one\n2\nthree\n", "Change two on main");
    let p = page(&w, "alice", c).await;
    p.assert_exists("#blocker-conflicts");
    assert!(p.text("#conflict-files").contains("a.txt"));
    p.assert_missing(".merge-style");
    let response = post(&w, "alice", c, "merge", &[("style", "merge")]).await;
    assert!(response.status() >= 400, "{}", response.status());
    assert_eq!(state(&w, c).await, PullState::Open);

    // Closed.
    w.client("alice")
        .await
        .submit_form(
            &pull_path(c),
            &format!("/alice/demo/issues/{c}/state"),
            &[("action", "close")],
        )
        .await;
    let p = page(&w, "alice", c).await;
    p.assert_exists("#merge-closed");
    p.assert_missing(".merge-style");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_head_behind_the_base_can_be_updated_and_a_stale_page_is_refused() {
    let Some(w) = world().await else { return };
    w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;
    w.advance_main("c.txt", "c\n", "Add c on main");
    let p = page(&w, "bob", n).await;
    p.assert_exists("#update-branch");
    let old_head = p
        .attr("#merge-style-merge input[name=expected_head]", "value")
        .unwrap();

    post(
        &w,
        "bob",
        n,
        "update-branch",
        &[("method", "merge"), ("expected_head", &old_head)],
    )
    .await
    .assert_status(303);
    let after = page(&w, "bob", n).await;
    after.assert_missing("#update-branch");
    let new_head = after
        .attr("#merge-style-merge input[name=expected_head]", "value")
        .unwrap();
    assert_ne!(old_head, new_head);

    // A merge with the old tips is refused and nothing merges.
    let response = post(
        &w,
        "bob",
        n,
        "merge",
        &[("style", "merge"), ("expected_head", &old_head)],
    )
    .await;
    assert!(response.status() >= 400, "{}", response.status());
    assert_eq!(state(&w, n).await, PullState::Open);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conflicting_updates_show_the_files() {
    let Some(w) = world().await else { return };
    w.branch("c", "a.txt", "one\nTWO\nthree\n", "Change two");
    let n = w.open("c", "Conflicting").await.issue.number;
    w.advance_main("a.txt", "one\n2\nthree\n", "Change two on main");
    let response = post(&w, "alice", n, "update-branch", &[("method", "rebase")]).await;
    assert!(response.status() >= 400, "{}", response.status());
    let p = response.page();
    p.assert_exists("#merge-notice");
    assert!(p.text("#merge-notice-files").contains("a.txt"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_pull_request_offers_deleting_its_branch() {
    let Some(w) = world().await else { return };
    w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;
    post(&w, "bob", n, "merge", &[("style", "merge")])
        .await
        .assert_status(303);
    let p = page(&w, "bob", n).await;
    p.assert_exists("#delete-branch-box");
    post(&w, "bob", n, "delete-branch", &[]).await.assert_status(303);
    page(&w, "bob", n).await.assert_missing("#delete-branch-box");

    // An open pull request keeps its branch.
    w.branch("open", "o.txt", "o\n", "Open");
    let o = w.open("open", "Open").await.issue.number;
    let response = post(&w, "bob", o, "delete-branch", &[]).await;
    assert!(response.status() >= 400, "{}", response.status());
}
