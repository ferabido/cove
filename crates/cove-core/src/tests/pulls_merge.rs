//! Merge styles, close, reopen and auto-close of pull requests (E11.4, E11.5).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cove_git::code::{CommitInfo, LogQuery};

use super::pulls::{World, commit_to, put};
use super::repos::user;
use super::repos_access::{collaborate, make_user};
use crate::actor::Actor;
use crate::code_write::{self, BoxFuture, ProtectionRequest, RefChange, RefProtection};
use crate::events::Event;
use crate::issues::{self, CreateIssue, IssueRef, IssueState, TimelineEvent};
use crate::pulls::{self, MergeOutcome, MergePullRequest, MergeResult, MergeSettings, MergeStyle, PullState};
use crate::repos::Role;
use crate::{Ctx, Error};

fn merge_input(w: &World, number: i64, style: MergeStyle) -> MergePullRequest {
    MergePullRequest {
        pull: IssueRef::new(w.repo.clone(), number),
        style: Some(style),
        title: None,
        message: None,
        delete_branch: false,
        expected_head: None,
        expected_base: None,
        override_protection: false,
    }
}

async fn merged(w: &World, actor: &Actor, input: MergePullRequest) -> MergeResult {
    match pulls::merge_pull_request(w.ctx(), actor, input).await.unwrap() {
        MergeOutcome::Merged(done) => *done,
        other => panic!("{other:?}"),
    }
}

async fn log(w: &World, rev: &str, limit: usize) -> Vec<CommitInfo> {
    w.ctx()
        .repos()
        .log(
            w.repo_id.get(),
            LogQuery {
                rev: rev.into(),
                limit,
                ..LogQuery::default()
            },
            cove_git::Deadline::after(std::time::Duration::from_secs(10)),
        )
        .await
        .unwrap()
        .items
}

async fn tip(w: &World, branch: &str) -> Option<String> {
    w.ctx()
        .repos()
        .resolve_revision(
            w.repo_id.get(),
            &format!("refs/heads/{branch}"),
            cove_git::Deadline::after(std::time::Duration::from_secs(10)),
        )
        .await
        .ok()
        .map(|r| r.commit.to_hex())
}

async fn open_issue(w: &World, title: &str) -> i64 {
    issues::create_issue(
        w.ctx(),
        &w.alice,
        CreateIssue {
            repo: w.repo.clone(),
            title: title.into(),
            body: String::new(),
        },
    )
    .await
    .unwrap()
    .number
}

async fn issue_state(w: &World, number: i64) -> IssueState {
    issues::get_issue(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap()
        .state
}

/// A world with a feature branch that has two commits and a main that moved on, so nothing fast-forwards.
async fn diverged() -> World {
    let w = World::new().await;
    w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    w.push("feature", "f2.txt", "two\n", "Add f2").await;
    w.push("main", "m.txt", "m\n", "Main moves").await;
    w
}

// ---------------------------------------------------------------------------------------------------
// E11.4: styles

#[tokio::test]
async fn a_merge_commit_has_the_gitea_message_and_records_the_merge() {
    let w = diverged().await;
    let pull = w.open("feature").await;
    let head = pull.head_commit.clone();
    let old_base = tip(&w, "main").await.unwrap();
    w.f.take_events();

    let done = merged(&w, &w.alice, merge_input(&w, 1, MergeStyle::Merge)).await;
    assert_eq!(done.style, MergeStyle::Merge);
    assert_eq!(done.pull.pull_state, PullState::Merged);
    assert_eq!(done.pull.merge_commit.as_deref(), Some(done.commit.as_str()));
    assert!(done.pull.merged_at.is_some());
    assert!(!done.head_branch_deleted);
    assert_eq!(tip(&w, "main").await.as_deref(), Some(done.commit.as_str()));
    assert_eq!(
        tip(&w, "feature").await.as_deref(),
        Some(head.as_str()),
        "the head stays"
    );

    let commits = log(&w, "main", 1).await;
    let c = &commits[0];
    assert_eq!(
        c.message.trim_end(),
        format!(
            "Merge pull request '{}' (#1) from feature into main",
            pull.issue.title
        )
    );
    assert_eq!(
        c.parents.iter().map(|p| p.to_hex()).collect::<Vec<_>>(),
        vec![old_base, head]
    );
    assert_eq!(
        (c.author.email.as_str(), c.committer.email.as_str()),
        ("alice@example.com", "alice@example.com")
    );

    assert!(w.timeline(1).await.iter().any(|e| matches!(e,
        TimelineEvent::PullMerged { style, commit } if style == "merge" && *commit == done.commit)));
    let events = w.f.take_events();
    assert!(events.iter().any(|e| matches!(&e.event,
        Event::PullRequestMerged(m) if m.issue.number == 1 && m.merge_commit == done.commit && m.style == "merge")));
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, Event::RepositoryPushed(_))),
        "recorded like a push"
    );

    // Merging again is refused: it is merged.
    let again = pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(&w, 1, MergeStyle::Merge)).await;
    assert_eq!(again, Err(Error::conflict(pulls::codes::NOT_OPEN)));
}

#[tokio::test]
async fn a_squash_is_authored_by_the_pull_request_author_committed_by_the_merger_with_co_authors() {
    let w = diverged().await;
    let bob = w.f.bob;
    let carol = make_user(&w.f, "carol").await;
    collaborate(&w.f, w.repo_id, bob, Role::Write).await;
    collaborate(&w.f, w.repo_id, carol, Role::Write).await;
    // A commit by carol on the head branch.
    commit_to(
        w.ctx(),
        &user(carol, false),
        &w.repo,
        "feature",
        None,
        vec![put("c.txt", "c\n")],
        "Add c",
    )
    .await;
    w.open("feature").await;

    let done = merged(&w, &user(bob, false), merge_input(&w, 1, MergeStyle::Squash)).await;
    let c = &log(&w, "main", 1).await[0];
    assert_eq!(c.parents.len(), 1);
    assert_eq!(
        c.message.trim_end(),
        "Feature (#1)\n\n* Add f1\n* Add f2\n* Add c\n\nCo-authored-by: carol <carol@example.com>",
        "title and number, the commit list, the other authors"
    );
    assert_eq!(c.author.email, "alice@example.com");
    assert_eq!(c.committer.email, "bob@example.com");
    assert_eq!(done.commit, c.id.to_hex());
    assert_eq!(done.pull.pull_state, PullState::Merged);
    // The merger is recorded.
    let row = cove_store::pulls::get(w.ctx().store().reader(), done.pull.issue.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.merged_by_id, Some(bob));

    // The title and message are the merger's to replace.
    let w = diverged().await;
    w.open("feature").await;
    let mut input = merge_input(&w, 1, MergeStyle::Squash);
    input.title = Some("My subject".into());
    input.message = Some("My body".into());
    merged(&w, &w.alice, input).await;
    assert_eq!(
        log(&w, "main", 1).await[0].message.trim_end(),
        "My subject\n\nMy body"
    );
}

#[tokio::test]
async fn a_rebase_replays_the_commits_with_their_authors_and_the_merger_as_committer() {
    let w = diverged().await;
    let bob = w.f.bob;
    collaborate(&w.f, w.repo_id, bob, Role::Write).await;
    w.open("feature").await;
    let old_base = tip(&w, "main").await.unwrap();
    let done = merged(&w, &user(bob, false), merge_input(&w, 1, MergeStyle::Rebase)).await;
    let commits = log(&w, "main", 3).await;
    assert_eq!(commits[0].message.trim_end(), "Add f2");
    assert_eq!(commits[1].message.trim_end(), "Add f1");
    assert_eq!(commits[2].id.to_hex(), old_base);
    assert!(commits[..2].iter().all(|c| c.author.email == "alice@example.com"));
    assert!(
        commits[..2]
            .iter()
            .all(|c| c.committer.email == "bob@example.com")
    );
    assert_eq!(done.commit, commits[0].id.to_hex());
    assert_eq!(done.pull.merge_commit.as_deref(), Some(done.commit.as_str()));
}

#[tokio::test]
async fn fast_forward_only_moves_the_base_to_the_head_or_refuses() {
    let w = World::new().await;
    let feature = w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    w.open("feature").await;
    let done = merged(&w, &w.alice, merge_input(&w, 1, MergeStyle::FastForwardOnly)).await;
    assert_eq!(done.commit, feature);
    assert_eq!(tip(&w, "main").await.as_deref(), Some(feature.as_str()));

    let w = diverged().await;
    w.open("feature").await;
    let before = tip(&w, "main").await;
    let refused =
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(&w, 1, MergeStyle::FastForwardOnly)).await;
    assert_eq!(refused, Err(Error::conflict(pulls::codes::NOT_FAST_FORWARD)));
    assert_eq!(tip(&w, "main").await, before);
    assert_eq!(w.get(1).await.pull_state, PullState::Open);
}

#[tokio::test]
async fn allowed_styles_and_the_default_are_repository_settings() {
    let w = diverged().await;
    w.open("feature").await;
    let defaults = pulls::get_merge_settings(w.ctx(), &w.alice, w.repo.clone())
        .await
        .unwrap();
    assert_eq!(defaults.allowed, MergeStyle::ALL.to_vec());
    assert_eq!(defaults.default_style, MergeStyle::Merge);

    // Invalid settings.
    let bad = pulls::set_merge_settings(
        w.ctx(),
        &w.alice,
        w.repo.clone(),
        MergeSettings {
            allowed: vec![],
            default_style: MergeStyle::Merge,
        },
    )
    .await;
    assert!(matches!(bad, Err(Error::Invalid { .. })), "{bad:?}");
    let bad = pulls::set_merge_settings(
        w.ctx(),
        &w.alice,
        w.repo.clone(),
        MergeSettings {
            allowed: vec![MergeStyle::Squash],
            default_style: MergeStyle::Rebase,
        },
    )
    .await;
    assert!(matches!(bad, Err(Error::Invalid { .. })), "{bad:?}");
    // Settings need admin access.
    let denied =
        pulls::set_merge_settings(w.ctx(), &user(w.f.bob, false), w.repo.clone(), defaults.clone()).await;
    assert!(
        matches!(denied, Err(Error::Forbidden | Error::NotFound)),
        "{denied:?}"
    );

    pulls::set_merge_settings(
        w.ctx(),
        &w.alice,
        w.repo.clone(),
        MergeSettings {
            allowed: vec![MergeStyle::Squash, MergeStyle::Rebase],
            default_style: MergeStyle::Rebase,
        },
    )
    .await
    .unwrap();
    let refused = pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(&w, 1, MergeStyle::Merge)).await;
    assert_eq!(refused, Err(Error::conflict(pulls::codes::STYLE_NOT_ALLOWED)));
    // No style named: the default (rebase) is used.
    let mut input = merge_input(&w, 1, MergeStyle::Merge);
    input.style = None;
    let done = merged(&w, &w.alice, input).await;
    assert_eq!(done.style, MergeStyle::Rebase);
}

#[tokio::test]
async fn conflicts_are_reported_with_their_files_even_when_the_cache_says_mergeable() {
    let w = World::new().await;
    w.branch("feature", "a.txt", "one\nTWO\nthree\n", "Feature edit")
        .await;
    w.push("main", "a.txt", "one\nzwei\nthree\n", "Main edit").await;
    w.open("feature").await;
    let before = tip(&w, "main").await;
    for style in [MergeStyle::Merge, MergeStyle::Squash, MergeStyle::Rebase] {
        let outcome = pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(&w, 1, style))
            .await
            .unwrap();
        assert_eq!(
            outcome,
            MergeOutcome::Conflicts {
                files: vec!["a.txt".into()],
                total: 1
            },
            "{style:?}"
        );
    }
    assert_eq!(tip(&w, "main").await, before);
    assert_eq!(w.get(1).await.pull_state, PullState::Open);
}

#[tokio::test]
async fn a_base_that_moved_fails_cleanly_and_a_pinned_head_is_checked() {
    let w = diverged().await;
    let pull = w.open("feature").await;
    let seen_base = tip(&w, "main").await.unwrap();
    w.push("main", "race.txt", "race\n", "Race").await;
    let before = tip(&w, "main").await;
    let mut input = merge_input(&w, 1, MergeStyle::Merge);
    input.expected_base = Some(seen_base);
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, input).await,
        Err(Error::conflict(code_write::codes::BRANCH_CHANGED))
    );
    assert_eq!(tip(&w, "main").await, before);

    // The head moved since the caller looked.
    w.push("feature", "f3.txt", "three\n", "Add f3").await;
    let mut input = merge_input(&w, 1, MergeStyle::Merge);
    input.expected_head = Some(pull.head_commit);
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, input).await,
        Err(Error::conflict(pulls::codes::HEAD_CHANGED))
    );
    assert_eq!(tip(&w, "main").await, before);
    assert_eq!(w.get(1).await.pull_state, PullState::Open);
}

#[tokio::test]
async fn drafts_closed_pull_requests_and_missing_branches_cannot_be_merged() {
    let w = diverged().await;
    w.open("feature").await;
    pulls::update_pull_request(
        w.ctx(),
        &w.alice,
        pulls::UpdatePullRequest {
            pull: IssueRef::new(w.repo.clone(), 1),
            title: None,
            body: None,
            draft: Some(true),
            base: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(&w, 1, MergeStyle::Merge)).await,
        Err(Error::conflict(pulls::codes::DRAFT))
    );
    pulls::update_pull_request(
        w.ctx(),
        &w.alice,
        pulls::UpdatePullRequest {
            pull: IssueRef::new(w.repo.clone(), 1),
            title: None,
            body: None,
            draft: Some(false),
            base: None,
        },
    )
    .await
    .unwrap();
    // Head branch gone.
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
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(&w, 1, MergeStyle::Merge)).await,
        Err(Error::conflict(pulls::codes::HEAD_DELETED))
    );
    pulls::close_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
        .await
        .unwrap();
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(&w, 1, MergeStyle::Merge)).await,
        Err(Error::conflict(pulls::codes::NOT_OPEN))
    );
    // Invalid texts.
    let mut input = merge_input(&w, 1, MergeStyle::Merge);
    input.title = Some("two\nlines".into());
    assert!(matches!(
        pulls::merge_pull_request(w.ctx(), &w.alice, input).await,
        Err(Error::Invalid { .. })
    ));
}

#[tokio::test]
async fn only_writers_merge() {
    let w = diverged().await;
    w.open("feature").await;
    let bob = user(w.f.bob, false);
    // A public repository: bob reads it but cannot write.
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &bob, merge_input(&w, 1, MergeStyle::Merge)).await,
        Err(Error::Forbidden)
    );
    collaborate(&w.f, w.repo_id, w.f.bob, Role::Read).await;
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &bob, merge_input(&w, 1, MergeStyle::Merge)).await,
        Err(Error::Forbidden)
    );
    assert_eq!(w.get(1).await.pull_state, PullState::Open);
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &Actor::Anonymous, merge_input(&w, 1, MergeStyle::Merge)).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn deleting_the_head_branch_retargets_pull_requests_that_were_based_on_it() {
    let w = World::new().await;
    w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    // A second pull request stacked on the first one's head.
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "stacked",
        Some("feature"),
        vec![put("s.txt", "s\n")],
        "Stacked",
    )
    .await;
    w.open("feature").await;
    let stacked = w.open_pair("stacked", "feature").await;
    assert_eq!(stacked.issue.number, 2);

    let mut input = merge_input(&w, 1, MergeStyle::Merge);
    input.delete_branch = true;
    let done = merged(&w, &w.alice, input).await;
    assert!(done.head_branch_deleted);
    assert_eq!(tip(&w, "feature").await, None);
    assert_eq!(done.retargeted, vec![2]);
    let now = w.get(2).await;
    assert_eq!(now.base_branch, "main");
    assert_eq!(now.pull_state, PullState::Open);
    assert!(w.timeline(2).await.iter().any(|e| matches!(e,
        TimelineEvent::PullBaseChanged { from, to } if from == "feature" && to == "main")));
}

#[tokio::test]
async fn the_default_branch_cannot_be_deleted_by_a_merge() {
    let w = World::new().await;
    w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    // main into feature (the other way round), deleting main would delete the default branch.
    w.push("main", "m.txt", "m\n", "Main moves").await;
    let pull = w.open_pair("main", "feature").await;
    let mut input = merge_input(&w, pull.issue.number, MergeStyle::Merge);
    input.delete_branch = true;
    let before = tip(&w, "feature").await;
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, input).await,
        Err(Error::conflict(code_write::codes::DEFAULT_BRANCH))
    );
    assert_eq!(tip(&w, "feature").await, before);
}

/// Refuses what the switch says.
struct Gate {
    deny: AtomicBool,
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
        let deny = self.deny.load(Ordering::SeqCst) && request.reference == "refs/heads/main";
        Box::pin(async move { if deny { Err(Error::Forbidden) } else { Ok(()) } })
    }
}

#[tokio::test]
async fn the_protection_hook_is_asked_for_the_base_and_the_deleted_head() {
    use cove_store::{Store, StoreOptions};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(StoreOptions::in_dir(dir.path())).await.unwrap();
    let gate = Arc::new(Gate {
        deny: AtomicBool::new(true),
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
    gate.deny.store(false, Ordering::SeqCst);
    commit_to(
        &ctx,
        &actor,
        &repo_ref,
        "main",
        None,
        vec![put("a.txt", "a\n")],
        "Start",
    )
    .await;
    commit_to(
        &ctx,
        &actor,
        &repo_ref,
        "feature",
        Some("main"),
        vec![put("b.txt", "b\n")],
        "B",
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
    let input = MergePullRequest {
        pull: IssueRef::new(repo_ref.clone(), 1),
        style: Some(MergeStyle::Merge),
        title: None,
        message: None,
        delete_branch: true,
        expected_head: None,
        expected_base: None,
        override_protection: false,
    };
    gate.deny.store(true, Ordering::SeqCst);
    gate.seen.lock().unwrap().clear();
    assert_eq!(
        pulls::merge_pull_request(&ctx, &actor, input.clone()).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        gate.seen.lock().unwrap().clone(),
        vec![("refs/heads/main".to_owned(), RefChange::Update)]
    );
    let pull = pulls::get_pull_request(&ctx, &actor, IssueRef::new(repo_ref.clone(), 1))
        .await
        .unwrap();
    assert_eq!(pull.pull_state, PullState::Open, "nothing was written");

    gate.deny.store(false, Ordering::SeqCst);
    gate.seen.lock().unwrap().clear();
    pulls::merge_pull_request(&ctx, &actor, input).await.unwrap();
    assert_eq!(
        gate.seen.lock().unwrap().clone(),
        vec![
            ("refs/heads/main".to_owned(), RefChange::Update),
            ("refs/heads/feature".to_owned(), RefChange::Delete)
        ]
    );
}

// ---------------------------------------------------------------------------------------------------
// E11.5: close, reopen, auto-close

#[tokio::test]
async fn closing_and_reopening_follow_the_rules() {
    let w = diverged().await;
    w.open("feature").await;
    let pull = || IssueRef::new(w.repo.clone(), 1);

    // Only the author or a writer may close; a stranger may not.
    assert_eq!(
        pulls::close_pull_request(w.ctx(), &user(w.f.bob, false), pull()).await,
        Err(Error::Forbidden)
    );
    let closed = pulls::close_pull_request(w.ctx(), &w.alice, pull())
        .await
        .unwrap();
    assert_eq!(closed.pull_state, PullState::Closed);
    assert_eq!(closed.mergeability, pulls::Mergeability::Closed);
    // Closing again changes nothing.
    assert_eq!(
        pulls::close_pull_request(w.ctx(), &w.alice, pull())
            .await
            .unwrap()
            .pull_state,
        PullState::Closed
    );

    // Another open pull request with the same pair blocks the reopen.
    let second = w.open("feature").await;
    assert_eq!(second.issue.number, 2);
    assert_eq!(
        pulls::reopen_pull_request(w.ctx(), &w.alice, pull()).await,
        Err(Error::conflict(pulls::codes::PULL_REQUEST_EXISTS))
    );
    pulls::close_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 2))
        .await
        .unwrap();

    // The head moved while it was closed: reopening looks at it (a push entry).
    let moved = w.push("feature", "f3.txt", "three\n", "Add f3").await;
    let open = pulls::reopen_pull_request(w.ctx(), &w.alice, pull())
        .await
        .unwrap();
    assert_eq!(open.pull_state, PullState::Open);
    assert_eq!(open.head_commit, moved);
    assert!(
        w.timeline(1)
            .await
            .iter()
            .any(|e| matches!(e, TimelineEvent::PullPushed { .. }))
    );
    // Reopening an open one changes nothing.
    assert_eq!(
        pulls::reopen_pull_request(w.ctx(), &w.alice, pull())
            .await
            .unwrap()
            .pull_state,
        PullState::Open
    );

    // The head branch is gone.
    pulls::close_pull_request(w.ctx(), &w.alice, pull())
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
        pulls::reopen_pull_request(w.ctx(), &w.alice, pull()).await,
        Err(Error::conflict(pulls::codes::HEAD_DELETED))
    );
    // The branch is back, but the base is gone.
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("main"),
        vec![put("z.txt", "z\n")],
        "Z",
    )
    .await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "other",
        Some("main"),
        vec![put("o.txt", "o\n")],
        "O",
    )
    .await;
    pulls::update_pull_request(
        w.ctx(),
        &w.alice,
        pulls::UpdatePullRequest {
            pull: IssueRef::new(w.repo.clone(), 2),
            title: None,
            body: None,
            draft: None,
            base: None,
        },
    )
    .await
    .unwrap();
    let again = pulls::reopen_pull_request(w.ctx(), &w.alice, pull())
        .await
        .unwrap();
    assert_eq!(again.pull_state, PullState::Open);
    assert!(!again.head_deleted);
}

#[tokio::test]
async fn a_merged_pull_request_can_neither_be_closed_nor_reopened_and_a_head_in_the_base_is_refused() {
    let w = diverged().await;
    w.open("feature").await;
    merged(&w, &w.alice, merge_input(&w, 1, MergeStyle::Merge)).await;
    let pull = IssueRef::new(w.repo.clone(), 1);
    assert_eq!(
        pulls::close_pull_request(w.ctx(), &w.alice, pull.clone()).await,
        Err(Error::conflict(pulls::codes::MERGED))
    );
    assert_eq!(
        pulls::reopen_pull_request(w.ctx(), &w.alice, pull).await,
        Err(Error::conflict(pulls::codes::MERGED))
    );

    // A closed pull request whose head reached the base by another way: nothing is left to propose.
    let w = World::new().await;
    w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    w.open("feature").await;
    pulls::close_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
        .await
        .unwrap();
    manual_merge(&w, "feature", MergeStyle::Merge).await;
    assert_eq!(
        pulls::reopen_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1)).await,
        Err(Error::conflict(pulls::codes::HEAD_IN_BASE))
    );
}

/// Merges `head` into main behind the pull request service's back (like a `git merge` pushed to main) and
/// records it like a push. Returns the new tip.
async fn manual_merge(w: &World, head: &str, style: MergeStyle) -> String {
    let who = code_write::commit_identity(w.ctx(), &w.alice).await.unwrap();
    let done = w
        .ctx()
        .repos()
        .merge_branches(
            w.repo_id.get(),
            cove_git::write::MergeBranches {
                base_branch: "main".into(),
                head_branch: head.into(),
                head_ref: None,
                style: match style {
                    MergeStyle::Merge => cove_git::write::MergeStyle::Merge,
                    _ => cove_git::write::MergeStyle::FastForwardOnly,
                },
                expected_base: None,
                expected_head: None,
                message: "Merge by hand".into(),
                author: who.clone(),
                committer: who,
                delete_head: false,
            },
            cove_git::Deadline::after(std::time::Duration::from_secs(10)),
        )
        .await
        .unwrap();
    code_write::record_push(
        w.ctx(),
        &w.alice,
        w.repo_id,
        vec![cove_git::receive::RefUpdate {
            name: "refs/heads/main".into(),
            old: Some(done.old_base),
            new: Some(done.commit),
        }],
    )
    .await;
    done.commit.to_hex()
}

#[tokio::test]
async fn a_manual_merge_is_detected_after_a_push_to_the_base() {
    // A merge commit: the pull request names the merge commit.
    let w = diverged().await;
    w.open("feature").await;
    w.f.take_events();
    let merge_commit = manual_merge(&w, "feature", MergeStyle::Merge).await;
    let pull = w.get(1).await;
    assert_eq!(pull.pull_state, PullState::Merged);
    assert_eq!(pull.merge_commit.as_deref(), Some(merge_commit.as_str()));
    assert!(w.timeline(1).await.iter().any(|e| matches!(e,
        TimelineEvent::PullMerged { style, .. } if style == "manual")));
    assert!(
        w.f.take_events()
            .iter()
            .any(|e| matches!(&e.event, Event::PullRequestMerged(_)))
    );

    // A fast-forward: the commit is the head itself (the oldest one that contains it).
    let w = World::new().await;
    let feature = w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    w.push("feature", "f2.txt", "two\n", "Add f2").await;
    w.open("feature").await;
    manual_merge(&w, "feature", MergeStyle::FastForwardOnly).await;
    let pull = w.get(1).await;
    assert_eq!(pull.pull_state, PullState::Merged);
    let head = tip(&w, "feature").await.unwrap();
    assert_eq!(pull.merge_commit.as_deref(), Some(head.as_str()));
    assert_ne!(head, feature);

    // A closed pull request is not touched.
    let w = diverged().await;
    w.open("feature").await;
    pulls::close_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
        .await
        .unwrap();
    manual_merge(&w, "feature", MergeStyle::Merge).await;
    assert_eq!(w.get(1).await.pull_state, PullState::Closed);
}

#[tokio::test]
async fn a_merge_closes_the_issues_the_title_and_body_name_but_only_into_the_default_branch() {
    let w = World::new().await;
    let one = open_issue(&w, "Bug one").await;
    let two = open_issue(&w, "Bug two").await;
    let three = open_issue(&w, "Bug three").await;
    let keep = open_issue(&w, "Mentioned only").await;
    w.branch("feature", "f1.txt", "one\n", "Add f1").await;
    let pull = pulls::create_pull_request(
        w.ctx(),
        &w.alice,
        pulls::CreatePullRequest {
            repo: w.repo.clone(),
            head_repo: None,
            head: "feature".into(),
            base: None,
            title: Some(format!("Fixes #{one}")),
            body: Some(format!("Closes #{two} and resolves #{three}, see also #{keep}")),
            draft: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(pull.issue.number, 5);
    let done = merged(&w, &w.alice, merge_input(&w, 5, MergeStyle::Merge)).await;
    let mut closed = done.closed_issues.clone();
    closed.sort();
    assert_eq!(closed, vec![one, two, three]);
    for n in [one, two, three] {
        assert_eq!(issue_state(&w, n).await, IssueState::Closed);
    }
    assert_eq!(issue_state(&w, keep).await, IssueState::Open);

    // Into another branch nothing closes.
    let w = World::new().await;
    let one = open_issue(&w, "Bug one").await;
    w.branch("release", "r.txt", "r\n", "Release").await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("release"),
        vec![put("f.txt", "f\n")],
        "F",
    )
    .await;
    pulls::create_pull_request(
        w.ctx(),
        &w.alice,
        pulls::CreatePullRequest {
            repo: w.repo.clone(),
            head_repo: None,
            head: "feature".into(),
            base: Some("release".into()),
            title: None,
            body: Some(format!("Fixes #{one}")),
            draft: false,
        },
    )
    .await
    .unwrap();
    let done = merged(&w, &w.alice, merge_input(&w, 2, MergeStyle::Merge)).await;
    assert!(done.closed_issues.is_empty());
    assert_eq!(issue_state(&w, one).await, IssueState::Open);
}

#[tokio::test]
async fn the_commit_messages_of_a_squash_close_issues_and_the_mergers_permissions_decide() {
    let w = World::new().await;
    let one = open_issue(&w, "Bug one").await;
    let two = open_issue(&w, "Bug two").await;
    w.branch(
        "feature",
        "f1.txt",
        "one\n",
        &format!("Fix the thing\n\nFixes #{one}"),
    )
    .await;
    w.open("feature").await;
    let done = merged(&w, &w.alice, merge_input(&w, 3, MergeStyle::Squash)).await;
    assert_eq!(done.closed_issues, vec![one]);
    assert_eq!(issue_state(&w, one).await, IssueState::Closed);
    assert_eq!(issue_state(&w, two).await, IssueState::Open);

    // bob may merge (writer) and close issues of the repository.
    let w = World::new().await;
    let one = open_issue(&w, "Bug one").await;
    collaborate(&w.f, w.repo_id, w.f.bob, Role::Write).await;
    pulls::create_pull_request(
        w.ctx(),
        &w.alice,
        pulls::CreatePullRequest {
            repo: w.repo.clone(),
            head_repo: None,
            head: {
                w.branch("feature", "f1.txt", "one\n", "Add f1").await;
                "feature".into()
            },
            base: None,
            title: None,
            body: Some(format!("Fixes #{one}")),
            draft: false,
        },
    )
    .await
    .unwrap();
    let done = merged(&w, &user(w.f.bob, false), merge_input(&w, 2, MergeStyle::Merge)).await;
    assert_eq!(done.closed_issues, vec![one]);
}

// ---------------------------------------------------------------------------------------------------
// E11.34: merge message templates

#[tokio::test]
async fn a_template_on_the_default_branch_writes_the_merge_message() {
    let w = diverged().await;
    w.push(
        "main",
        ".gitea/default_merge_message/SQUASH_TEMPLATE.md",
        "${PullRequestTitle} ${PullRequestReference}\n\n${Description}\n\nFrom ${HeadRepoOwnerName}/${HeadRepoName}:${HeadBranch} into ${BaseRepoOwnerName}/${BaseRepoName}:${BaseBranch} by ${PullRequestPosterName}, index ${PullRequestIndex}.\n${ReviewedOn}\n${ReviewedBy}\n${Unknown}\n",
        "Add a squash template",
    )
    .await;
    w.push(
        "main",
        ".gitea/default_merge_message/MERGE_TEMPLATE.md",
        "Merged ${HeadBranch}\n\nPull request ${PullRequestIndex}\n",
        "Add a merge template",
    )
    .await;
    w.open("feature").await;
    let c = {
        merged(&w, &w.alice, merge_input(&w, 1, MergeStyle::Squash)).await;
        log(&w, "main", 1).await.remove(0)
    };
    let text = c.message.trim_end().to_owned();
    assert!(text.starts_with("Feature #1\n\n* Add f1\n* Add f2\n\n"), "{text}");
    assert!(
        text.contains("From alice/demo:feature into alice/demo:main by alice, index 1."),
        "{text}"
    );
    assert!(
        text.contains("Reviewed-on: ") && text.contains("/alice/demo/pulls/1"),
        "{text}"
    );
    assert!(text.ends_with("${Unknown}"), "unknown names stay: {text}");
    assert!(
        !text.contains("Co-authored-by"),
        "nothing is appended to a template: {text}"
    );

    // A given title or message still wins; the merge template applies to merge commits.
    w.branch("second", "s.txt", "s\n", "Second").await;
    w.open("second").await;
    let mut input = merge_input(&w, 2, MergeStyle::Merge);
    input.title = Some("My title".into());
    merged(&w, &w.alice, input).await;
    let c = log(&w, "main", 1).await.remove(0);
    assert_eq!(c.message.trim_end(), "My title\n\nPull request 2");
}
