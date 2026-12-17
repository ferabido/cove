//! Maintainer edits with the real git client (E11.32): someone with write access to the base repository pushes
//! to the head branch of a pull request from a fork, and to nothing else of the fork.

use std::path::{Path, PathBuf};

use cove_core::code_write::{ExpectedFile, FileData, FileOp};
use cove_core::pulls::{self, ProposeChange, ProposeOutcome};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::{GitClient, TestServer};

async fn token_of(server: &TestServer, user: &str) -> String {
    tokens::create_token(
        server.services(),
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(user.into())),
            name: "push".into(),
            scopes: Scopes::parse("write:repository").expect("scopes"),
            ..Default::default()
        },
    )
    .await
    .expect("create a token")
    .secret
    .expose()
    .to_owned()
}

fn commit(git: &GitClient, dir: &Path, name: &str) {
    std::fs::write(dir.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
    git.run(dir, ["add", "-A"]);
    git.run(dir, ["commit", "-q", "-m", name]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_maintainer_pushes_to_the_head_branch_of_a_fork_pull_request_only() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    for name in ["alice", "bob"] {
        users::create_user(
            ctx,
            &Actor::System,
            CreateUser {
                name: name.into(),
                email: format!("{name}@example.org"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let token = token_of(&server, "alice").await;
    let url = |repo: &str| {
        server
            .url(&format!("/{repo}.git"))
            .replacen("http://", &format!("http://alice:{token}@"), 1)
    };
    let work: PathBuf = git.env().work_dir().join("work");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    commit(&git, &work, "one");
    git.command(&work)
        .args(["push", &url("alice/demo"), "main"])
        .output()
        .assert_success();

    // bob proposes a change from his fork.
    let bob = tokens::authenticate_token(ctx, &token_of(&server, "bob").await)
        .await
        .unwrap();
    let proposed = pulls::propose_change(
        ctx,
        &bob,
        ProposeChange {
            repo: RepoRef::name("alice", "demo"),
            branch: None,
            new_branch: None,
            files: vec![FileOp::Write {
                path: "note.txt".into(),
                content: FileData::Text("note\n".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "Add a note".into(),
            title: None,
            body: None,
        },
    )
    .await
    .unwrap();
    let ProposeOutcome::Proposed(done) = proposed else {
        panic!("{proposed:?}");
    };

    // alice fetches the head branch from the fork, adds a commit and pushes it back.
    let fork = url("bob/demo");
    git.command(&work)
        .args(["fetch", &fork, &format!("{0}:{0}", done.branch)])
        .output()
        .assert_success();
    git.run(&work, ["checkout", "-q", &done.branch]);
    commit(&git, &work, "maintainer");
    git.command(&work)
        .args(["push", &fork, &done.branch])
        .output()
        .assert_success();

    // Nothing else of the fork: not its main branch, no new branch, no force push.
    git.run(&work, ["checkout", "-q", "main"]);
    commit(&git, &work, "main-two");
    let refused = git.command(&work).args(["push", &fork, "main"]).output();
    assert!(!refused.success(), "{refused:?}");
    assert!(
        refused.stderr().contains("maintainer edits"),
        "{}",
        refused.stderr()
    );
    let refused = git
        .command(&work)
        .args(["push", &fork, "main:refs/heads/other"])
        .output();
    assert!(!refused.success(), "{refused:?}");
    git.run(&work, ["checkout", "-q", &done.branch]);
    git.run(&work, ["reset", "-q", "--hard", "HEAD~1"]);
    commit(&git, &work, "rewritten");
    let refused = git
        .command(&work)
        .args(["push", "--force", &fork, &done.branch])
        .output();
    assert!(!refused.success(), "{refused:?}");

    // The pull request followed the push.
    let pull = pulls::get_pull_request(
        ctx,
        &Actor::System,
        cove_core::issues::IssueRef::new(RepoRef::name("alice", "demo"), done.pull_request.issue.number),
    )
    .await
    .unwrap();
    assert_ne!(pull.head_commit, done.commit);
}
