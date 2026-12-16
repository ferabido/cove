//! Pull requests (E11.1 to E11.3, E11.6): the model, tracking by pushes, creation and updates, the
//! mergeability check, the queries.

use super::repos::{Fixture, token, user};
use crate::actor::Actor;
use crate::code_write::{
    self, CommitFiles, CommitOutcome, CreateBranch, DeleteBranch, ExpectedFile, FileData, FileOp,
};
use crate::events::Event;
use crate::issues::{self, IssueRef, TimelineEvent};
use crate::pulls::{self, PullState};
use crate::repos::{RepoRef, Visibility};
use crate::{Ctx, Error, PageRequest};

pub(super) fn put(path: &str, text: &str) -> FileOp {
    FileOp::Write {
        path: path.into(),
        content: FileData::Text(text.into()),
        mode: None,
        expect: ExpectedFile::Any,
    }
}

/// Commits `files` to `branch` (creating it from `start` when `start` is given) and returns the commit.
pub(super) async fn commit_to(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    branch: &str,
    start: Option<&str>,
    files: Vec<FileOp>,
    message: &str,
) -> String {
    let input = CommitFiles {
        repo: repo.clone(),
        branch: branch.into(),
        create_branch: start.is_some(),
        start: start.map(str::to_owned),
        expected_tip: None,
        files,
        message: message.into(),
        signoff: false,
        allow_empty: false,
    };
    match code_write::commit_files(ctx, actor, input).await.unwrap() {
        CommitOutcome::Committed(done) => done.commit,
        other => panic!("{other:?}"),
    }
}

pub(super) struct World {
    pub f: Fixture,
    pub repo: RepoRef,
    pub repo_id: crate::RepoId,
    pub alice: Actor,
    pub main: String,
}

impl World {
    /// alice/demo with a first commit on `main`.
    pub(super) async fn new() -> Self {
        let f = Fixture::new().await;
        let alice = user(f.alice, false);
        let repo = f.create(f.alice, "demo", Visibility::Public).await;
        let repo_ref = RepoRef::Id(repo.id);
        let main = commit_to(
            f.ctx(),
            &alice,
            &repo_ref,
            "main",
            None,
            vec![put("README.md", "# demo\n"), put("a.txt", "one\ntwo\nthree\n")],
            "Start",
        )
        .await;
        Self {
            f,
            repo: repo_ref,
            repo_id: repo.id,
            alice,
            main,
        }
    }

    pub(super) fn ctx(&self) -> &Ctx {
        self.f.ctx()
    }

    pub(super) async fn branch(&self, name: &str, file: &str, text: &str, message: &str) -> String {
        commit_to(
            self.ctx(),
            &self.alice,
            &self.repo,
            name,
            Some("main"),
            vec![put(file, text)],
            message,
        )
        .await
    }

    pub(super) async fn push(&self, branch: &str, file: &str, text: &str, message: &str) -> String {
        commit_to(
            self.ctx(),
            &self.alice,
            &self.repo,
            branch,
            None,
            vec![put(file, text)],
            message,
        )
        .await
    }

    pub(super) async fn open(&self, head: &str) -> pulls::PullRequest {
        pulls::create_pull_request(
            self.ctx(),
            &self.alice,
            pulls::CreatePullRequest {
                repo: self.repo.clone(),
                head_repo: None,
                head: head.into(),
                base: None,
                title: None,
                body: None,
                draft: false,
            },
        )
        .await
        .unwrap()
    }

    pub(super) async fn open_pair(&self, head: &str, base: &str) -> pulls::PullRequest {
        pulls::create_pull_request(
            self.ctx(),
            &self.alice,
            pulls::CreatePullRequest {
                repo: self.repo.clone(),
                head_repo: None,
                head: head.into(),
                base: Some(base.into()),
                title: None,
                body: None,
                draft: false,
            },
        )
        .await
        .unwrap()
    }

    pub(super) async fn get(&self, number: i64) -> pulls::PullRequest {
        pulls::get_pull_request(self.ctx(), &self.alice, IssueRef::new(self.repo.clone(), number))
            .await
            .unwrap()
    }

    pub(super) async fn pull_ref(&self, number: i64) -> Option<String> {
        self.ctx()
            .repos()
            .resolve_revision(
                self.repo_id.get(),
                &format!("refs/pull/{number}/head"),
                cove_git::Deadline::after(std::time::Duration::from_secs(10)),
            )
            .await
            .ok()
            .map(|r| r.commit.to_hex())
    }

    pub(super) async fn timeline(&self, number: i64) -> Vec<TimelineEvent> {
        issues::list_timeline(
            self.ctx(),
            &self.alice,
            IssueRef::new(self.repo.clone(), number),
            PageRequest::first(),
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|e| e.event)
        .collect()
    }
}

// ---------------------------------------------------------------------------------------------------
// E11.1: the model

#[tokio::test]
async fn a_pull_request_is_an_issue_with_branches_a_reference_and_the_numbers_of_the_repository() {
    let w = World::new().await;
    let feature = w.branch("feature", "b.txt", "b\n", "Add b").await;
    let issue = issues::create_issue(
        w.ctx(),
        &w.alice,
        issues::CreateIssue {
            repo: w.repo.clone(),
            title: "An issue".into(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(issue.number, 1);
    w.f.take_events();

    let pull = w.open("feature").await;
    assert_eq!(pull.issue.number, 2, "numbers are shared with the issues");
    assert_eq!(pull.issue.kind, issues::IssueKind::PullRequest);
    assert_eq!(pull.pull_state, PullState::Open);
    assert!(!pull.draft);
    assert_eq!(
        (pull.head_branch.as_str(), pull.base_branch.as_str()),
        ("feature", "main")
    );
    assert_eq!(pull.head_commit, feature);
    assert_eq!(pull.base_commit, w.main);
    assert_eq!(pull.merge_base.as_deref(), Some(w.main.as_str()));
    assert!(!pull.head_deleted);
    assert_eq!(pull.mergeability, pulls::Mergeability::Checking);
    assert_eq!(w.pull_ref(2).await.as_deref(), Some(feature.as_str()));
    // The common issue functions work on it, and it is opened like an issue (notifications).
    let same = issues::get_issue(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 2))
        .await
        .unwrap();
    assert_eq!(same.title, "Add b");
    assert!(
        w.f.take_events()
            .iter()
            .any(|e| matches!(&e.event, Event::IssueOpened(c) if c.number == 2))
    );
    // An issue is no pull request, and the other way round.
    let not_pull = pulls::get_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1)).await;
    assert_eq!(not_pull, Err(Error::NotFound));
}

#[tokio::test]
async fn the_reference_follows_pushes_to_the_head_branch_and_the_timeline_records_them() {
    let w = World::new().await;
    w.branch("feature", "b.txt", "b\n", "Add b").await;
    let pull = w.open("feature").await;
    let first = pull.head_commit.clone();
    w.f.take_events();

    let second = w.push("feature", "c.txt", "c\n", "Add c").await;
    assert_eq!(w.pull_ref(1).await.as_deref(), Some(second.as_str()));
    let now = w.get(1).await;
    assert_eq!(now.head_commit, second);
    assert_eq!(now.merge_base.as_deref(), Some(w.main.as_str()));
    assert_eq!(
        w.timeline(1).await,
        vec![TimelineEvent::PullPushed {
            from: first.clone(),
            to: second.clone(),
            commits: 1
        }]
    );
    let moved: Vec<_> =
        w.f.take_events()
            .into_iter()
            .filter_map(|e| match e.event {
                Event::PullRequestHeadMoved(m) => Some(m),
                _ => None,
            })
            .collect();
    assert_eq!(moved.len(), 1);
    assert_eq!(
        (moved[0].old_head.as_str(), moved[0].new_head.as_str()),
        (first.as_str(), second.as_str())
    );
    assert!(!moved[0].force_pushed);

    // A push to an unrelated branch changes nothing.
    w.branch("other", "o.txt", "o\n", "Other").await;
    assert_eq!(w.timeline(1).await.len(), 1);

    // The base moving is tracked too, without a timeline entry.
    let main2 = w.push("main", "m.txt", "m\n", "Main moves").await;
    let now = w.get(1).await;
    assert_eq!(now.base_commit, main2);
    assert_eq!(now.merge_base.as_deref(), Some(w.main.as_str()));
    assert_eq!(w.timeline(1).await.len(), 1);
}

#[tokio::test]
async fn the_pull_request_survives_the_deletion_and_re_creation_of_its_head_branch() {
    let w = World::new().await;
    let feature = w.branch("feature", "b.txt", "b\n", "Add b").await;
    let pull = w.open("feature").await;
    assert_eq!(pull.head_commit, feature);

    code_write::delete_branch(
        w.ctx(),
        &w.alice,
        DeleteBranch {
            repo: w.repo.clone(),
            name: "feature".into(),
            expected_tip: None,
        },
    )
    .await
    .unwrap();
    let gone = w.get(1).await;
    assert!(gone.head_deleted);
    assert_eq!(gone.head_commit, feature, "the last head is kept");
    assert_eq!(gone.mergeability, pulls::Mergeability::Unavailable);
    assert_eq!(gone.pull_state, PullState::Open);
    assert_eq!(
        w.pull_ref(1).await.as_deref(),
        Some(feature.as_str()),
        "the reference stays"
    );

    // The branch is made again somewhere else: tracking resumes.
    let again = commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("main"),
        vec![put("z.txt", "z\n")],
        "A new start",
    )
    .await;
    let back = w.get(1).await;
    assert!(!back.head_deleted);
    assert_eq!(back.head_commit, again);
    assert_eq!(w.pull_ref(1).await.as_deref(), Some(again.as_str()));
    let timeline = w.timeline(1).await;
    assert_eq!(
        timeline[0],
        TimelineEvent::PullHeadDeleted {
            branch: "feature".into()
        }
    );
    assert_eq!(
        timeline[1],
        TimelineEvent::PullHeadRestored {
            branch: "feature".into()
        }
    );
    assert!(
        matches!(timeline[2], TimelineEvent::PullForcePushed { .. }),
        "{timeline:?}"
    );
}

#[tokio::test]
async fn the_unit_has_a_switch_and_off_means_it_does_not_exist() {
    let w = World::new().await;
    w.branch("feature", "b.txt", "b\n", "Add b").await;
    w.open("feature").await;
    let bob = user(w.f.bob, false);
    assert!(
        pulls::pull_requests_enabled(w.ctx(), &bob, w.repo.clone())
            .await
            .unwrap()
    );
    assert_eq!(
        pulls::set_pull_requests_enabled(w.ctx(), &bob, w.repo.clone(), false).await,
        Err(Error::Forbidden)
    );
    w.f.take_events();
    pulls::set_pull_requests_enabled(w.ctx(), &w.alice, w.repo.clone(), false)
        .await
        .unwrap();
    assert!(
        w.f.take_events().iter().any(
            |e| matches!(&e.event, Event::RepositoryUpdated(u) if u.changed == ["pull_requests_enabled"])
        )
    );
    assert!(
        !pulls::pull_requests_enabled(w.ctx(), &bob, w.repo.clone())
            .await
            .unwrap()
    );
    for actor in [&w.alice, &bob, &Actor::System] {
        assert_eq!(
            pulls::get_pull_request(w.ctx(), actor, IssueRef::new(w.repo.clone(), 1)).await,
            Err(Error::NotFound)
        );
    }
    // Issues still work, pushes do not track.
    issues::create_issue(
        w.ctx(),
        &w.alice,
        issues::CreateIssue {
            repo: w.repo.clone(),
            title: "x".into(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    let before = w.pull_ref(1).await;
    w.push("feature", "c.txt", "c\n", "More").await;
    assert_eq!(w.pull_ref(1).await, before, "the reference was not moved");
    pulls::set_pull_requests_enabled(w.ctx(), &w.alice, w.repo.clone(), true)
        .await
        .unwrap();
    // What was missed while the unit was off is repaired by looking again.
    assert!(
        pulls::sync_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
            .await
            .unwrap()
    );
    assert!(w.get(1).await.head_commit != before.clone().unwrap());
    assert!(w.pull_ref(1).await != before);
}

#[tokio::test]
async fn creating_checks_access_and_the_branches() {
    let w = World::new().await;
    w.branch("feature", "b.txt", "b\n", "Add b").await;
    let bob = user(w.f.bob, false);
    let make = |actor: Actor, head: &str, base: Option<&str>| {
        let (repo, head, base) = (w.repo.clone(), head.to_owned(), base.map(str::to_owned));
        let ctx = w.ctx().clone();
        async move {
            pulls::create_pull_request(
                &ctx,
                &actor,
                pulls::CreatePullRequest {
                    repo,
                    head_repo: None,
                    head,
                    base,
                    title: None,
                    body: None,
                    draft: false,
                },
            )
            .await
        }
    };
    assert_eq!(
        make(Actor::Anonymous, "feature", None).await.err(),
        Some(Error::Unauthenticated)
    );
    assert_eq!(
        make(Actor::System, "feature", None).await.err(),
        Some(Error::Forbidden)
    );
    let ro = token(w.f.alice, false, "read:repository", None, false);
    assert_eq!(make(ro, "feature", None).await.err(), Some(Error::Forbidden));
    // A reader of a public repository takes part (Gitea's rule).
    assert!(make(bob.clone(), "feature", None).await.is_ok());
    // Same two branches again.
    assert_eq!(
        make(w.alice.clone(), "feature", None).await.err(),
        Some(Error::conflict(pulls::codes::PULL_REQUEST_EXISTS))
    );
    assert_eq!(
        make(w.alice.clone(), "main", Some("main")).await.err(),
        Some(Error::invalid("head", pulls::codes::SAME_BRANCH))
    );
    assert_eq!(
        make(w.alice.clone(), "nope", None).await.err(),
        Some(Error::invalid("head", crate::codes::UNKNOWN))
    );
    assert_eq!(
        make(w.alice.clone(), "feature", Some("nope")).await.err(),
        Some(Error::invalid("base", crate::codes::UNKNOWN))
    );
    assert_eq!(
        make(w.alice.clone(), "bad name", None).await.err(),
        Some(Error::invalid("head", crate::codes::INVALID))
    );
    // Nothing to merge: a branch equal to main.
    code_write::create_branch(
        w.ctx(),
        &w.alice,
        CreateBranch {
            repo: w.repo.clone(),
            name: "same".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        make(w.alice.clone(), "same", None).await.err(),
        Some(Error::conflict(pulls::codes::NO_CHANGES))
    );
}

// ---------------------------------------------------------------------------------------------------
// E11.2: create and update

#[tokio::test]
async fn title_and_body_come_from_the_commits() {
    let w = World::new().await;
    // One commit: its subject and the rest of its message.
    w.branch(
        "one",
        "b.txt",
        "b\n",
        "Fix the thing\n\nIt was broken because of x.\nNow it is not.",
    )
    .await;
    let one = w.open("one").await;
    assert_eq!(one.issue.title, "Fix the thing");
    assert_eq!(one.issue.body, "It was broken because of x.\nNow it is not.");

    // Several: the branch name and the list of subjects, oldest first.
    w.branch("add-more_things", "c.txt", "c\n", "First step").await;
    w.push("add-more_things", "d.txt", "d\n", "Second step\n\nwith a body")
        .await;
    let suggestion = pulls::suggest_pull_request(
        w.ctx(),
        &w.alice,
        pulls::SuggestPullRequest {
            repo: w.repo.clone(),
            head_repo: None,
            head: "add-more_things".into(),
            base: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(suggestion.title, "Add more things");
    assert_eq!(suggestion.body, "- First step\n- Second step");
    assert_eq!((suggestion.commits, suggestion.more_commits), (2, false));
    assert_eq!(suggestion.existing, None);
    let many = w.open("add-more_things").await;
    assert_eq!(many.issue.title, "Add more things");
    assert_eq!(many.issue.body, "- First step\n- Second step");

    // Given values win, an empty body is a body.
    w.branch("given", "e.txt", "e\n", "Subject\n\nBody").await;
    let given = pulls::create_pull_request(
        w.ctx(),
        &w.alice,
        pulls::CreatePullRequest {
            repo: w.repo.clone(),
            head_repo: None,
            head: "given".into(),
            base: Some("main".into()),
            title: Some("  My title ".into()),
            body: Some(String::new()),
            draft: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (given.issue.title.as_str(), given.issue.body.as_str()),
        ("My title", "")
    );
    assert!(given.draft);
    // The suggestion reports an existing pull request.
    let again = pulls::suggest_pull_request(
        w.ctx(),
        &w.alice,
        pulls::SuggestPullRequest {
            repo: w.repo.clone(),
            head_repo: None,
            head: "given".into(),
            base: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(again.existing, Some(given.issue.number));
}

#[tokio::test]
async fn a_pull_request_can_be_edited_and_retargeted() {
    let w = World::new().await;
    w.branch("feature", "b.txt", "b\n", "Add b").await;
    let develop = w.branch("develop", "dev.txt", "d\n", "Develop").await;
    let pull = w.open("feature").await;
    let number = pull.issue.number;
    let bob = user(w.f.bob, false);
    let edit = |title: Option<&str>, body: Option<&str>, draft: Option<bool>, base: Option<&str>| {
        pulls::UpdatePullRequest {
            pull: IssueRef::new(w.repo.clone(), number),
            title: title.map(str::to_owned),
            body: body.map(str::to_owned),
            draft,
            base: base.map(str::to_owned),
        }
    };
    // Others than the author and writers may not.
    assert_eq!(
        pulls::update_pull_request(w.ctx(), &bob, edit(Some("x"), None, None, None)).await,
        Err(Error::Forbidden)
    );
    let edited = pulls::update_pull_request(
        w.ctx(),
        &w.alice,
        edit(Some("New title"), Some("New body"), Some(true), None),
    )
    .await
    .unwrap();
    assert_eq!(
        (edited.issue.title.as_str(), edited.issue.body.as_str()),
        ("New title", "New body")
    );
    assert!(edited.draft);
    // The same values again change nothing.
    w.f.take_events();
    pulls::update_pull_request(w.ctx(), &w.alice, edit(Some("New title"), None, Some(true), None))
        .await
        .unwrap();
    assert!(w.f.take_events().is_empty());
    pulls::update_pull_request(w.ctx(), &w.alice, edit(None, None, Some(false), None))
        .await
        .unwrap();

    // Another base: tracked again, with the merge base of the pair.
    let retargeted = pulls::update_pull_request(w.ctx(), &w.alice, edit(None, None, None, Some("develop")))
        .await
        .unwrap();
    assert_eq!(retargeted.base_branch, "develop");
    assert_eq!(retargeted.base_commit, develop);
    assert_eq!(retargeted.merge_base.as_deref(), Some(w.main.as_str()));
    assert_eq!(retargeted.mergeability, pulls::Mergeability::Checking);
    let timeline = w.timeline(number).await;
    assert!(timeline.contains(&TimelineEvent::PullBaseChanged {
        from: "main".into(),
        to: "develop".into()
    }));
    assert!(timeline.contains(&TimelineEvent::PullConvertedToDraft));
    assert!(timeline.contains(&TimelineEvent::PullReadyForReview));
    // It follows the new base from now on.
    let develop2 = w.push("develop", "dev2.txt", "d2\n", "Develop 2").await;
    assert_eq!(w.get(number).await.base_commit, develop2);

    // Refused: the head as base, an unknown branch, a pair that is taken.
    assert_eq!(
        pulls::update_pull_request(w.ctx(), &w.alice, edit(None, None, None, Some("feature"))).await,
        Err(Error::invalid("base", pulls::codes::SAME_BRANCH))
    );
    assert_eq!(
        pulls::update_pull_request(w.ctx(), &w.alice, edit(None, None, None, Some("nope"))).await,
        Err(Error::invalid("base", crate::codes::UNKNOWN))
    );
    let other = w.open_pair("feature", "main").await;
    assert_eq!(other.issue.number, number + 1);
    assert_eq!(
        pulls::update_pull_request(w.ctx(), &w.alice, edit(None, None, None, Some("main"))).await,
        Err(Error::conflict(pulls::codes::PULL_REQUEST_EXISTS))
    );
    // A closed pull request keeps its flag and base.
    issues::close_issue(
        w.ctx(),
        &w.alice,
        IssueRef::new(w.repo.clone(), number),
        issues::StateReason::NotPlanned,
    )
    .await
    .unwrap();
    assert_eq!(
        pulls::update_pull_request(w.ctx(), &w.alice, edit(None, None, Some(true), None)).await,
        Err(Error::conflict(pulls::codes::NOT_OPEN))
    );
    assert_eq!(w.get(number).await.pull_state, PullState::Closed);
}

// ---------------------------------------------------------------------------------------------------
// E11.3: mergeability

impl World {
    /// Runs the mergeability job of the current pair of the pull request, as a worker would.
    pub(super) async fn check(&self, number: i64) -> pulls::Mergeability {
        let p = self.get(number).await;
        let payload = format!(
            r#"{{"repo":{},"base":"{}","head":"{}"}}"#,
            self.repo_id.get(),
            p.base_commit,
            p.head_commit
        );
        pulls::mergeability::run_job(self.ctx(), &payload).await.unwrap();
        self.get(number).await.mergeability
    }

    async fn pending_jobs(&self) -> u64 {
        crate::jobs::job_counts(self.ctx(), &Actor::System)
            .await
            .unwrap()
            .iter()
            .filter(|c| c.name == pulls::mergeability::JOB)
            .map(|c| c.count)
            .sum()
    }
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn mergeability_is_computed_by_a_job_per_pair_of_tips() {
    let w = World::new().await;
    w.branch("feature", "b.txt", "b\n", "Add b").await;
    let pull = w.open("feature").await;
    // Opening queued the job; until it ran the answer is "checking".
    assert_eq!(pull.mergeability, pulls::Mergeability::Checking);
    assert_eq!(w.pending_jobs().await, 1);

    let repo_dir = cove_git::repo_path(w.f.storage().repos_dir(), w.repo_id.get());
    let before = (names(&repo_dir), names(w.f.storage().repos_dir()));
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);
    // Computing it again finds the cached result.
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);
    // No work tree, no index, no temporary clone: the layout of the data is as it was.
    assert_eq!((names(&repo_dir), names(w.f.storage().repos_dir())), before);
    assert!(!repo_dir.join("index").exists());

    // The base moves: a new pair, "checking" again (a new job), then clean again.
    w.push("main", "m.txt", "m\n", "Main moves").await;
    assert_eq!(w.get(1).await.mergeability, pulls::Mergeability::Checking);
    assert!(w.pending_jobs().await >= 1);
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);

    // The head moves: another pair.
    w.push("feature", "c.txt", "c\n", "More").await;
    assert_eq!(w.get(1).await.mergeability, pulls::Mergeability::Checking);
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);
    // A closed pull request computes nothing.
    issues::close_issue(
        w.ctx(),
        &w.alice,
        IssueRef::new(w.repo.clone(), 1),
        issues::StateReason::Completed,
    )
    .await
    .unwrap();
    assert_eq!(w.get(1).await.mergeability, pulls::Mergeability::Closed);
}

#[tokio::test]
async fn conflicts_are_listed_by_file() {
    let w = World::new().await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("main"),
        vec![put("a.txt", "one\nFEATURE\nthree\n"), put("z.txt", "feature z\n")],
        "Feature edits",
    )
    .await;
    w.open("feature").await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "main",
        None,
        vec![put("a.txt", "one\nMAIN\nthree\n"), put("z.txt", "main z\n")],
        "Main edits",
    )
    .await;
    assert_eq!(
        w.check(1).await,
        pulls::Mergeability::Conflict {
            files: vec!["a.txt".into(), "z.txt".into()],
            total: 2
        }
    );
    // The head resolves the conflict by taking the base's text: clean again, for the new pair.
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        None,
        vec![put("a.txt", "one\nMAIN\nthree\n"), put("z.txt", "main z\n")],
        "Resolve",
    )
    .await;
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);
}

#[tokio::test]
async fn a_head_reachable_from_the_base_is_already_merged() {
    // Since E11.5 the tracking marks such a pull request merged (a manual merge); the mergeability state
    // `already_merged` is what the job computes for a pair that is looked at directly.
    let w = World::new().await;
    code_write::create_branch(
        w.ctx(),
        &w.alice,
        CreateBranch {
            repo: w.repo.clone(),
            name: "release".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    w.branch("feature", "b.txt", "b\n", "Add b").await;
    w.open_pair("feature", "release").await;
    assert_eq!(w.check(1).await, pulls::Mergeability::Mergeable);
    // `release` takes over the feature's commits (delete and create it there).
    code_write::delete_branch(
        w.ctx(),
        &w.alice,
        DeleteBranch {
            repo: w.repo.clone(),
            name: "release".into(),
            expected_tip: None,
        },
    )
    .await
    .unwrap();
    code_write::create_branch(
        w.ctx(),
        &w.alice,
        CreateBranch {
            repo: w.repo.clone(),
            name: "release".into(),
            start: Some("feature".into()),
        },
    )
    .await
    .unwrap();
    let now = w.get(1).await;
    assert_eq!(now.base_commit, now.head_commit);
    assert_eq!(now.pull_state, PullState::Merged);
    assert_eq!(now.merge_commit.as_deref(), Some(now.head_commit.as_str()));
    let (base, head) = (now.base_commit.clone(), now.head_commit.clone());
    let computed = pulls::mergeability::compute(w.ctx(), w.repo_id, &base, &head)
        .await
        .unwrap();
    assert_eq!(computed, pulls::Mergeability::AlreadyMerged);
}

// ---------------------------------------------------------------------------------------------------
// E11.6: queries

fn paths(diff: &crate::code::Diff) -> Vec<&str> {
    diff.files.items.iter().map(|f| f.path.as_str()).collect()
}

#[tokio::test]
async fn lists_filter_by_state_draft_head_and_base_inside_the_query_budget() {
    let w = World::new().await;
    w.branch("open-one", "o1.txt", "1\n", "Open one").await;
    w.branch("open-two", "o2.txt", "2\n", "Open two").await;
    w.branch("to-merge", "m.txt", "m\n", "To merge").await;
    w.branch("to-close", "c.txt", "c\n", "To close").await;
    code_write::create_branch(
        w.ctx(),
        &w.alice,
        CreateBranch {
            repo: w.repo.clone(),
            name: "release".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    let p1 = w.open("open-one").await;
    let p2 = w.open("open-two").await;
    let merged = w.open("to-merge").await;
    let closed = w.open("to-close").await;
    let into_release = w.open_pair("open-one", "release").await;
    pulls::update_pull_request(
        w.ctx(),
        &w.alice,
        pulls::UpdatePullRequest {
            pull: IssueRef::new(w.repo.clone(), p2.issue.number),
            title: None,
            body: None,
            draft: Some(true),
            base: None,
        },
    )
    .await
    .unwrap();
    // Merged: what the merge service of E11.4 will store.
    issues::close_issue(
        w.ctx(),
        &w.alice,
        IssueRef::new(w.repo.clone(), merged.issue.number),
        issues::StateReason::Completed,
    )
    .await
    .unwrap();
    let mut tx = w.ctx().store().write().await.unwrap();
    cove_store::pulls::set_merged(&mut tx, merged.issue.id, Some(w.f.alice), None, w.ctx().now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    issues::close_issue(
        w.ctx(),
        &w.alice,
        IssueRef::new(w.repo.clone(), closed.issue.number),
        issues::StateReason::NotPlanned,
    )
    .await
    .unwrap();

    let list =
        |state: pulls::PullStateFilter, draft: Option<bool>, head: Option<&str>, base: Option<&str>| {
            let mut q = pulls::ListPullRequests::in_repo(w.repo.clone());
            q.state = state;
            q.draft = draft;
            q.head = head.map(str::to_owned);
            q.base = base.map(str::to_owned);
            let ctx = w.ctx().clone();
            let actor = w.alice.clone();
            async move {
                pulls::list_pull_requests(&ctx, &actor, q, PageRequest::first())
                    .await
                    .unwrap()
                    .items
                    .into_iter()
                    .map(|p| p.listed.issue.number)
                    .collect::<Vec<_>>()
            }
        };
    use pulls::PullStateFilter as S;
    let sorted = |mut v: Vec<i64>| {
        v.sort();
        v
    };
    assert_eq!(
        sorted(list(S::Open, None, None, None).await),
        vec![p1.issue.number, p2.issue.number, into_release.issue.number]
    );
    assert_eq!(list(S::Merged, None, None, None).await, vec![merged.issue.number]);
    assert_eq!(list(S::Closed, None, None, None).await, vec![closed.issue.number]);
    assert_eq!(
        sorted(list(S::Finished, None, None, None).await),
        vec![merged.issue.number, closed.issue.number]
    );
    assert_eq!(list(S::All, None, None, None).await.len(), 5);
    assert_eq!(list(S::Open, Some(true), None, None).await, vec![p2.issue.number]);
    assert_eq!(list(S::Open, Some(false), None, None).await.len(), 2);
    assert_eq!(
        sorted(list(S::Open, None, Some("open-one"), None).await),
        vec![p1.issue.number, into_release.issue.number]
    );
    assert_eq!(
        list(S::Open, None, None, Some("release")).await,
        vec![into_release.issue.number]
    );
    // The issue filters apply too (here: the author and the text).
    let mut q = pulls::ListPullRequests::in_repo(w.repo.clone());
    q.filters.text = Some("two".into());
    let by_text = pulls::list_pull_requests(w.ctx(), &w.alice, q, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(by_text.items.len(), 1);
    let item = &by_text.items[0];
    assert_eq!((item.pull_state, item.draft), (PullState::Open, true));
    assert_eq!(item.head_branch, "open-two");
    // Counts ignore the state: merged pull requests count as closed.
    let counts = pulls::count_pull_requests(
        w.ctx(),
        &w.alice,
        pulls::ListPullRequests::in_repo(w.repo.clone()),
    )
    .await
    .unwrap();
    assert_eq!((counts.open, counts.closed), (3, 2));
    // Issues never show up in a list of pull requests, and the other way round.
    issues::create_issue(
        w.ctx(),
        &w.alice,
        issues::CreateIssue {
            repo: w.repo.clone(),
            title: "plain".into(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(list(S::All, None, None, None).await.len(), 5);

    // The budget: the repository, the page and the pull request columns of the page.
    let (page, queries) = cove_store::count_queries(pulls::list_pull_requests(
        w.ctx(),
        &w.alice,
        pulls::ListPullRequests::in_repo(w.repo.clone()),
        PageRequest::first(),
    ))
    .await;
    assert_eq!(page.unwrap().items.len(), 3);
    assert!(queries <= 3, "{queries} queries");
    // Across repositories: one query for the page, one for the columns.
    let (page, queries) = cove_store::count_queries(pulls::list_pull_requests(
        w.ctx(),
        &w.alice,
        pulls::ListPullRequests::default(),
        PageRequest::first(),
    ))
    .await;
    assert_eq!(page.unwrap().items.len(), 3);
    assert!(queries <= 2, "{queries} queries");
    // Another repository's pull requests are not in the list of this one, and a switched-off unit hides all.
    pulls::set_pull_requests_enabled(w.ctx(), &w.alice, w.repo.clone(), false)
        .await
        .unwrap();
    assert_eq!(
        pulls::list_pull_requests(
            w.ctx(),
            &w.alice,
            pulls::ListPullRequests::in_repo(w.repo.clone()),
            PageRequest::first()
        )
        .await
        .err(),
        Some(Error::NotFound)
    );
    let all = pulls::list_pull_requests(
        w.ctx(),
        &w.alice,
        pulls::ListPullRequests::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(all.items.is_empty());
}

#[tokio::test]
async fn commits_and_diffs_of_a_pull_request_whole_per_commit_and_per_range() {
    let w = World::new().await;
    let c1 = w.branch("feature", "b.txt", "b\n", "First").await;
    let c2 = w.push("feature", "c.txt", "c\n", "Second").await;
    let c3 = w.push("feature", "a.txt", "one\nTWO\nthree\n", "Third").await;
    // The base moves on: its commits are not the pull request's.
    w.push("main", "m.txt", "m\n", "Main moves").await;
    let pull = w.open("feature").await;
    let number = pull.issue.number;
    let at = IssueRef::new(w.repo.clone(), number);

    // Commits, newest first, paged.
    let first = pulls::list_pull_commits(
        w.ctx(),
        &w.alice,
        pulls::ListPullCommits {
            pull: at.clone(),
            with_total: true,
            page: PageRequest::first().with_limit(2),
        },
    )
    .await
    .unwrap();
    let ids: Vec<&str> = first.commits.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, [c3.as_str(), c2.as_str()]);
    assert_eq!(first.total.as_ref().map(|t| t.count), Some(3));
    let rest = pulls::list_pull_commits(
        w.ctx(),
        &w.alice,
        pulls::ListPullCommits {
            pull: at.clone(),
            with_total: false,
            page: PageRequest::after(first.commits.next_cursor.clone().unwrap()).with_limit(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        rest.commits
            .items
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        [c1.as_str()]
    );
    assert!(rest.commits.next_cursor.is_none());

    let diff = |scope: pulls::DiffScope| {
        let (ctx, actor, at) = (w.ctx().clone(), w.alice.clone(), at.clone());
        async move {
            pulls::get_pull_diff(
                &ctx,
                &actor,
                pulls::PullDiffRequest {
                    pull: at,
                    scope,
                    view: crate::code::DiffView::default(),
                },
            )
            .await
        }
    };
    // The whole pull request: what the head did since the merge base, not what the base did.
    let whole = diff(pulls::DiffScope::Whole).await.unwrap();
    assert_eq!(paths(&whole.diff), ["a.txt", "b.txt", "c.txt"]);
    assert_eq!(whole.merge_base.as_deref(), Some(w.main.as_str()));
    assert_eq!(whole.head_commit, c3);
    // One commit.
    let one = diff(pulls::DiffScope::Commit { commit: c2.clone() })
        .await
        .unwrap();
    assert_eq!(paths(&one.diff), ["c.txt"]);
    // A range: the commits after the first, up to the third.
    let range = diff(pulls::DiffScope::Range {
        from: Some(c1.clone()),
        to: c3.clone(),
    })
    .await
    .unwrap();
    assert_eq!(paths(&range.diff), ["a.txt", "c.txt"]);
    // From the start of the pull request.
    let start = diff(pulls::DiffScope::Range {
        from: None,
        to: c2.clone(),
    })
    .await
    .unwrap();
    assert_eq!(paths(&start.diff), ["b.txt", "c.txt"]);
    // Abbreviated ids work; commits of the base and wrong orders are refused.
    let short = diff(pulls::DiffScope::Commit {
        commit: c1[..10].to_owned(),
    })
    .await
    .unwrap();
    assert_eq!(paths(&short.diff), ["b.txt"]);
    assert_eq!(
        diff(pulls::DiffScope::Commit {
            commit: w.main.clone()
        })
        .await
        .err(),
        Some(Error::invalid("commit", "not_in_pull"))
    );
    assert_eq!(
        diff(pulls::DiffScope::Range {
            from: Some(c3.clone()),
            to: c1.clone()
        })
        .await
        .err(),
        Some(Error::invalid("range", "order"))
    );
    assert_eq!(
        diff(pulls::DiffScope::Commit { commit: "zz".into() }).await.err(),
        Some(Error::invalid("commit", crate::codes::INVALID))
    );
    // Not readable: a private repository answers not found to strangers.
    let stranger = user(w.f.bob, false);
    let preview =
        crate::repos::preview_visibility_change(w.ctx(), &w.alice, w.repo.clone(), Visibility::Private)
            .await
            .unwrap();
    crate::repos::change_visibility(
        w.ctx(),
        &w.alice,
        crate::repos::ChangeVisibility {
            repo: w.repo.clone(),
            visibility: Visibility::Private,
            confirm: preview.confirm,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        pulls::get_pull_diff(
            w.ctx(),
            &stranger,
            pulls::PullDiffRequest {
                pull: at.clone(),
                scope: pulls::DiffScope::Whole,
                view: crate::code::DiffView::default()
            }
        )
        .await
        .err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        pulls::list_pull_commits(
            w.ctx(),
            &stranger,
            pulls::ListPullCommits {
                pull: at,
                with_total: false,
                page: PageRequest::first()
            }
        )
        .await
        .err(),
        Some(Error::NotFound)
    );
}
