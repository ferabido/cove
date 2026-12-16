//! Commit statuses (E12.3): the combination rules, reporting and updating a context, permissions,
//! validation, paging, events and the service for merge boxes.

use cove_store::ids::RepoId;

use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{collaborate, make_user};
use crate::actor::Actor;
use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use crate::events::Event;
use crate::repos::{RepoRef, Role, Visibility};
use crate::statuses::{
    self, CommitState, CreateCommitStatus, combine, combined_states_of_commits, combined_status_of_commit,
    create_commit_status, get_combined_status, list_commit_statuses,
};
use crate::{Error, PageRequest, codes};

use CommitState::{Error as Err_, Failure, Pending, Running, Skipped, Success, Warning};

#[test]
fn the_combination_rules_follow_gitea() {
    assert_eq!(combine(&[]), Pending, "no statuses: pending");
    assert_eq!(combine(&[Success]), Success);
    assert_eq!(combine(&[Success, Success, Skipped]), Success);
    assert_eq!(combine(&[Skipped]), Success, "skipped only is a success");
    assert_eq!(combine(&[Success, Pending]), Pending);
    assert_eq!(
        combine(&[Success, Running]),
        Pending,
        "running waits like pending"
    );
    assert_eq!(combine(&[Pending]), Pending);
    assert_eq!(combine(&[Success, Failure]), Failure);
    assert_eq!(
        combine(&[Pending, Failure]),
        Failure,
        "a failure wins over a pending one"
    );
    assert_eq!(combine(&[Success, Err_]), Failure, "an error counts as a failure");
    assert_eq!(
        combine(&[Success, Warning]),
        Failure,
        "a warning counts as a failure"
    );
    assert_eq!(combine(&[Running, Warning, Success]), Failure);
}

#[test]
fn states_have_stable_names() {
    for state in [Pending, Running, Success, Failure, Err_, Warning, Skipped] {
        assert_eq!(CommitState::parse(state.as_str()), Some(state));
    }
    assert_eq!(CommitState::parse("ok"), None);
    assert_eq!(CommitState::parse(""), None);
}

async fn commit(f: &Fixture, repo: RepoId, branch: &str, create: bool, message: &str) -> String {
    match code_write::commit_files(
        f.ctx(),
        &Actor::System,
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
        CommitOutcome::Committed(done) => done.commit,
        other => panic!("{other:?}"),
    }
}

fn status(repo: RepoId, revision: &str, context: &str, state: CommitState) -> CreateCommitStatus {
    CreateCommitStatus {
        repo: repo.into(),
        revision: revision.to_owned(),
        context: Some(context.to_owned()),
        state,
        target_url: None,
        description: None,
    }
}

async fn setup() -> (Fixture, RepoId, String) {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "app", Visibility::Private).await.id;
    let sha = commit(&f, repo, "main", true, "first").await;
    (f, repo, sha)
}

#[tokio::test]
async fn a_status_is_reported_updated_and_combined() {
    let (f, repo, sha) = setup().await;
    let alice = user(f.alice, false);
    f.take_events();

    let build = create_commit_status(
        f.ctx(),
        &alice,
        CreateCommitStatus {
            target_url: Some("https://ci.example.org/runs/1".into()),
            description: Some("Build started".into()),
            ..status(repo, "main", "ci/build", Pending)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        build.sha, sha,
        "a branch name is stored as the commit it points at"
    );
    assert_eq!(build.state, Pending);
    assert_eq!(build.target_url, "https://ci.example.org/runs/1");
    assert_eq!(build.creator.as_ref().unwrap().name, "alice");
    create_commit_status(f.ctx(), &alice, status(repo, &sha, "ci/lint", Success))
        .await
        .unwrap();

    let combined = get_combined_status(f.ctx(), &alice, repo.into(), "main")
        .await
        .unwrap();
    assert_eq!((combined.state, combined.total_count), (Pending, 2));
    assert_eq!(combined.sha, sha);
    let contexts: Vec<_> = combined.statuses.iter().map(|s| s.context.as_str()).collect();
    assert_eq!(contexts, ["ci/build", "ci/lint"], "ordered by context");

    // The same context again updates the row.
    f.t.clock.advance(std::time::Duration::from_secs(60));
    let again = create_commit_status(f.ctx(), &alice, status(repo, &sha, "ci/build", Success))
        .await
        .unwrap();
    assert_eq!(again.id, build.id);
    assert_eq!(again.created_at, build.created_at);
    assert!(again.updated_at > build.updated_at);
    assert_eq!(
        again.target_url, "",
        "a report replaces the link and the description"
    );
    let combined = get_combined_status(f.ctx(), &alice, repo.into(), &sha)
        .await
        .unwrap();
    assert_eq!((combined.state, combined.total_count), (Success, 2));

    create_commit_status(f.ctx(), &alice, status(repo, &sha, "ci/test", Failure))
        .await
        .unwrap();
    let combined = get_combined_status(f.ctx(), &alice, repo.into(), &sha)
        .await
        .unwrap();
    assert_eq!((combined.state, combined.total_count), (Failure, 3));

    // A commit without a report: no statuses, pending.
    let other = commit(&f, repo, "main", false, "second commit").await;
    let none = get_combined_status(f.ctx(), &alice, repo.into(), &other)
        .await
        .unwrap();
    assert_eq!((none.state, none.total_count), (Pending, 0));
    assert!(none.statuses.is_empty());

    let events: Vec<_> = f
        .take_events()
        .into_iter()
        .filter_map(|e| match e.event {
            Event::CommitStatusChanged(change) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(events.len(), 4);
    assert!(events[0].created && events[1].created && !events[2].created && events[3].created);
    assert_eq!(
        (events[0].context.as_str(), events[0].state.as_str()),
        ("ci/build", "pending")
    );
    assert_eq!(events[2].state, "success");
}

#[tokio::test]
async fn the_context_defaults_and_inputs_are_validated() {
    let (f, repo, sha) = setup().await;
    let alice = user(f.alice, false);
    let default = create_commit_status(
        f.ctx(),
        &alice,
        CreateCommitStatus {
            context: None,
            ..status(repo, &sha, "x", Success)
        },
    )
    .await
    .unwrap();
    assert_eq!(default.context, "default");
    let spaced = create_commit_status(f.ctx(), &alice, status(repo, &sha, "  ci/x  ", Success))
        .await
        .unwrap();
    assert_eq!(spaced.context, "ci/x");

    let long = "x".repeat(300);
    let bad = create_commit_status(
        f.ctx(),
        &alice,
        CreateCommitStatus {
            target_url: Some("javascript:alert(1)".into()),
            description: Some("d".repeat(2000)),
            ..status(repo, &sha, &long, Success)
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        bad,
        invalid(&[
            ("context", codes::TOO_LONG),
            ("target_url", codes::INVALID),
            ("description", codes::TOO_LONG)
        ])
    );
    let control = create_commit_status(f.ctx(), &alice, status(repo, &sha, "a\nb", Success))
        .await
        .unwrap_err();
    assert_eq!(control, invalid(&[("context", codes::INVALID)]));
    let unknown = create_commit_status(f.ctx(), &alice, status(repo, "nope", "ci", Success))
        .await
        .unwrap_err();
    assert_eq!(unknown, invalid(&[("revision", codes::UNKNOWN)]));
}

#[tokio::test]
async fn a_commit_has_a_bounded_number_of_contexts() {
    let (f, repo, sha) = setup().await;
    let alice = user(f.alice, false);
    for n in 0..statuses::CONTEXTS_PER_COMMIT_MAX {
        create_commit_status(f.ctx(), &alice, status(repo, &sha, &format!("c{n:03}"), Success))
            .await
            .unwrap();
    }
    let over = create_commit_status(f.ctx(), &alice, status(repo, &sha, "one-too-many", Success))
        .await
        .unwrap_err();
    assert_eq!(over, Error::conflict(codes::LIMIT_REACHED));
    // An existing context can still be updated.
    create_commit_status(f.ctx(), &alice, status(repo, &sha, "c000", Failure))
        .await
        .unwrap();
}

#[tokio::test]
async fn only_writers_report_and_only_readers_read() {
    let (f, repo, sha) = setup().await;
    let carol = make_user(&f, "carol").await;
    let dave = make_user(&f, "dave").await;
    collaborate(&f, repo, carol, Role::Write).await;
    collaborate(&f, repo, dave, Role::Read).await;
    let reader = user(dave, false);
    let writer = user(carol, false);
    let stranger = user(f.bob, false);

    create_commit_status(f.ctx(), &writer, status(repo, &sha, "ci", Success))
        .await
        .unwrap();
    // A reader may read but not write.
    assert_eq!(
        create_commit_status(f.ctx(), &reader, status(repo, &sha, "ci", Failure))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        get_combined_status(f.ctx(), &reader, repo.into(), &sha)
            .await
            .unwrap()
            .state,
        Success
    );
    // A stranger sees nothing of a private repository.
    assert_eq!(
        create_commit_status(f.ctx(), &stranger, status(repo, &sha, "ci", Failure))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        get_combined_status(f.ctx(), &stranger, repo.into(), &sha)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        list_commit_statuses(f.ctx(), &stranger, repo.into(), &sha, PageRequest::first())
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        create_commit_status(f.ctx(), &Actor::Anonymous, status(repo, &sha, "ci", Failure))
            .await
            .unwrap_err(),
        Error::NotFound
    );

    // A token needs write:repository to report, read:repository to read.
    let read_token = token(f.alice, false, "read:repository", None, false);
    assert_eq!(
        create_commit_status(f.ctx(), &read_token, status(repo, &sha, "ci", Failure))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        get_combined_status(f.ctx(), &read_token, repo.into(), &sha)
            .await
            .unwrap()
            .total_count,
        1
    );
    let write_token = token(f.alice, false, "write:repository", None, false);
    create_commit_status(f.ctx(), &write_token, status(repo, &sha, "ci2", Success))
        .await
        .unwrap();
    // The system may report (a built-in integration).
    create_commit_status(f.ctx(), &Actor::System, status(repo, &sha, "system", Success))
        .await
        .unwrap();
    assert_eq!(
        get_combined_status(f.ctx(), &user(f.alice, false), repo.into(), &sha)
            .await
            .unwrap()
            .total_count,
        3
    );
}

#[tokio::test]
async fn a_public_repository_can_be_read_by_anyone() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "open", Visibility::Public).await.id;
    let sha = commit(&f, repo, "main", true, "hello").await;
    create_commit_status(f.ctx(), &user(f.alice, false), status(repo, &sha, "ci", Success))
        .await
        .unwrap();
    let seen = get_combined_status(f.ctx(), &Actor::Anonymous, repo.into(), "main")
        .await
        .unwrap();
    assert_eq!(seen.state, Success);
    assert_eq!(
        create_commit_status(f.ctx(), &user(f.bob, false), status(repo, &sha, "ci", Failure))
            .await
            .unwrap_err(),
        Error::Forbidden,
        "a reader of a public repository may not write"
    );
}

#[tokio::test]
async fn the_list_is_paged_by_context() {
    let (f, repo, sha) = setup().await;
    let alice = user(f.alice, false);
    for context in ["d", "a", "c", "b", "e"] {
        create_commit_status(f.ctx(), &alice, status(repo, &sha, context, Success))
            .await
            .unwrap();
    }
    let first = list_commit_statuses(
        f.ctx(),
        &alice,
        repo.into(),
        &sha,
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    let names = |p: &crate::Page<statuses::CommitStatus>| -> Vec<String> {
        p.items.iter().map(|s| s.context.clone()).collect()
    };
    assert_eq!(names(&first), ["a", "b"]);
    let second = list_commit_statuses(
        f.ctx(),
        &alice,
        repo.into(),
        &sha,
        PageRequest::after(first.next_cursor.unwrap()).with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(names(&second), ["c", "d"]);
    let third = list_commit_statuses(
        f.ctx(),
        &alice,
        repo.into(),
        &sha,
        PageRequest::after(second.next_cursor.unwrap()).with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(names(&third), ["e"]);
    assert!(third.next_cursor.is_none());
}

#[tokio::test]
async fn merge_boxes_read_the_combined_state_without_a_permission_check() {
    let (f, repo, sha) = setup().await;
    let alice = user(f.alice, false);
    let second = commit(&f, repo, "main", false, "second commit").await;
    create_commit_status(f.ctx(), &alice, status(repo, &sha, "a", Success))
        .await
        .unwrap();
    create_commit_status(f.ctx(), &alice, status(repo, &sha, "b", Skipped))
        .await
        .unwrap();
    create_commit_status(f.ctx(), &alice, status(repo, &second, "a", Pending))
        .await
        .unwrap();
    create_commit_status(f.ctx(), &alice, status(repo, &second, "b", Warning))
        .await
        .unwrap();

    let one = combined_status_of_commit(f.ctx(), repo, &sha).await.unwrap();
    assert_eq!((one.state, one.total_count), (Success, 2));
    let many = combined_states_of_commits(f.ctx(), repo, &[sha.clone(), second.clone(), "0".repeat(40)])
        .await
        .unwrap();
    assert_eq!(many.get(&sha), Some(&(Success, 2)));
    assert_eq!(many.get(&second), Some(&(Failure, 2)));
    assert_eq!(many.len(), 2, "a commit without statuses is absent");
    let (_, count) = cove_store::count_queries(combined_states_of_commits(f.ctx(), repo, &[sha])).await;
    assert_eq!(count, 1, "one query for any number of commits");
}
