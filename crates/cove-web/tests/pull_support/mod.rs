//! A forge with a repository `alice/demo` that has content pushed with the real `git` client, and users to
//! look at it: alice (owner), bob (writer), carol (reader), for the pull request page tests (M23).
//!
//! The test file declares `mod code_files_support;` and `mod pull_support;`.

#![allow(dead_code)]

use cove_core::collaborators::{self, AddCollaborator};
use cove_core::issues::IssueRef;
use cove_core::pulls::{self, CreatePullRequest, PullRequest};
use cove_core::repos::{RepoRef, Role, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::UserRef;
use cove_core::{Actor, Ctx, Scopes};
use cove_test::{GitClient, TestClient, TestServer};

use crate::code_files_support::{Work, admin, create_repo, sign_in, token, user};

pub const A_TXT: &str = "one\ntwo\nthree\n";

pub struct PullWorld {
    pub server: TestServer,
    pub work: Work<'static>,
    pub alice: Actor,
    pub bob: Actor,
    /// The commit `main` has after the first push.
    pub main: String,
}

/// The actor of a user, through a token with every scope.
pub async fn actor(ctx: &Ctx, name: &str) -> Actor {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(name.to_owned())),
            name: "actor".into(),
            scopes: Scopes::parse("all").unwrap(),
            ..CreateToken::default()
        },
    )
    .await
    .unwrap();
    tokens::authenticate_token(ctx, created.secret.expose())
        .await
        .unwrap()
}

/// The world, or `None` when the machine has no `git` client.
pub async fn world() -> Option<PullWorld> {
    let git: &'static GitClient = Box::leak(Box::new(GitClient::find()?));
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    for name in ["alice", "bob", "carol"] {
        user(ctx, name).await;
    }
    create_repo(ctx, "alice", "demo", Visibility::Public).await;
    collaborators::add_collaborator(
        ctx,
        &Actor::System,
        AddCollaborator {
            repo: RepoRef::name("alice", "demo"),
            user: UserRef::Name("bob".into()),
            role: Role::Write,
        },
    )
    .await
    .unwrap();
    let alice_token = token(ctx, "alice").await;
    let work = Work::new(git, &server, &alice_token, "alice", "demo");
    let main = work.commit(
        "Start",
        &[("a.txt", A_TXT.as_bytes()), ("README.md", b"# demo\n")],
    );
    work.push(&["main"]);
    let alice = actor(ctx, "alice").await;
    let bob = actor(ctx, "bob").await;
    Some(PullWorld {
        server,
        work,
        alice,
        bob,
        main,
    })
}

impl PullWorld {
    pub fn ctx(&self) -> &Ctx {
        self.server.services()
    }

    /// A signed-in client.
    pub async fn client(&self, login: &str) -> TestClient {
        let client = self.server.client();
        sign_in(&client, login).await;
        client
    }

    /// A branch from `main` with one commit; leaves `main` checked out.
    pub fn branch(&self, name: &str, path: &str, content: &str, message: &str) -> String {
        self.work.git(&["checkout", "-q", "-B", name, "main"]);
        let tip = self.work.commit(message, &[(path, content.as_bytes())]);
        self.work.push(&[name]);
        self.work.git(&["checkout", "-q", "main"]);
        tip
    }

    /// Another commit on an existing branch.
    pub fn more(&self, name: &str, path: &str, content: &str, message: &str) -> String {
        self.work.git(&["checkout", "-q", name]);
        let tip = self.work.commit(message, &[(path, content.as_bytes())]);
        self.work.push(&[name]);
        self.work.git(&["checkout", "-q", "main"]);
        tip
    }

    /// Moves `main` on (for a branch that falls behind).
    pub fn advance_main(&self, path: &str, content: &str, message: &str) -> String {
        self.work.git(&["checkout", "-q", "main"]);
        let tip = self.work.commit(message, &[(path, content.as_bytes())]);
        self.work.push(&["main"]);
        tip
    }

    /// Opens a pull request of `head` as alice.
    pub async fn open(&self, head: &str, title: &str) -> PullRequest {
        self.open_as(&self.alice, head, title, false).await
    }

    pub async fn open_as(&self, who: &Actor, head: &str, title: &str, draft: bool) -> PullRequest {
        pulls::create_pull_request(
            self.ctx(),
            who,
            CreatePullRequest {
                repo: RepoRef::name("alice", "demo"),
                head_repo: None,
                head: head.into(),
                base: None,
                title: Some(title.into()),
                body: Some("Please look.".into()),
                draft,
            },
        )
        .await
        .unwrap()
    }

    pub fn pull_ref(&self, number: i64) -> IssueRef {
        IssueRef::new(RepoRef::name("alice", "demo"), number)
    }
}

/// The path of the page of pull request `n`.
pub fn pull_path(n: i64) -> String {
    format!("/alice/demo/pulls/{n}")
}
