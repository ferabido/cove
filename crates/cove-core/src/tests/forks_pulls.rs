//! Pull requests across forks (E11.14, E11.15).

use super::forks::{World, commit_to, put};
use super::repos::user;
use crate::actor::Actor;
use crate::issues::{IssueRef, TimelineEvent};
use crate::pulls::{self, CreatePullRequest, MergeOutcome, MergePullRequest, MergeStyle, PullState};
use crate::repos::{self, ChangeVisibility, RepoRef, Repository, Visibility};
use crate::{Error, PageRequest};

fn deadline() -> cove_git::Deadline {
    cove_git::Deadline::after(std::time::Duration::from_secs(30))
}

impl World {
    async fn open_from(
        &self,
        actor: &Actor,
        fork: &Repository,
        head: &str,
    ) -> Result<pulls::PullRequest, Error> {
        pulls::create_pull_request(
            self.ctx(),
            actor,
            CreatePullRequest {
                repo: self.repo.clone(),
                head_repo: Some(RepoRef::Id(fork.id)),
                head: head.into(),
                base: None,
                title: None,
                body: None,
                draft: false,
            },
        )
        .await
    }
}

// ---------------------------------------------------------------------------------------------------
// E11.14, E11.15: pull requests across forks

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_request_from_a_fork_is_tracked_checked_and_merged_in_the_base() {
    let w = World::new().await;
    let fork = w.bobs_fork().await;
    let bob = w.bob();
    let head = commit_to(
        w.ctx(),
        &bob,
        &RepoRef::Id(fork.id),
        "feature",
        Some("main"),
        vec![put("f.txt", "from the fork\n")],
        "Add f",
    )
    .await;
    // The base does not have the commit until the pull request brings it.
    assert_eq!(w.tip_in(w.repo_id, &head).await, None);

    // The suggestion names the head repository; the pull request is bob's, in alice's repository.
    let pull = w.open_from(&bob, &fork, "feature").await.unwrap();
    assert_eq!(pull.issue.number, 1);
    assert_eq!(pull.head_branch, "feature");
    assert_eq!(pull.head_commit, head);
    let from = pull.head_repository.clone().unwrap();
    assert_eq!(
        (from.full_name.as_str(), from.id, from.deleted),
        ("bob/demo", Some(fork.id), false)
    );
    assert_eq!(pull.issue.title, "Add f");
    assert_eq!(w.pull_ref(1).await.as_deref(), Some(head.as_str()));
    assert_eq!(
        w.tip_in(w.repo_id, "refs/heads/feature").await,
        None,
        "no branch is made"
    );
    assert_eq!(pull.checkout.fetch_command, "git fetch origin pull/1/head:pr-1");
    assert_eq!(pull.checkout.reference, "refs/pull/1/head");
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);

    // The same pair twice is refused; the same branch name of the base is not the same pair.
    assert_eq!(
        w.open_from(&bob, &fork, "feature").await.unwrap_err(),
        Error::conflict(pulls::codes::PULL_REQUEST_EXISTS)
    );

    // Pushing to the fork moves the head: reference, tracking and timeline follow.
    let second = commit_to(
        w.ctx(),
        &bob,
        &RepoRef::Id(fork.id),
        "feature",
        None,
        vec![put("g.txt", "g\n")],
        "Add g",
    )
    .await;
    let moved = w.get(1).await;
    assert_eq!(moved.head_commit, second);
    assert_eq!(w.pull_ref(1).await.as_deref(), Some(second.as_str()));
    assert!(
        w.timeline(1)
            .await
            .iter()
            .any(|e| matches!(e, TimelineEvent::PullPushed { commits: 1, .. }))
    );

    // The commits of the pull request are readable in the base.
    let commits = pulls::list_pull_commits(
        w.ctx(),
        &w.alice,
        pulls::ListPullCommits {
            pull: IssueRef::new(w.repo.clone(), 1),
            with_total: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    assert_eq!(commits.commits.items.len(), 2);

    // The head branch cannot be updated from the base repository.
    assert_eq!(
        pulls::update_branch(
            w.ctx(),
            &w.alice,
            pulls::UpdateBranch {
                pull: IssueRef::new(w.repo.clone(), 1),
                method: pulls::UpdateMethod::Merge,
                expected_head: None,
            }
        )
        .await
        .unwrap_err(),
        Error::conflict(pulls::codes::CROSS_REPOSITORY)
    );

    // Merging works from the base; the fork's branch stays where it is.
    let done = match pulls::merge_pull_request(
        w.ctx(),
        &w.alice,
        MergePullRequest {
            pull: IssueRef::new(w.repo.clone(), 1),
            style: Some(MergeStyle::Merge),
            title: None,
            message: None,
            delete_branch: true,
            expected_head: None,
            expected_base: None,
            override_protection: false,
        },
    )
    .await
    .unwrap()
    {
        MergeOutcome::Merged(done) => *done,
        other => panic!("{other:?}"),
    };
    assert_eq!(done.pull.pull_state, PullState::Merged);
    assert!(!done.head_branch_deleted);
    assert_eq!(
        w.tip_in(w.repo_id, "refs/heads/main").await.as_deref(),
        Some(done.commit.as_str())
    );
    assert_eq!(
        w.tip_in(fork.id, "refs/heads/feature").await.as_deref(),
        Some(second.as_str())
    );
    let msg = w
        .ctx()
        .repos()
        .log(
            w.repo_id.get(),
            cove_git::code::LogQuery {
                rev: done.commit.clone(),
                limit: 1,
                ..Default::default()
            },
            deadline(),
        )
        .await
        .unwrap();
    assert!(
        msg.items[0].message.contains("from bob/demo:feature into main"),
        "{}",
        msg.items[0].message
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_request_survives_the_deletion_of_the_fork() {
    let w = World::new().await;
    let fork = w.bobs_fork().await;
    let bob = w.bob();
    let head = commit_to(
        w.ctx(),
        &bob,
        &RepoRef::Id(fork.id),
        "feature",
        Some("main"),
        vec![put("f.txt", "from the fork\n")],
        "Add f",
    )
    .await;
    w.open_from(&bob, &fork, "feature").await.unwrap();

    repos::delete_repository(w.ctx(), &bob, RepoRef::Id(fork.id))
        .await
        .unwrap();
    std::fs::remove_dir_all(w.f.storage().trash_dir()).unwrap();

    let pull = w.get(1).await;
    assert_eq!(pull.pull_state, PullState::Open);
    let from = pull.head_repository.unwrap();
    assert!(from.deleted && from.id.is_none());
    assert_eq!(from.full_name, "bob/demo");
    assert_eq!(pull.head_commit, head);
    assert!(!pull.head_deleted);
    assert_eq!(w.pull_ref(1).await.as_deref(), Some(head.as_str()));
    // Its diff and commits are still there, and it merges.
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);
    let done = match pulls::merge_pull_request(
        w.ctx(),
        &w.alice,
        MergePullRequest {
            pull: IssueRef::new(w.repo.clone(), 1),
            style: Some(MergeStyle::Squash),
            title: None,
            message: None,
            delete_branch: false,
            expected_head: None,
            expected_base: None,
            override_protection: false,
        },
    )
    .await
    .unwrap()
    {
        MergeOutcome::Merged(done) => *done,
        other => panic!("{other:?}"),
    };
    assert_eq!(done.pull.pull_state, PullState::Merged);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_request_from_a_private_fork_hides_the_fork_from_those_who_may_not_read_it() {
    let w = World::new().await;
    let fork = w.bobs_fork().await;
    let bob = w.bob();
    // bob's fork becomes private.
    let preview = repos::preview_visibility_change(w.ctx(), &bob, RepoRef::Id(fork.id), Visibility::Private)
        .await
        .unwrap();
    repos::change_visibility(
        w.ctx(),
        &bob,
        ChangeVisibility {
            repo: RepoRef::Id(fork.id),
            visibility: Visibility::Private,
            confirm: preview.confirm,
        },
    )
    .await
    .unwrap();
    let head = commit_to(
        w.ctx(),
        &bob,
        &RepoRef::Id(fork.id),
        "secret-work",
        Some("main"),
        vec![put("f.txt", "private work\n")],
        "Private work",
    )
    .await;

    // Alice cannot read the fork, so she cannot name it as a head either.
    let admin = user(w.f.admin, false);
    let err = w.open_from(&w.alice, &fork, "secret-work").await.unwrap_err();
    assert_eq!(err, Error::invalid("head_repo", crate::codes::UNKNOWN));
    // Bob can: the pull request goes into the public base.
    let pull = w.open_from(&bob, &fork, "secret-work").await.unwrap();
    assert_eq!(pull.head_commit, head);
    // Everybody who reads the base reads the pull request and its commits (they are in the base now), and
    // the fetchable reference, but not the fork.
    for actor in [&admin, &w.alice, &Actor::Anonymous] {
        let seen = pulls::get_pull_request(w.ctx(), actor, IssueRef::new(w.repo.clone(), 1))
            .await
            .unwrap();
        assert_eq!(seen.head_commit, head);
    }
    assert_eq!(
        repos::get_repository(w.ctx(), &w.alice, RepoRef::Id(fork.id))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(w.pull_ref(1).await.as_deref(), Some(head.as_str()));
    // Pushes to the private fork are tracked all the same.
    let more = commit_to(
        w.ctx(),
        &bob,
        &RepoRef::Id(fork.id),
        "secret-work",
        None,
        vec![put("h.txt", "h\n")],
        "More",
    )
    .await;
    assert_eq!(w.get(1).await.head_commit, more);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_head_repository_must_belong_to_the_network() {
    let w = World::new().await;
    let stranger = w.f.create(w.f.bob, "stranger", Visibility::Public).await;
    commit_to(
        w.ctx(),
        &w.bob(),
        &RepoRef::Id(stranger.id),
        "feature",
        None,
        vec![put("s.txt", "s\n")],
        "Start",
    )
    .await;
    let err = pulls::create_pull_request(
        w.ctx(),
        &w.bob(),
        CreatePullRequest {
            repo: w.repo.clone(),
            head_repo: Some(RepoRef::Id(stranger.id)),
            head: "feature".into(),
            base: None,
            title: None,
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        Error::invalid("head_repo", pulls::codes::HEAD_REPOSITORY_UNRELATED)
    );
}
