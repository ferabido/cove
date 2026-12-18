//! E02.15 (issue #365): the AGit flow with the real git client. `git push origin HEAD:refs/for/<target>`
//! opens or updates a pull request without a branch; nothing named `refs/for/...` is stored. See
//! docs/dev/git.md ("AGit").

use std::path::{Path, PathBuf};

use cove_core::collaborators::{AddCollaborator, add_collaborator};
use cove_core::issues::{self, IssueRef, TimelineEvent};
use cove_core::pulls;
use cove_core::repos::{self, CreateRepository, RepoRef, Role, Visibility};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, PageRequest, Scopes};
use cove_test::{ClientOutput, GitClient, SshClient, TestServer};

static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct Served {
    server: TestServer,
    git: GitClient,
}

async fn serve() -> Option<Served> {
    let git = GitClient::find()?;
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
        .expect("create a user");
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
    .expect("create the repository");
    Some(Served { server, git })
}

impl Served {
    async fn secret(&self, user: &str, scopes: &str) -> String {
        tokens::create_token(
            self.server.services(),
            &Actor::System,
            CreateToken {
                user: Some(UserRef::Name(user.into())),
                name: format!("push-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
                scopes: Scopes::parse(scopes).expect("scopes"),
                ..Default::default()
            },
        )
        .await
        .expect("create a token")
        .secret
        .expose()
        .to_owned()
    }

    async fn url_of(&self, user: &str, scopes: &str) -> String {
        let token = self.secret(user, scopes).await;
        self.server
            .url("/alice/demo.git")
            .replacen("http://", &format!("http://{user}:{token}@"), 1)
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

    fn push(&self, url: &str, dir: &Path, args: &[&str]) -> ClientOutput {
        self.git.command(dir).args(["push", url]).args(args).output()
    }

    fn refs(&self, url: &str, dir: &Path) -> String {
        self.git.command(dir).args(["ls-remote", url]).output().stdout()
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

    async fn pull(&self, number: i64) -> Result<pulls::PullRequest, cove_core::Error> {
        pulls::get_pull_request(
            self.server.services(),
            &Actor::System,
            IssueRef::new(RepoRef::name("alice", "demo"), number),
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_to_refs_for_opens_and_updates_a_pull_request_over_http() {
    let Some(s) = serve().await else { return };
    let url = s.url_of("alice", "write:repository,write:issue").await;
    let work = s.local();
    s.push(&url, &work, &["main"]).assert_success();
    s.git.run(&work, ["checkout", "-q", "-b", "local-name"]);
    let first = s.commit(&work, "two");

    // Opens pull request 1: the client sees the report, no reference below refs/for/ is stored.
    let out = s.push(
        &url,
        &work,
        &[
            "HEAD:refs/for/main",
            "-o",
            "topic=work",
            "-o",
            "title=My change",
            "-o",
            "description=About it",
        ],
    );
    out.assert_success();
    let link = s.server.url("/alice/demo/pulls/1");
    assert!(
        out.stderr()
            .contains(&format!("remote: Created pull request #1: {link}")),
        "{}",
        out.stderr()
    );
    assert!(out.stderr().contains("refs/pull/1/head"), "{}", out.stderr());
    let listed = s.refs(&url, &work);
    assert!(!listed.contains("refs/for/"), "{listed}");
    assert!(listed.contains(&format!("{first}\trefs/pull/1/head")), "{listed}");
    assert!(!listed.contains("refs/heads/local-name"), "{listed}");
    let pull = s.pull(1).await.unwrap();
    assert_eq!(pull.issue.title, "My change");
    assert_eq!(pull.issue.body, "About it");
    assert_eq!(pull.head_commit, first);
    assert_eq!(pull.head_branch, "alice/work");
    assert_eq!(pull.base_branch, "main");
    assert!(pull.head_repository.is_none());
    assert_eq!(pull.flow, pulls::PullFlow::Agit);

    // The same topic again with one more commit updates it.
    let second = s.commit(&work, "three");
    let out = s.push(&url, &work, &["HEAD:refs/for/main", "-o", "topic=work"]);
    out.assert_success();
    assert!(
        out.stderr()
            .contains(&format!("remote: Updated pull request #1: {link}")),
        "{}",
        out.stderr()
    );
    assert!(s.pull(2).await.is_err(), "no second pull request");
    let pull = s.pull(1).await.unwrap();
    assert_eq!(pull.head_commit, second);
    assert_eq!(pull.issue.title, "My change");
    assert!(
        s.refs(&url, &work)
            .contains(&format!("{second}\trefs/pull/1/head"))
    );
    assert_eq!(
        s.timeline(1).await,
        vec![TimelineEvent::PullPushed {
            from: first.clone(),
            to: second.clone(),
            commits: 1
        }]
    );

    // Pushing the same commit again changes nothing.
    let out = s.push(&url, &work, &["HEAD:refs/for/main", "-o", "topic=work"]);
    out.assert_success();
    assert!(out.stderr().contains("is up to date"), "{}", out.stderr());

    // A head that does not descend from the old one needs force-push.
    s.git.run(&work, ["commit", "-q", "--amend", "-m", "three again"]);
    let third = s.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    let out = s.push(&url, &work, &["HEAD:refs/for/main", "-o", "topic=work"]);
    assert!(!out.success(), "{out:?}");
    assert!(out.stderr().contains("force-push"), "{}", out.stderr());
    assert_eq!(s.pull(1).await.unwrap().head_commit, second);
    s.push(
        &url,
        &work,
        &["HEAD:refs/for/main", "-o", "topic=work", "-o", "force-push"],
    )
    .assert_success();
    assert_eq!(s.pull(1).await.unwrap().head_commit, third);
    assert_eq!(
        s.timeline(1).await.last(),
        Some(&TimelineEvent::PullForcePushed {
            from: second,
            to: third.clone()
        })
    );

    // The topic in the reference name opens a pull request of its own; a target with a slash works.
    let out = s.push(&url, &work, &["HEAD:refs/for/main/other"]);
    out.assert_success();
    assert!(
        out.stderr().contains("Created pull request #2"),
        "{}",
        out.stderr()
    );
    assert_eq!(s.pull(2).await.unwrap().head_branch, "alice/other");
    // No topic at all: one pull request per commit (the commit id is the topic).
    s.commit(&work, "four");
    let out = s.push(&url, &work, &["HEAD:refs/for/main"]);
    out.assert_success();
    assert!(
        out.stderr().contains("Created pull request #3"),
        "{}",
        out.stderr()
    );

    // A target that does not exist, and a delete, are refused with a reason and store nothing.
    let out = s.push(&url, &work, &["HEAD:refs/for/nope", "-o", "topic=x"]);
    assert!(!out.success());
    assert!(out.stderr().contains("does not exist"), "{}", out.stderr());
    let out = s.push(&url, &work, &[":refs/for/main/other"]);
    assert!(!out.success());
    assert!(s.pull(4).await.is_err());
    assert!(!s.refs(&url, &work).contains("refs/for/"));
    // A real branch with the same name as the head name does not capture the pull request.
    let before = s.pull(1).await.unwrap().head_commit;
    s.commit(&work, "five");
    s.push(&url, &work, &["HEAD:refs/heads/alice/work"])
        .assert_success();
    assert_eq!(s.pull(1).await.unwrap().head_commit, before);
    // A branch push still goes through with the AGit push options absent.
    s.push(&url, &work, &["HEAD:refs/heads/feature"]).assert_success();
    s.server.assert_no_child_processes();
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pull_request_of_a_push_to_refs_for_can_be_merged_and_follows_the_base() {
    let Some(s) = serve().await else { return };
    let url = s.url_of("alice", "write:repository,write:issue").await;
    let work = s.local();
    s.push(&url, &work, &["main"]).assert_success();
    let one = s.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    s.git.run(&work, ["checkout", "-q", "-b", "side"]);
    let change = s.commit(&work, "two");
    s.push(&url, &work, &["HEAD:refs/for/main", "-o", "topic=t"])
        .assert_success();
    // The base moves: the pull request notices (it is tracked by its base branch).
    s.git.run(&work, ["checkout", "-q", "main"]);
    let moved = s.commit(&work, "elsewhere");
    s.push(&url, &work, &["main"]).assert_success();
    let pull = s.pull(1).await.unwrap();
    assert_eq!(pull.base_commit, moved);
    assert_eq!(pull.head_commit, change);
    assert_ne!(pull.base_commit, one);
    // Merging works as for every pull request and puts the change on main.
    let secret = s.secret("alice", "write:repository,write:issue").await;
    let alice = tokens::authenticate_token(s.server.services(), &secret)
        .await
        .unwrap();
    let merged = pulls::merge_pull_request(
        s.server.services(),
        &alice,
        pulls::MergePullRequest {
            pull: IssueRef::new(RepoRef::name("alice", "demo"), 1),
            style: Some(pulls::MergeStyle::Merge),
            title: None,
            message: None,
            delete_branch: true,
            expected_head: None,
            expected_base: None,
            override_protection: false,
        },
    )
    .await
    .unwrap();
    let after = s.pull(1).await.unwrap();
    assert_eq!(after.pull_state, pulls::PullState::Merged);
    assert!(matches!(merged, pulls::MergeOutcome::Merged(_)), "{merged:?}");
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_may_use_the_flow() {
    let Some(s) = serve().await else { return };
    let work = s.local();
    let alice = s.url_of("alice", "write:repository,write:issue").await;
    s.push(&alice, &work, &["main"]).assert_success();
    s.git.run(&work, ["checkout", "-q", "-b", "side"]);
    s.commit(&work, "two");

    // bob has no write access: the push is refused before the flow.
    let bob = s.url_of("bob", "write:repository,write:issue").await;
    let out = s.push(&bob, &work, &["HEAD:refs/for/main", "-o", "topic=t"]);
    assert!(!out.success());
    assert!(out.stderr().contains("forbidden"), "{}", out.stderr());
    assert!(s.pull(1).await.is_err());

    // With write access bob opens one under his own name, next to the same topic of alice.
    add_collaborator(
        s.server.services(),
        &Actor::System,
        AddCollaborator {
            repo: RepoRef::name("alice", "demo"),
            user: UserRef::Name("bob".into()),
            role: Role::Write,
        },
    )
    .await
    .unwrap();
    s.push(&alice, &work, &["HEAD:refs/for/main", "-o", "topic=t"])
        .assert_success();
    s.push(&bob, &work, &["HEAD:refs/for/main", "-o", "topic=t"])
        .assert_success();
    assert_eq!(s.pull(1).await.unwrap().head_branch, "alice/t");
    assert_eq!(s.pull(2).await.unwrap().head_branch, "bob/t");
    assert_eq!(
        s.pull(2)
            .await
            .unwrap()
            .issue
            .author
            .as_ref()
            .map(|a| a.name.as_str()),
        Some("bob")
    );

    // Pull requests off: refused with the reason.
    pulls::set_pull_requests_enabled(
        s.server.services(),
        &Actor::System,
        RepoRef::name("alice", "demo"),
        false,
    )
    .await
    .unwrap();
    s.commit(&work, "three");
    let out = s.push(&alice, &work, &["HEAD:refs/for/main", "-o", "topic=t"]);
    assert!(!out.success());
    assert!(!s.refs(&alice, &work).contains("refs/for/"));
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_flow_works_over_ssh_too() {
    let Some(git) = GitClient::find() else { return };
    let Some(ssh) = SshClient::find() else { return };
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
    .unwrap();
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let key = ssh.keygen("alice", "ed25519");
    ssh_keys::add_key(
        ctx,
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: key.public.clone(),
        },
    )
    .await
    .unwrap();
    let url = format!("ssh://git@{}/alice/demo.git", server.ssh_addr());
    let work = git.env().work_dir().join("work");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    let commit = |message: &str| {
        std::fs::write(work.join(format!("{message}.txt")), format!("{message}\n")).unwrap();
        git.run(&work, ["add", "-A"]);
        git.run(&work, ["commit", "-q", "-m", message]);
        git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned()
    };
    let push = |args: &[&str]| {
        git.command(&work)
            .env("GIT_SSH_COMMAND", ssh.git_ssh_command(&key))
            .args(["push", &url])
            .args(args)
            .output()
    };
    commit("one");
    push(&["main"]).assert_success();
    let first = commit("two");
    let out = push(&["HEAD:refs/for/main", "-o", "topic=viassh"]);
    out.assert_success();
    assert!(
        out.stderr().contains("Created pull request #1"),
        "{}",
        out.stderr()
    );
    let second = commit("three");
    let out = push(&["HEAD:refs/for/main", "-o", "topic=viassh"]);
    out.assert_success();
    assert!(
        out.stderr().contains("Updated pull request #1"),
        "{}",
        out.stderr()
    );
    let pull = pulls::get_pull_request(
        ctx,
        &Actor::System,
        IssueRef::new(RepoRef::name("alice", "demo"), 1),
    )
    .await
    .unwrap();
    assert_eq!(pull.head_commit, second);
    assert_ne!(pull.head_commit, first);
    let listed = git
        .command(&work)
        .env("GIT_SSH_COMMAND", ssh.git_ssh_command(&key))
        .args(["ls-remote", &url])
        .output()
        .stdout();
    assert!(!listed.contains("refs/for/"), "{listed}");
    server.assert_no_child_processes();
    server.shutdown().await;
}
