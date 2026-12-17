//! Maintainer edits and edit-by-fork (E11.32).

use super::pulls::{World, put};
use super::repos::user;
use crate::Error;
use crate::actor::Actor;
use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use crate::issues::IssueRef;
use crate::pulls::{self, ProposeChange, ProposeOutcome};
use crate::repos::RepoRef;

fn change(files: Vec<FileOp>) -> ProposeChange {
    ProposeChange {
        repo: RepoRef::name("alice", "demo"),
        branch: None,
        new_branch: None,
        files,
        message: "Add a note\n\nWhy.".into(),
        title: None,
        body: None,
    }
}

fn proposed(outcome: ProposeOutcome) -> pulls::Proposed {
    match outcome {
        ProposeOutcome::Proposed(done) => *done,
        other => panic!("{other:?}"),
    }
}

async fn edit(
    w: &World,
    who: &Actor,
    repo: RepoRef,
    branch: &str,
    text: &str,
) -> Result<CommitOutcome, Error> {
    code_write::commit_files(
        w.ctx(),
        who,
        CommitFiles {
            repo,
            branch: branch.into(),
            create_branch: false,
            start: None,
            expected_tip: None,
            files: vec![put("note.txt", text)],
            message: "Maintainer edit".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
}

#[tokio::test]
async fn someone_without_write_access_proposes_through_a_fork() {
    let w = World::new().await;
    let bob = user(w.f.bob, false);
    let first = proposed(
        pulls::propose_change(w.ctx(), &bob, change(vec![put("note.txt", "hello\n")]))
            .await
            .unwrap(),
    );
    assert_eq!(first.branch, "patch-1");
    assert_eq!(first.fork.as_deref(), Some("bob/demo"));
    let pull = &first.pull_request;
    assert!(pull.is_cross_repository());
    assert_eq!(pull.base_branch, "main");
    assert_eq!(pull.issue.title, "Add a note");
    assert!(pull.allow_maintainer_edits);
    assert_eq!(pull.issue.repository, w.repo_id);

    // The second proposal reuses the fork and takes the next branch name.
    let second = proposed(
        pulls::propose_change(w.ctx(), &bob, change(vec![put("other.txt", "x\n")]))
            .await
            .unwrap(),
    );
    assert_eq!(second.branch, "patch-2");
    assert_eq!(second.fork.as_deref(), Some("bob/demo"));

    // A writer proposes in the repository itself.
    let alice = proposed(
        pulls::propose_change(w.ctx(), &w.alice, change(vec![put("third.txt", "y\n")]))
            .await
            .unwrap(),
    );
    assert_eq!(alice.fork, None);
    assert!(!alice.pull_request.is_cross_repository());

    // A file that is not what the caller read is a conflict and makes nothing.
    let stale = FileOp::Write {
        path: "README.md".into(),
        content: FileData::Text("# changed\n".into()),
        mode: None,
        expect: ExpectedFile::Blob("0".repeat(40)),
    };
    match pulls::propose_change(w.ctx(), &bob, change(vec![stale]))
        .await
        .unwrap()
    {
        ProposeOutcome::Conflicts(list) => assert_eq!(list[0].path, "README.md"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_maintainer_may_change_the_head_branch_of_a_fork_pull_request_and_nothing_else() {
    let w = World::new().await;
    let bob = user(w.f.bob, false);
    let done = proposed(
        pulls::propose_change(w.ctx(), &bob, change(vec![put("note.txt", "hello\n")]))
            .await
            .unwrap(),
    );
    let fork = RepoRef::name("bob", "demo");
    let number = done.pull_request.issue.number;
    let pull = IssueRef::new(w.repo.clone(), number);

    // Alice owns the base repository: she may commit to the head branch in bob's fork.
    let result = edit(&w, &w.alice, fork.clone(), &done.branch, "hello, edited\n")
        .await
        .unwrap();
    assert!(matches!(result, CommitOutcome::Committed(_)));
    let tracked = pulls::get_pull_request(w.ctx(), &w.alice, pull.clone())
        .await
        .unwrap();
    assert_ne!(
        tracked.head_commit, done.commit,
        "the pull request follows the edit"
    );

    // Not to another branch of the fork, and not by creating one.
    assert_eq!(
        edit(&w, &w.alice, fork.clone(), "main", "x\n").await.unwrap_err(),
        Error::Forbidden
    );
    let create = code_write::commit_files(
        w.ctx(),
        &w.alice,
        CommitFiles {
            repo: fork.clone(),
            branch: "mine".into(),
            create_branch: true,
            start: Some("main".into()),
            expected_tip: None,
            files: vec![put("z.txt", "z\n")],
            message: "x".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await;
    assert_eq!(create.unwrap_err(), Error::Forbidden);

    // Only the author (or a writer of the fork) switches the grant; with it off the edit is refused.
    assert_eq!(
        pulls::set_maintainer_edits(w.ctx(), &w.alice, pull.clone(), false)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    let off = pulls::set_maintainer_edits(w.ctx(), &bob, pull.clone(), false)
        .await
        .unwrap();
    assert!(!off.allow_maintainer_edits);
    assert_eq!(
        edit(&w, &w.alice, fork.clone(), &done.branch, "again\n")
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    pulls::set_maintainer_edits(w.ctx(), &bob, pull.clone(), true)
        .await
        .unwrap();
    assert!(
        edit(&w, &w.alice, fork.clone(), &done.branch, "again\n")
            .await
            .is_ok()
    );

    // A pull request inside one repository has nothing to switch.
    let own = proposed(
        pulls::propose_change(w.ctx(), &w.alice, change(vec![put("own.txt", "o\n")]))
            .await
            .unwrap(),
    );
    assert_eq!(
        pulls::set_maintainer_edits(
            w.ctx(),
            &w.alice,
            IssueRef::new(w.repo.clone(), own.pull_request.issue.number),
            false
        )
        .await
        .unwrap_err(),
        Error::conflict(pulls::codes::SAME_REPOSITORY)
    );
}
