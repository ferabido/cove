//! Closing keywords and reference events of pushed commits (E10.8): the keywords, the default branch against
//! other branches, cross-repository targets, permissions and idempotency. The commits are made with the
//! commit service; the push event is handled by the notification subscriber, which queues the job, and
//! the job is run here by hand.

use cove_store::ids::{RepoId, UserId};

use super::repos::{Fixture, user};
use super::repos_access::{collaborate, make_user};
use crate::actor::Actor;
use crate::code_write::{self, CommitFiles, CommitOutcome, CreateBranch, ExpectedFile, FileData, FileOp};
use crate::issues::{
    self, COMMIT_REFS_JOB, CommitAction, CreateIssue, IssueRef, IssueState, TimelineEvent,
    run_commit_refs_job,
};
use crate::jobs::{JobQuery, JobState};
use crate::notifications;
use crate::repos::{RepoRef, Role, Visibility};
use crate::{Ctx, PageRequest};

async fn open(f: &Fixture, actor: &Actor, repo: RepoId, title: &str) -> i64 {
    let input = CreateIssue {
        repo: repo.into(),
        title: title.to_owned(),
        body: String::new(),
    };
    issues::create_issue(f.ctx(), actor, input).await.unwrap().number
}

async fn state(f: &Fixture, repo: RepoId, number: i64) -> IssueState {
    issues::get_issue(f.ctx(), &Actor::System, IssueRef::new(repo, number))
        .await
        .unwrap()
        .state
}

/// Runs the queued jobs of the push handler; returns how many ran.
async fn run_queued(ctx: &Ctx) -> usize {
    let page = crate::jobs::list_jobs(
        ctx,
        &Actor::System,
        JobQuery {
            state: Some(JobState::Pending),
            name: Some(COMMIT_REFS_JOB.to_owned()),
        },
        PageRequest::first(),
    )
    .await
    .unwrap();
    let mut ran = 0;
    for job in page.items {
        run_commit_refs_job(ctx, &job.payload).await.unwrap();
        crate::jobs::delete_job(ctx, &Actor::System, job.id)
            .await
            .unwrap();
        ran += 1;
    }
    ran
}

/// Makes a commit, delivers its push event to the subscriber and runs the job. Returns the commit id.
async fn push(f: &Fixture, who: &Actor, repo: RepoId, branch: &str, create: bool, message: &str) -> String {
    f.take_events();
    let done = match code_write::commit_files(
        f.ctx(),
        who,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: branch.to_owned(),
            create_branch: create,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: format!("f{}.txt", message.len()),
                content: FileData::Text(message.to_owned()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: message.to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap()
    {
        CommitOutcome::Committed(done) => done,
        other => panic!("{other:?}"),
    };
    for envelope in f.take_events() {
        notifications::process(f.ctx(), &envelope).await.unwrap();
    }
    run_queued(f.ctx()).await;
    done.commit
}

/// The `commit_referenced` entries of an issue: `(repository, short commit, action)`.
async fn entries(
    f: &Fixture,
    viewer: &Actor,
    repo: RepoId,
    number: i64,
) -> Vec<(String, String, CommitAction)> {
    issues::list_timeline(f.ctx(), viewer, IssueRef::new(repo, number), PageRequest::first())
        .await
        .unwrap()
        .items
        .into_iter()
        .filter_map(|entry| match entry.event {
            TimelineEvent::CommitReferenced {
                owner,
                repository,
                commit,
                action,
                ..
            } => Some((format!("{owner}/{repository}"), commit[..7].to_owned(), action)),
            _ => None,
        })
        .collect()
}

/// A repository with a first commit on `main`, written by Alice.
async fn demo(f: &Fixture, name: &str) -> RepoId {
    let repo = f.create(f.alice, name, Visibility::Public).await;
    push(f, &user(f.alice, false), repo.id, "main", true, "start").await;
    repo.id
}

#[tokio::test]
async fn every_closing_keyword_closes_on_the_default_branch() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = demo(&f, "demo").await;
    for word in [
        "close", "Closes", "CLOSED", "fix", "Fixes", "fixed", "resolve", "resolves", "Resolved",
    ] {
        let n = open(&f, &alice, repo, word).await;
        assert_eq!(state(&f, repo, n).await, IssueState::Open);
        let sha = push(&f, &alice, repo, "main", false, &format!("Work\n\n{word} #{n}")).await;
        assert_eq!(state(&f, repo, n).await, IssueState::Closed, "{word}");
        assert_eq!(
            entries(&f, &alice, repo, n).await,
            vec![("alice/demo".to_owned(), sha[..7].to_owned(), CommitAction::Close)]
        );
    }
}

#[tokio::test]
async fn reopen_keywords_reopen_and_a_plain_mention_changes_nothing() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = demo(&f, "demo").await;
    for word in ["reopen", "Reopens", "REOPENED"] {
        let n = open(&f, &alice, repo, word).await;
        issues::close_issue(
            f.ctx(),
            &alice,
            IssueRef::new(repo, n),
            issues::StateReason::Completed,
        )
        .await
        .unwrap();
        push(&f, &alice, repo, "main", false, &format!("again\n{word} #{n}")).await;
        assert_eq!(state(&f, repo, n).await, IssueState::Open, "{word}");
    }
    let n = open(&f, &alice, repo, "plain").await;
    push(&f, &alice, repo, "main", false, &format!("see #{n} for context")).await;
    assert_eq!(state(&f, repo, n).await, IssueState::Open);
    let found = entries(&f, &alice, repo, n).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].2, CommitAction::Reference);
}

#[tokio::test]
async fn another_branch_only_adds_a_reference() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = demo(&f, "demo").await;
    let n = open(&f, &alice, repo, "bug").await;
    code_write::create_branch(
        f.ctx(),
        &alice,
        CreateBranch {
            repo: RepoRef::Id(repo),
            name: "feature".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    let sha = push(&f, &alice, repo, "feature", false, &format!("fixes #{n}")).await;
    assert_eq!(state(&f, repo, n).await, IssueState::Open);
    assert_eq!(
        entries(&f, &alice, repo, n).await,
        vec![(
            "alice/demo".to_owned(),
            sha[..7].to_owned(),
            CommitAction::Reference
        )]
    );
}

#[tokio::test]
async fn a_commit_reaching_the_default_branch_later_closes_and_nothing_repeats() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = demo(&f, "demo").await;
    let n = open(&f, &alice, repo, "bug").await;
    let base = crate::code::list_branches(
        f.ctx(),
        &alice,
        crate::code::ListBranches {
            repo: RepoRef::Id(repo),
            query: None,
            divergence: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap()
    .items[0]
        .commit
        .clone();
    code_write::create_branch(
        f.ctx(),
        &alice,
        CreateBranch {
            repo: RepoRef::Id(repo),
            name: "feature".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    let sha = push(&f, &alice, repo, "feature", false, &format!("fixes #{n}")).await;
    // The same commit on a second branch: nothing new.
    code_write::create_branch(
        f.ctx(),
        &alice,
        CreateBranch {
            repo: RepoRef::Id(repo),
            name: "copy".into(),
            start: Some("feature".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(entries(&f, &alice, repo, n).await.len(), 1);

    // The feature reaches the default branch (a fast-forward of main): now the keyword acts.
    let merge = serde_json::json!({
        "repository": repo.get(),
        "user": f.alice.get(),
        "refs": [{"name": "refs/heads/main", "old": base, "new": sha}],
    })
    .to_string();
    run_commit_refs_job(f.ctx(), &merge).await.unwrap();
    assert_eq!(state(&f, repo, n).await, IssueState::Closed);
    assert_eq!(
        entries(&f, &alice, repo, n).await,
        vec![("alice/demo".to_owned(), sha[..7].to_owned(), CommitAction::Close)]
    );

    // Pushed again, and the issue reopened by hand: the commit is done and does not close it again.
    issues::reopen_issue(f.ctx(), &alice, IssueRef::new(repo, n))
        .await
        .unwrap();
    run_commit_refs_job(f.ctx(), &merge).await.unwrap();
    run_commit_refs_job(f.ctx(), &merge).await.unwrap();
    assert_eq!(state(&f, repo, n).await, IssueState::Open);
    assert_eq!(entries(&f, &alice, repo, n).await.len(), 1);
}

#[tokio::test]
async fn cross_repository_references_need_the_right_to_act_there() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let tracker = f.create(f.alice, "tracker", Visibility::Public).await.id;
    let n = open(&f, &alice, tracker, "bug").await;
    let m = open(&f, &alice, tracker, "other bug").await;
    let code = f.create(f.bob, "code", Visibility::Public).await.id;
    push(&f, &bob, code, "main", true, "start").await;

    // Bob may read but not close Alice's issues: the reference is made, the closing is skipped.
    push(&f, &bob, code, "main", false, &format!("Fixes alice/tracker#{n}")).await;
    assert_eq!(state(&f, tracker, n).await, IssueState::Open);
    let found = entries(&f, &alice, tracker, n).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, "bob/code");
    assert_eq!(found[0].2, CommitAction::Reference);

    // With write access there the keyword closes it, across repositories.
    collaborate(&f, tracker, f.bob, Role::Write).await;
    push(
        &f,
        &bob,
        code,
        "main",
        false,
        &format!("Resolves alice/tracker#{m}"),
    )
    .await;
    assert_eq!(state(&f, tracker, m).await, IssueState::Closed);
    assert_eq!(entries(&f, &alice, tracker, m).await[0].2, CommitAction::Close);
}

#[tokio::test]
async fn the_author_may_close_their_own_issue_and_a_stranger_may_not() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = demo(&f, "demo").await;
    collaborate(&f, repo, f.bob, Role::Write).await;
    let carol_id: UserId = make_user(&f, "carol").await;
    let carol = user(carol_id, false);
    let theirs = open(&f, &carol, repo, "carol's").await;
    // Bob writes: he may close Carol's issue.
    push(&f, &bob, repo, "main", false, &format!("closes #{theirs}")).await;
    assert_eq!(state(&f, repo, theirs).await, IssueState::Closed);

    // A commit written by Alice names an issue of a private repository she cannot read: nothing happens.
    let secret = f.create(f.bob, "secret", Visibility::Private).await.id;
    let hidden = open(&f, &bob, secret, "hidden").await;
    push(
        &f,
        &alice,
        repo,
        "main",
        false,
        &format!("fixes bob/secret#{hidden}"),
    )
    .await;
    assert_eq!(state(&f, secret, hidden).await, IssueState::Open);
    assert_eq!(entries(&f, &bob, secret, hidden).await, vec![]);
}

#[tokio::test]
async fn references_are_visible_only_to_those_who_may_read_the_code() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let private = f.create(f.alice, "private-code", Visibility::Private).await.id;
    push(&f, &alice, private, "main", true, "start").await;
    let tracker = f.create(f.alice, "tracker", Visibility::Public).await.id;
    let n = open(&f, &alice, tracker, "bug").await;
    push(
        &f,
        &alice,
        private,
        "main",
        false,
        &format!("see alice/tracker#{n}"),
    )
    .await;
    assert_eq!(entries(&f, &alice, tracker, n).await.len(), 1);
    assert_eq!(entries(&f, &user(f.bob, false), tracker, n).await, vec![]);
    assert_eq!(entries(&f, &Actor::Anonymous, tracker, n).await, vec![]);
}

#[tokio::test]
async fn missing_targets_are_skipped_without_failing_the_job() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = demo(&f, "demo").await;
    // A number that does not exist, a repository that does not exist: skipped without a failure.
    push(
        &f,
        &alice,
        repo,
        "main",
        false,
        "fixes #999 and fixes nobody/nothing#1",
    )
    .await;
}

#[tokio::test]
async fn a_push_queues_one_job_and_a_push_without_branches_none() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = demo(&f, "demo").await;
    f.take_events();
    let sha = match code_write::commit_files(
        f.ctx(),
        &alice,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".into(),
            create_branch: false,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "x.txt".into(),
                content: FileData::Text("x".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "no mention".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap()
    {
        CommitOutcome::Committed(done) => done.commit,
        other => panic!("{other:?}"),
    };
    let events = f.take_events();
    for envelope in events.iter().chain(events.iter()) {
        notifications::process(f.ctx(), envelope).await.unwrap();
    }
    // Delivered twice: the job is unique.
    assert_eq!(run_queued(f.ctx()).await, 1, "{sha}");
}
