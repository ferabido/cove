//! E11.28: the merge box offers "merge when ready", shows the schedule and cancels it.

mod code_files_support;
mod pull_support;

use cove_core::protection::{self, CreateProtectionRule, RuleKind};
use cove_core::pulls::{self, PullState, ReviewVerdict, SubmitReview};
use pull_support::{pull_path, world};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_pull_request_can_be_scheduled_and_merges_when_it_is_approved() {
    let Some(w) = world().await else { return };
    let mut rule = CreateProtectionRule::new(
        cove_core::repos::RepoRef::name("alice", "demo"),
        RuleKind::Branch,
        "main",
    );
    rule.required_approvals = 1;
    protection::create_protection_rule(w.ctx(), &w.alice, rule)
        .await
        .unwrap();
    w.branch("feat", "b.txt", "b\n", "Add b");
    let n = w.open("feat", "Add b").await.issue.number;

    let alice = w.client("alice").await;
    let page = alice.get_page(&pull_path(n)).await;
    page.assert_exists("#blocker-approvals_required");
    page.assert_exists("#auto-merge-form");
    page.assert_missing("#auto-merge");

    alice
        .submit_form(
            &pull_path(n),
            &format!("{}/auto-merge", pull_path(n)),
            &[("style", "squash")],
        )
        .await
        .assert_status(303);
    let page = alice.get_page(&pull_path(n)).await;
    page.assert_exists("#auto-merge");
    page.assert_exists("#auto-merge-waiting");
    page.assert_missing("#auto-merge-form");
    assert!(page.text("#auto-merge").contains("alice"));

    // Cancelling brings the form back.
    alice
        .submit_form(&pull_path(n), &format!("{}/auto-merge/cancel", pull_path(n)), &[])
        .await
        .assert_status(303);
    alice
        .get_page(&pull_path(n))
        .await
        .assert_exists("#auto-merge-form");

    // Schedule again; the approval of a writer merges it.
    alice
        .submit_form(
            &pull_path(n),
            &format!("{}/auto-merge", pull_path(n)),
            &[("style", "merge")],
        )
        .await
        .assert_status(303);
    pulls::submit_review(
        w.ctx(),
        &w.bob,
        SubmitReview {
            pull: w.pull_ref(n),
            review: None,
            verdict: ReviewVerdict::Approve,
            body: "ok".into(),
        },
    )
    .await
    .unwrap();
    let pull = pulls::get_pull_request(w.ctx(), &w.alice, w.pull_ref(n))
        .await
        .unwrap();
    assert_eq!(pull.pull_state, PullState::Merged);
    alice.get_page(&pull_path(n)).await.assert_exists("#merge-merged");
}
