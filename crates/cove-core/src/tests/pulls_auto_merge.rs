//! Auto-merge (E11.28): a schedule that fires when the reviews and checks it waits for arrive.

use super::pulls::World;
use super::repos::user;
use super::repos_access::collaborate;
use crate::actor::Actor;
use crate::issues::IssueRef;
use crate::protection::{self, CreateProtectionRule, RuleKind};
use crate::pulls::{
    self, AutoMergeOutcome, MergeStyle, PullState, ReviewVerdict, ScheduleAutoMerge, SubmitReview,
};
use crate::repos::Role;
use crate::statuses::{self, CommitState, CreateCommitStatus};
use crate::{Error, UserId};

fn schedule(w: &World, number: i64) -> ScheduleAutoMerge {
    ScheduleAutoMerge {
        pull: IssueRef::new(w.repo.clone(), number),
        style: Some(MergeStyle::Merge),
        title: None,
        message: None,
        delete_branch: false,
        keep_on_push: false,
    }
}

async fn writer(w: &World) -> (Actor, UserId) {
    let id = w.f.bob;
    collaborate(&w.f, w.repo_id, id, Role::Write).await;
    (user(id, false), id)
}

async fn rule(w: &World, set: impl FnOnce(&mut CreateProtectionRule)) {
    let mut input = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "main");
    set(&mut input);
    protection::create_protection_rule(w.ctx(), &w.alice, input)
        .await
        .unwrap();
}

async fn status(w: &World, sha: &str, context: &str, state: CommitState) {
    statuses::create_commit_status(
        w.ctx(),
        &w.alice,
        CreateCommitStatus {
            repo: w.repo.clone(),
            revision: sha.to_owned(),
            context: Some(context.to_owned()),
            state,
            target_url: None,
            description: None,
        },
    )
    .await
    .unwrap();
}

async fn approve(w: &World, who: &Actor, number: i64) {
    pulls::submit_review(
        w.ctx(),
        who,
        SubmitReview {
            pull: IssueRef::new(w.repo.clone(), number),
            review: None,
            verdict: ReviewVerdict::Approve,
            body: "good".into(),
        },
    )
    .await
    .unwrap();
}

async fn scheduled(w: &World, number: i64) -> Option<pulls::AutoMerge> {
    pulls::get_auto_merge(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_pull_request_with_nothing_in_the_way_is_merged_at_once() {
    let w = World::new().await;
    w.branch("feature", "f.txt", "f\n", "Feature").await;
    let number = w.open("feature").await.issue.number;
    let outcome = pulls::schedule_auto_merge(w.ctx(), &w.alice, schedule(&w, number))
        .await
        .unwrap();
    assert!(matches!(outcome, AutoMergeOutcome::Merged(_)), "{outcome:?}");
    assert_eq!(w.get(number).await.pull_state, PullState::Merged);
    assert!(scheduled(&w, number).await.is_none());
}

#[tokio::test]
async fn it_waits_for_the_approval_and_merges_when_it_arrives() {
    let w = World::new().await;
    let (bob, _) = writer(&w).await;
    rule(&w, |r| r.required_approvals = 1).await;
    w.branch("feature", "f.txt", "f\n", "Feature").await;
    let number = w.open("feature").await.issue.number;

    let outcome = pulls::schedule_auto_merge(w.ctx(), &w.alice, schedule(&w, number))
        .await
        .unwrap();
    let AutoMergeOutcome::Scheduled(auto) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(auto.blocker.as_deref(), Some("approvals_required"));
    assert_eq!(auto.scheduled_by.as_deref(), Some("alice"));
    assert_eq!(w.get(number).await.pull_state, PullState::Open);

    approve(&w, &bob, number).await;
    assert_eq!(w.get(number).await.pull_state, PullState::Merged);
    assert!(scheduled(&w, number).await.is_none(), "the schedule is spent");
}

#[tokio::test]
async fn it_waits_for_the_checks_and_follows_their_states() {
    let w = World::new().await;
    rule(&w, |r| r.required_contexts = vec!["ci/build".into()]).await;
    let head = w.branch("feature", "f.txt", "f\n", "Feature").await;
    let number = w.open("feature").await.issue.number;
    let outcome = pulls::schedule_auto_merge(w.ctx(), &w.alice, schedule(&w, number))
        .await
        .unwrap();
    assert!(matches!(outcome, AutoMergeOutcome::Scheduled(_)));
    assert_eq!(
        scheduled(&w, number).await.unwrap().blocker.as_deref(),
        Some("status_missing")
    );

    status(&w, &head, "ci/build", CommitState::Pending).await;
    assert_eq!(
        scheduled(&w, number).await.unwrap().blocker.as_deref(),
        Some("status_pending")
    );
    status(&w, &head, "ci/build", CommitState::Failure).await;
    assert_eq!(
        scheduled(&w, number).await.unwrap().blocker.as_deref(),
        Some("status_failed")
    );
    assert_eq!(w.get(number).await.pull_state, PullState::Open);

    status(&w, &head, "ci/build", CommitState::Success).await;
    assert_eq!(w.get(number).await.pull_state, PullState::Merged);
    assert!(scheduled(&w, number).await.is_none());
}

#[tokio::test]
async fn a_status_of_another_commit_does_not_fire_it() {
    let w = World::new().await;
    rule(&w, |r| r.required_contexts = vec!["ci/build".into()]).await;
    w.branch("feature", "f.txt", "f\n", "Feature").await;
    let number = w.open("feature").await.issue.number;
    pulls::schedule_auto_merge(w.ctx(), &w.alice, schedule(&w, number))
        .await
        .unwrap();
    status(&w, &w.main.clone(), "ci/build", CommitState::Success).await;
    assert_eq!(w.get(number).await.pull_state, PullState::Open);
    assert!(scheduled(&w, number).await.is_some());
}

#[tokio::test]
async fn a_push_to_the_head_cancels_the_schedule_unless_it_is_kept() {
    let w = World::new().await;
    rule(&w, |r| r.required_contexts = vec!["ci/build".into()]).await;
    w.branch("one", "one.txt", "1\n", "One").await;
    w.branch("two", "two.txt", "2\n", "Two").await;
    let n1 = w.open("one").await.issue.number;
    let n2 = w.open("two").await.issue.number;
    pulls::schedule_auto_merge(w.ctx(), &w.alice, schedule(&w, n1))
        .await
        .unwrap();
    let mut keep = schedule(&w, n2);
    keep.keep_on_push = true;
    pulls::schedule_auto_merge(w.ctx(), &w.alice, keep).await.unwrap();

    w.push("one", "one2.txt", "1b\n", "One more").await;
    let new_two = w.push("two", "two2.txt", "2b\n", "Two more").await;
    assert!(scheduled(&w, n1).await.is_none(), "cancelled by the push");
    let kept = scheduled(&w, n2).await.expect("kept");
    assert_eq!(kept.head_commit, new_two);

    status(&w, &new_two, "ci/build", CommitState::Success).await;
    assert_eq!(w.get(n2).await.pull_state, PullState::Merged);
    assert_eq!(w.get(n1).await.pull_state, PullState::Open);
}

#[tokio::test]
async fn cancelling_and_the_rules_of_who_may_schedule() {
    let w = World::new().await;
    rule(&w, |r| r.required_approvals = 1).await;
    w.branch("feature", "f.txt", "f\n", "Feature").await;
    let number = w.open("feature").await.issue.number;
    // Bob has no access to write: he may not schedule.
    let bob = user(w.f.bob, false);
    let denied = pulls::schedule_auto_merge(w.ctx(), &bob, schedule(&w, number)).await;
    assert!(
        matches!(denied, Err(Error::Forbidden | Error::NotFound)),
        "{denied:?}"
    );

    pulls::schedule_auto_merge(w.ctx(), &w.alice, schedule(&w, number))
        .await
        .unwrap();
    assert!(scheduled(&w, number).await.is_some());
    assert!(
        pulls::cancel_auto_merge(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
            .await
            .unwrap()
    );
    assert!(scheduled(&w, number).await.is_none());
    assert!(
        !pulls::cancel_auto_merge(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
            .await
            .unwrap(),
        "cancelling twice changes nothing"
    );
}

#[tokio::test]
async fn a_style_the_repository_forbids_and_a_closed_pull_request_are_refused() {
    let w = World::new().await;
    pulls::set_merge_settings(
        w.ctx(),
        &w.alice,
        w.repo.clone(),
        pulls::MergeSettings {
            allowed: vec![MergeStyle::Squash],
            default_style: MergeStyle::Squash,
        },
    )
    .await
    .unwrap();
    w.branch("feature", "f.txt", "f\n", "Feature").await;
    let number = w.open("feature").await.issue.number;
    assert_eq!(
        pulls::schedule_auto_merge(w.ctx(), &w.alice, schedule(&w, number))
            .await
            .unwrap_err(),
        Error::conflict(pulls::codes::STYLE_NOT_ALLOWED)
    );
    pulls::close_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap();
    let mut squash = schedule(&w, number);
    squash.style = Some(MergeStyle::Squash);
    assert_eq!(
        pulls::schedule_auto_merge(w.ctx(), &w.alice, squash)
            .await
            .unwrap_err(),
        Error::conflict(pulls::codes::NOT_OPEN)
    );
}
