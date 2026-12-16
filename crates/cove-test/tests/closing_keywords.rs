//! Closing keywords (E10.8) end to end: the real `git` client pushes commits, the push event queues the job,
//! the worker pool runs it, and the issue is closed (default branch) or only referenced (other branch).

use std::time::Duration;

use cove_core::issues::{self, CreateIssue, IssueRef, IssueState, TimelineEvent};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, PageRequest, Scopes};
use cove_test::{GitClient, TestServer};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pushed_keyword_closes_the_issue_and_another_branch_only_references_it() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let server = TestServer::builder().start().await;
    let ctx = server.services();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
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
    let secret = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("alice".into())),
            name: "t".into(),
            scopes: Scopes::parse("write:repository,write:issue").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .secret
    .expose()
    .to_owned();
    let alice = tokens::authenticate_token(ctx, &secret).await.unwrap();
    let mut numbers = Vec::new();
    for title in ["on main", "on a branch"] {
        let created = issues::create_issue(
            ctx,
            &alice,
            CreateIssue {
                repo: RepoRef::name("alice", "demo"),
                title: title.into(),
                body: String::new(),
            },
        )
        .await
        .unwrap();
        numbers.push(created.number);
    }

    let url = server
        .url("/alice/demo.git")
        .replacen("http://", &format!("http://alice:{secret}@"), 1);
    let dir = git.env().work_dir().join("work");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", dir.to_str().unwrap()],
    );
    let commit = |message: &str| {
        std::fs::write(dir.join(format!("{}.txt", message.len())), message).unwrap();
        git.run(&dir, ["add", "-A"]);
        git.run(&dir, ["commit", "-q", "-m", message]);
    };
    commit("start");
    git.command(&dir)
        .args(["push", &url, "main"])
        .output()
        .assert_success();

    // A feature branch with a keyword: a reference only.
    git.run(&dir, ["checkout", "-q", "-b", "feature"]);
    commit(&format!("Try a fix\n\nFixes #{}", numbers[1]));
    git.command(&dir)
        .args(["push", &url, "feature"])
        .output()
        .assert_success();
    // The default branch with a keyword: closes.
    git.run(&dir, ["checkout", "-q", "main"]);
    commit(&format!("Real fix\n\ncloses #{}", numbers[0]));
    git.command(&dir)
        .args(["push", &url, "main"])
        .output()
        .assert_success();

    let state = |number: i64| {
        let alice = alice.clone();
        async move {
            issues::get_issue(ctx, &alice, IssueRef::new(RepoRef::name("alice", "demo"), number))
                .await
                .unwrap()
                .state
        }
    };
    let mut closed = false;
    for _ in 0..100 {
        if state(numbers[0]).await == IssueState::Closed {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(closed, "the job did not close the issue");
    // The branch job ran before (jobs run in order of queueing); give it the same chance.
    let mut referenced = false;
    for _ in 0..100 {
        let page = issues::list_timeline(
            ctx,
            &alice,
            IssueRef::new(RepoRef::name("alice", "demo"), numbers[1]),
            PageRequest::first(),
        )
        .await
        .unwrap();
        if page
            .items
            .iter()
            .any(|e| matches!(e.event, TimelineEvent::CommitReferenced { .. }))
        {
            referenced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(referenced);
    assert_eq!(state(numbers[1]).await, IssueState::Open);
    server.assert_no_child_processes();
    server.shutdown().await;
}
