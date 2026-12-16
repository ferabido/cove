//! Pull requests and the real git client (E11.1, E11.2, E11.6): the hint with the link in the output of
//! `git push`, and `refs/pull/<n>/head`, the timeline and force pushes after pushes by git.

use std::path::{Path, PathBuf};

use cove_core::issues::{self, IssueRef, TimelineEvent};
use cove_core::pulls::{self, CreatePullRequest};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, PageRequest, Scopes};
use cove_test::{ClientOutput, GitClient, TestServer};

struct Served {
    server: TestServer,
    git: GitClient,
    token: String,
}

async fn serve() -> Option<Served> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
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
    .expect("create a user");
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
    .expect("create the repository");
    let token = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("alice".into())),
            name: "push".into(),
            scopes: Scopes::parse("write:repository").expect("scopes"),
            ..Default::default()
        },
    )
    .await
    .expect("create a token")
    .secret
    .expose()
    .to_owned();
    Some(Served { server, git, token })
}

impl Served {
    fn url(&self) -> String {
        self.server
            .url("/alice/demo.git")
            .replacen("http://", &format!("http://alice:{}@", self.token), 1)
    }

    fn local(&self) -> PathBuf {
        let dir = self.git.env().work_dir().join("work");
        self.git.run(
            self.git.env().work_dir(),
            ["init", "-q", "-b", "main", dir.to_str().unwrap()],
        );
        self.commit(&dir, "one");
        dir
    }

    fn commit(&self, dir: &Path, message: &str) -> String {
        std::fs::write(dir.join(format!("{message}.txt")), format!("{message}\n")).unwrap();
        self.git.run(dir, ["add", "-A"]);
        self.git.run(dir, ["commit", "-q", "-m", message]);
        self.git.run(dir, ["rev-parse", "HEAD"]).trim().to_owned()
    }

    fn push<'a>(&self, dir: &Path, args: impl IntoIterator<Item = &'a str>) -> ClientOutput {
        self.git
            .command(dir)
            .args(["push", &self.url()])
            .args(args)
            .output()
    }

    async fn timeline(&self, number: i64) -> Vec<TimelineEvent> {
        issues::list_timeline(
            self.server.services(),
            &Actor::System,
            IssueRef::new(RepoRef::name("alice", "demo"), number),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_push_prints_the_link_to_open_a_pull_request_until_one_exists() {
    let Some(s) = serve().await else {
        return;
    };
    let work = s.local();
    // The default branch: no hint.
    let out = s.push(&work, ["main"]);
    out.assert_success();
    assert!(!out.stderr().contains("pull request"), "{}", out.stderr());

    // A new branch ahead of the default branch: the hint with the link.
    s.git.run(&work, ["checkout", "-q", "-b", "feature/x#y"]);
    s.commit(&work, "two");
    let out = s.push(&work, ["feature/x#y"]);
    out.assert_success();
    let link = format!(
        "remote:   {}/compare/main...feature/x%23y",
        s.server.url("/alice/demo")
    );
    assert!(
        out.stderr()
            .contains("remote: Create a pull request for 'feature/x#y':"),
        "{}",
        out.stderr()
    );
    assert!(out.stderr().contains(&link), "{}", out.stderr());

    // A branch with nothing new gets none.
    s.git.run(&work, ["branch", "same", "main"]);
    let out = s.push(&work, ["same"]);
    out.assert_success();
    assert!(
        !out.stderr().contains("Create a pull request"),
        "{}",
        out.stderr()
    );

    // With an open pull request for the branch the hint stays away.
    let alice = tokens::authenticate_token(s.server.services(), &s.token)
        .await
        .unwrap();
    let pull = pulls::create_pull_request(
        s.server.services(),
        &alice,
        CreatePullRequest {
            repo: RepoRef::name("alice", "demo"),
            head: "feature/x#y".into(),
            base: None,
            title: None,
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(pull.issue.number, 1);
    assert_eq!(pull.issue.title, "two");
    s.commit(&work, "three");
    let out = s.push(&work, ["feature/x#y"]);
    out.assert_success();
    assert!(
        !out.stderr().contains("Create a pull request"),
        "{}",
        out.stderr()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pushes_and_force_pushes_by_git_move_the_reference_and_show_in_the_timeline() {
    let Some(s) = serve().await else {
        return;
    };
    let work = s.local();
    s.push(&work, ["main"]).assert_success();
    s.git.run(&work, ["checkout", "-q", "-b", "topic"]);
    let first = s.commit(&work, "two");
    s.push(&work, ["topic"]).assert_success();
    let alice = tokens::authenticate_token(s.server.services(), &s.token)
        .await
        .unwrap();
    let ctx = s.server.services();
    let repo = RepoRef::name("alice", "demo");
    let pull = pulls::create_pull_request(
        ctx,
        &alice,
        CreatePullRequest {
            repo: repo.clone(),
            head: "topic".into(),
            base: None,
            title: Some("Topic".into()),
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(pull.head_commit, first);

    // A push adds a commit.
    let second = s.commit(&work, "three");
    s.push(&work, ["topic"]).assert_success();
    let now = pulls::get_pull_request(ctx, &alice, IssueRef::new(repo.clone(), 1))
        .await
        .unwrap();
    assert_eq!(now.head_commit, second);

    // A force push rewrites the head.
    s.git.run(&work, ["commit", "-q", "--amend", "-m", "three again"]);
    let third = s.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    s.push(&work, ["-f", "topic"]).assert_success();
    let now = pulls::get_pull_request(ctx, &alice, IssueRef::new(repo.clone(), 1))
        .await
        .unwrap();
    assert_eq!(now.head_commit, third);
    assert_eq!(
        s.timeline(1).await,
        vec![
            TimelineEvent::PullPushed {
                from: first.clone(),
                to: second.clone(),
                commits: 1
            },
            TimelineEvent::PullForcePushed {
                from: second,
                to: third
            },
        ]
    );
}
