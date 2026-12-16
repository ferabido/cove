//! Updating the head branch of a pull request from its base (E11.12).

use std::sync::{Arc, Mutex};

use cove_git::code::LogQuery;

use super::pulls::{World, commit_to, put};
use super::repos::user;
use super::repos_access::{collaborate, make_user};
use crate::actor::Actor;
use crate::code_write::{self, BoxFuture, ProtectionRequest, RefChange, RefProtection};
use crate::issues::{IssueRef, TimelineEvent};
use crate::pulls::{self, PullState, UpdateBranch, UpdateMethod, UpdateOutcome};
use crate::repos::Role;
use crate::{Ctx, Error};

fn input(w: &World, method: UpdateMethod) -> UpdateBranch {
    UpdateBranch {
        pull: IssueRef::new(w.repo.clone(), 1),
        method,
        expected_head: None,
    }
}

async fn tip(w: &World, branch: &str) -> String {
    w.ctx()
        .repos()
        .resolve_revision(
            w.repo_id.get(),
            &format!("refs/heads/{branch}"),
            cove_git::Deadline::after(std::time::Duration::from_secs(10)),
        )
        .await
        .unwrap()
        .commit
        .to_hex()
}

async fn log(w: &World, rev: &str, exclude: &[String]) -> Vec<cove_git::code::CommitInfo> {
    w.ctx()
        .repos()
        .log(
            w.repo_id.get(),
            LogQuery {
                rev: rev.into(),
                exclude: exclude.to_vec(),
                limit: 50,
                ..LogQuery::default()
            },
            cove_git::Deadline::after(std::time::Duration::from_secs(10)),
        )
        .await
        .unwrap()
        .items
}

/// A feature branch with two commits and a main that moved on.
async fn diverged() -> World {
    let w = World::new().await;
    w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    w.push("feature", "f2.txt", "two\n", "Add f2").await;
    w.push("main", "m.txt", "m\n", "Main moves").await;
    w.open("feature").await;
    w
}

#[tokio::test]
async fn a_merge_puts_the_base_into_the_head_and_the_pull_request_follows() {
    let w = diverged().await;
    let old_head = tip(&w, "feature").await;
    let main = tip(&w, "main").await;
    w.f.take_events();

    let done = pulls::update_branch(w.ctx(), &w.alice, input(&w, UpdateMethod::Merge))
        .await
        .unwrap();
    assert_eq!(done.method, UpdateMethod::Merge);
    assert_eq!(done.old_head, old_head);
    assert_eq!(done.base, main);
    assert_eq!(tip(&w, "feature").await, done.head);
    assert_eq!(tip(&w, "main").await, main, "the base does not move");
    let commits = log(&w, &done.head, &[]).await;
    assert_eq!(commits[0].parents.len(), 2);
    assert_eq!(commits[0].parents[0].to_hex(), old_head);
    assert_eq!(commits[0].parents[1].to_hex(), main);
    assert_eq!(commits[0].summary(), "Merge branch 'main' into feature");
    assert_eq!(commits[0].author.name, commits[0].committer.name);

    // Tracking saw the push.
    let pull = w.get(1).await;
    assert_eq!(pull.head_commit, done.head);
    assert_eq!(pull.base_commit, main);
    assert_eq!(pull.merge_base.as_deref(), Some(main.as_str()));
    assert_eq!(pull.pull_state, PullState::Open);
    assert!(
        w.timeline(1)
            .await
            .iter()
            .any(|e| matches!(e, TimelineEvent::PullPushed { to, .. } if *to == done.head))
    );
    // Now the head contains the base.
    assert_eq!(
        pulls::update_branch(w.ctx(), &w.alice, input(&w, UpdateMethod::Merge)).await,
        Err(Error::conflict(pulls::codes::UP_TO_DATE))
    );
}

#[tokio::test]
async fn a_rebase_replays_the_head_on_the_base_and_counts_as_a_force_push() {
    let w = diverged().await;
    let old_head = tip(&w, "feature").await;
    let main = tip(&w, "main").await;

    let done = pulls::update_branch(w.ctx(), &w.alice, input(&w, UpdateMethod::Rebase))
        .await
        .unwrap();
    assert_eq!(done.method, UpdateMethod::Rebase);
    assert_ne!(done.head, old_head);
    let commits = log(&w, &done.head, std::slice::from_ref(&main)).await;
    let summaries: Vec<&str> = commits.iter().map(|c| c.summary()).collect();
    assert_eq!(
        summaries,
        vec!["Add f2", "Add f1"],
        "the commits are replayed in order"
    );
    assert_eq!(
        commits[1].parents.iter().map(|p| p.to_hex()).collect::<Vec<_>>(),
        vec![main.clone()]
    );
    let pull = w.get(1).await;
    assert_eq!(pull.head_commit, done.head);
    assert!(
        w.timeline(1)
            .await
            .iter()
            .any(|e| matches!(e, TimelineEvent::PullForcePushed { .. }))
    );
    assert_eq!(
        pulls::update_branch(w.ctx(), &w.alice, input(&w, UpdateMethod::Rebase)).await,
        Err(Error::conflict(pulls::codes::UP_TO_DATE))
    );
}

#[tokio::test]
async fn conflicts_are_reported_and_nothing_changes() {
    let w = World::new().await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("main"),
        vec![put("a.txt", "one\nFEATURE\nthree\n")],
        "Feature edits",
    )
    .await;
    w.open("feature").await;
    w.push("main", "a.txt", "one\nMAIN\nthree\n", "Main edits").await;
    let (feature, main) = (tip(&w, "feature").await, tip(&w, "main").await);
    for method in [UpdateMethod::Merge, UpdateMethod::Rebase] {
        match pulls::try_update_branch(w.ctx(), &w.alice, input(&w, method))
            .await
            .unwrap()
        {
            UpdateOutcome::Conflicts { files, total } => {
                assert_eq!(files, vec!["a.txt".to_owned()]);
                assert_eq!(total, 1);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            pulls::update_branch(w.ctx(), &w.alice, input(&w, method)).await,
            Err(Error::conflict(pulls::codes::MERGE_CONFLICTS))
        );
        assert_eq!(
            (tip(&w, "feature").await, tip(&w, "main").await),
            (feature.clone(), main.clone())
        );
    }
}

#[tokio::test]
async fn the_expected_head_is_checked_and_closed_or_headless_pull_requests_refuse() {
    let w = diverged().await;
    let mut pinned = input(&w, UpdateMethod::Merge);
    pinned.expected_head = Some(tip(&w, "main").await);
    assert_eq!(
        pulls::update_branch(w.ctx(), &w.alice, pinned.clone()).await,
        Err(Error::conflict(pulls::codes::HEAD_CHANGED))
    );
    pinned.expected_head = Some("xyz".into());
    assert!(matches!(
        pulls::update_branch(w.ctx(), &w.alice, pinned.clone()).await,
        Err(Error::Invalid { .. })
    ));
    pinned.expected_head = Some(tip(&w, "feature").await);
    pulls::update_branch(w.ctx(), &w.alice, pinned).await.unwrap();

    w.push("main", "m2.txt", "m2\n", "Main again").await;
    pulls::close_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
        .await
        .unwrap();
    assert_eq!(
        pulls::update_branch(w.ctx(), &w.alice, input(&w, UpdateMethod::Merge)).await,
        Err(Error::conflict(pulls::codes::NOT_OPEN))
    );
    pulls::reopen_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
        .await
        .unwrap();
    code_write::delete_branch(
        w.ctx(),
        &w.alice,
        code_write::DeleteBranch {
            repo: w.repo.clone(),
            name: "feature".into(),
            expected_tip: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        pulls::update_branch(w.ctx(), &w.alice, input(&w, UpdateMethod::Merge)).await,
        Err(Error::conflict(pulls::codes::HEAD_DELETED))
    );
}

#[tokio::test]
async fn only_writers_update_the_branch() {
    let w = diverged().await;
    let before = tip(&w, "feature").await;
    let bob = user(w.f.bob, false);
    assert_eq!(
        pulls::update_branch(w.ctx(), &bob, input(&w, UpdateMethod::Merge)).await,
        Err(Error::Forbidden)
    );
    collaborate(&w.f, w.repo_id, w.f.bob, Role::Read).await;
    assert_eq!(
        pulls::update_branch(w.ctx(), &bob, input(&w, UpdateMethod::Merge)).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        pulls::update_branch(w.ctx(), &Actor::Anonymous, input(&w, UpdateMethod::Merge)).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(tip(&w, "feature").await, before);
    // A writer who is not the author may update it.
    let carol = make_user(&w.f, "carol").await;
    collaborate(&w.f, w.repo_id, carol, Role::Write).await;
    let carol = user(carol, false);
    pulls::update_branch(w.ctx(), &carol, input(&w, UpdateMethod::Merge))
        .await
        .unwrap();
    assert_ne!(tip(&w, "feature").await, before);
}

/// Records what it is asked and refuses the head branch.
struct Gate {
    seen: Mutex<Vec<(String, RefChange)>>,
}

impl RefProtection for Gate {
    fn check<'a>(
        &'a self,
        _ctx: &'a Ctx,
        request: &'a ProtectionRequest<'a>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.seen
            .lock()
            .unwrap()
            .push((request.reference.to_owned(), request.change));
        let deny = request.reference == "refs/heads/feature" && request.change == RefChange::Update;
        Box::pin(async move { if deny { Err(Error::Forbidden) } else { Ok(()) } })
    }
}

#[tokio::test]
async fn the_protection_hook_is_asked_for_the_head_branch() {
    use cove_store::{Store, StoreOptions};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(StoreOptions::in_dir(dir.path())).await.unwrap();
    let gate = Arc::new(Gate {
        seen: Mutex::default(),
    });
    let ctx = Ctx::builder(store)
        .events(crate::events::EventBus::default())
        .clock(Arc::new(crate::ManualClock::new(super::T0)))
        .initial_password_params(super::TEST_PARAMS)
        .ref_protection(gate.clone())
        .build()
        .await
        .unwrap();
    let alice = crate::users::create_user(
        &ctx,
        &Actor::System,
        crate::users::CreateUser {
            name: "alice".into(),
            email: "alice@example.com".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let actor = user(alice.id, false);
    let repo = crate::repos::create_repository(
        &ctx,
        &actor,
        crate::repos::CreateRepository {
            name: "demo".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo_ref = crate::repos::RepoRef::Id(repo.id);
    for (branch, start, file) in [("main", None, "a.txt"), ("feature", Some("main"), "b.txt")] {
        commit_to(
            &ctx,
            &actor,
            &repo_ref,
            branch,
            start,
            vec![put(file, "x\n")],
            "Commit",
        )
        .await;
    }
    commit_to(
        &ctx,
        &actor,
        &repo_ref,
        "main",
        None,
        vec![put("c.txt", "c\n")],
        "More",
    )
    .await;
    pulls::create_pull_request(
        &ctx,
        &actor,
        pulls::CreatePullRequest {
            repo: repo_ref.clone(),
            head_repo: None,
            head: "feature".into(),
            base: None,
            title: None,
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap();
    gate.seen.lock().unwrap().clear();
    let update = UpdateBranch {
        pull: IssueRef::new(repo_ref.clone(), 1),
        method: UpdateMethod::Rebase,
        expected_head: None,
    };
    assert_eq!(
        pulls::update_branch(&ctx, &actor, update).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        gate.seen.lock().unwrap().clone(),
        vec![("refs/heads/feature".to_owned(), RefChange::Update)]
    );
    let pull = pulls::get_pull_request(&ctx, &actor, IssueRef::new(repo_ref, 1))
        .await
        .unwrap();
    assert_eq!(pull.pull_state, PullState::Open, "nothing was written");
}
