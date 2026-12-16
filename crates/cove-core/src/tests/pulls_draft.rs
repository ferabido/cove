//! Draft pull requests (E11.11): the flag and the `WIP:` title prefix.

use super::pulls::World;
use crate::issues::{IssueRef, TimelineEvent};
use crate::pulls::{self, ListPullRequests, MergeOutcome, MergePullRequest, MergeStyle};
use crate::{Error, PageRequest};

fn update(w: &World, number: i64, title: Option<&str>, draft: Option<bool>) -> pulls::UpdatePullRequest {
    pulls::UpdatePullRequest {
        pull: IssueRef::new(w.repo.clone(), number),
        title: title.map(str::to_owned),
        body: None,
        draft,
        base: None,
    }
}

fn merge(w: &World, number: i64) -> MergePullRequest {
    MergePullRequest {
        pull: IssueRef::new(w.repo.clone(), number),
        style: Some(MergeStyle::Merge),
        title: None,
        message: None,
        delete_branch: false,
        expected_head: None,
        expected_base: None,
        override_protection: false,
    }
}

async fn open_titled(w: &World, head: &str, title: &str) -> pulls::PullRequest {
    pulls::create_pull_request(
        w.ctx(),
        &w.alice,
        pulls::CreatePullRequest {
            repo: w.repo.clone(),
            head_repo: None,
            head: head.into(),
            base: None,
            title: Some(title.into()),
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap()
}

async fn drafts(w: &World, draft: bool) -> Vec<i64> {
    let mut query = ListPullRequests::in_repo(w.repo.clone());
    query.draft = Some(draft);
    pulls::list_pull_requests(w.ctx(), &w.alice, query, PageRequest::first())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|p| p.listed.issue.number)
        .collect()
}

#[test]
fn the_prefix_match_is_case_insensitive_and_configurable() {
    let defaults: Vec<String> = pulls::DEFAULT_DRAFT_PREFIXES
        .iter()
        .map(|p| (*p).to_owned())
        .collect();
    assert!(pulls::title_prefix("WIP: x", &defaults).is_some());
    assert!(pulls::title_prefix("[wip] x", &defaults).is_some());
    assert!(pulls::title_prefix("  wip: x", &defaults).is_some());
    assert!(pulls::title_prefix("WIPE: x", &defaults).is_none());
    assert!(pulls::title_prefix("x WIP:", &defaults).is_none());
    assert!(pulls::title_prefix("é", &defaults).is_none());
    assert_eq!(
        pulls::strip_draft_prefixes("WIP: [WIP]  Add x", &defaults),
        "Add x"
    );
    let custom = vec!["Draft:".to_owned()];
    assert!(pulls::title_prefix("draft: x", &custom).is_some());
    assert!(pulls::title_prefix("WIP: x", &custom).is_none());
}

#[tokio::test]
async fn a_wip_title_is_a_draft_that_cannot_be_merged_and_ready_for_review_removes_it() {
    let w = World::new().await;
    w.branch("feature", "f.txt", "f\n", "Add f").await;
    w.branch("other", "o.txt", "o\n", "Add o").await;
    let pull = open_titled(&w, "feature", "WIP: Add f").await;
    assert!(pull.draft, "the prefix makes it a draft");
    let plain = open_titled(&w, "other", "Add o").await;
    assert!(!plain.draft);
    assert_eq!(drafts(&w, true).await, vec![1]);
    assert_eq!(drafts(&w, false).await, vec![2]);

    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge(&w, 1)).await,
        Err(Error::conflict(pulls::codes::DRAFT))
    );

    let ready = pulls::update_pull_request(w.ctx(), &w.alice, update(&w, 1, None, Some(false)))
        .await
        .unwrap();
    assert!(!ready.draft);
    assert_eq!(ready.issue.title, "Add f", "the prefix is gone");
    assert!(w.timeline(1).await.contains(&TimelineEvent::PullReadyForReview));
    assert_eq!(drafts(&w, true).await, Vec::<i64>::new());
    assert!(matches!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge(&w, 1))
            .await
            .unwrap(),
        MergeOutcome::Merged(_)
    ));
}

#[tokio::test]
async fn editing_the_title_toggles_the_draft_state_and_the_timeline_says_so() {
    let w = World::new().await;
    w.branch("feature", "f.txt", "f\n", "Add f").await;
    w.open("feature").await;
    let pull = pulls::update_pull_request(w.ctx(), &w.alice, update(&w, 1, Some("[WIP] Add f"), None))
        .await
        .unwrap();
    assert!(pull.draft);
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge(&w, 1)).await,
        Err(Error::conflict(pulls::codes::DRAFT))
    );
    let pull = pulls::update_pull_request(w.ctx(), &w.alice, update(&w, 1, Some("Add f"), None))
        .await
        .unwrap();
    assert!(!pull.draft);
    let timeline = w.timeline(1).await;
    assert!(timeline.contains(&TimelineEvent::PullConvertedToDraft));
    assert!(timeline.contains(&TimelineEvent::PullReadyForReview));
}

#[tokio::test]
async fn the_flag_and_the_prefix_are_independent_and_both_keep_timeline_entries() {
    let w = World::new().await;
    w.branch("feature", "f.txt", "f\n", "Add f").await;
    w.open("feature").await;
    let pull = pulls::update_pull_request(w.ctx(), &w.alice, update(&w, 1, None, Some(true)))
        .await
        .unwrap();
    assert!(pull.draft);
    assert_eq!(
        pull.issue.title, "Add f",
        "converting to a draft leaves the title alone"
    );
    // A title without prefix does not undo the flag.
    let pull = pulls::update_pull_request(w.ctx(), &w.alice, update(&w, 1, Some("Add f now"), None))
        .await
        .unwrap();
    assert!(pull.draft);
    let pull = pulls::update_pull_request(w.ctx(), &w.alice, update(&w, 1, None, Some(false)))
        .await
        .unwrap();
    assert!(!pull.draft);
    let timeline = w.timeline(1).await;
    assert_eq!(
        timeline
            .iter()
            .filter(|e| matches!(
                e,
                TimelineEvent::PullConvertedToDraft | TimelineEvent::PullReadyForReview
            ))
            .count(),
        2
    );
}
