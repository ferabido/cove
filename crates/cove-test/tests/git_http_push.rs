//! Smart HTTP, push side (E06.3) and the in-process receive hooks (E06.5): the real `git` client pushes to a
//! repository served by `ferabido::serve::receive_pack`. First push and default branch, the event with old and
//! new ids, force push, deletion, atomic pushes, push options, the size limit, refusals at the door
//! (anonymous, read-only, archived), refusals inside the push (access lost while it ran) and concurrent
//! pushes to one reference.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cove_core::events::Event;
use cove_core::repos::{self, CreateRepository, RepoRef, Role, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::{ClientOutput, EventLog, GitClient, TestServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Served {
    server: TestServer,
    git: GitClient,
    log: EventLog,
    /// Alice's token with `write:repository`.
    token: String,
}

async fn serve(name: &str, settings: impl FnOnce(&mut ferabido_cove::config::Settings)) -> Option<Served> {
    let git = GitClient::find()?;
    let log = EventLog::new();
    let server = TestServer::builder()
        .settings(settings)
        .event_log(&log)
        .start()
        .await;
    let ctx = server.services();
    for user in ["alice", "bob"] {
        users::create_user(
            ctx,
            &Actor::System,
            CreateUser {
                name: user.into(),
                email: format!("{user}@example.org"),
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
            name: name.into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .expect("create the repository");
    let token = token(&server, "alice", "write:repository", false).await;
    Some(Served {
        server,
        git,
        log,
        token,
    })
}

async fn token(server: &TestServer, user: &str, scopes: &str, read_only: bool) -> String {
    tokens::create_token(
        server.services(),
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(user.into())),
            name: format!("{user}-{scopes}-{read_only}-{}", scopes.len()),
            scopes: Scopes::parse(scopes).expect("scopes"),
            read_only,
            ..Default::default()
        },
    )
    .await
    .expect("create a token")
    .secret
    .expose()
    .to_owned()
}

impl Served {
    /// The URL of alice's repository with credentials in it.
    fn url_as(&self, user: &str, token: &str, repo: &str) -> String {
        self.server.url(&format!("/alice/{repo}.git")).replacen(
            "http://",
            &format!("http://{user}:{token}@"),
            1,
        )
    }

    fn url(&self, repo: &str) -> String {
        self.url_as("alice", &self.token, repo)
    }

    /// A new local repository on `branch` with one commit.
    fn local(&self, name: &str, branch: &str) -> PathBuf {
        let dir = self.git.env().work_dir().join(name);
        self.git.run(
            self.git.env().work_dir(),
            ["init", "-q", "-b", branch, dir.to_str().unwrap()],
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

    fn push<'a>(&self, dir: &Path, url: &str, args: impl IntoIterator<Item = &'a str>) -> ClientOutput {
        self.git.command(dir).args(["push", url]).args(args).output()
    }

    /// The default branch and the emptiness as the database knows them.
    async fn repository(&self, name: &str) -> cove_core::repos::Repository {
        repos::get_repository(
            self.server.services(),
            &Actor::System,
            RepoRef::name("alice", name),
        )
        .await
        .expect("get the repository")
    }

    /// The references of the repository as the git client sees them over HTTP.
    fn ls_remote(&self, repo: &str) -> Vec<(String, String)> {
        let out = self
            .git
            .run(self.git.env().work_dir(), ["ls-remote", &self.url(repo)]);
        out.lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(id, name)| (name.to_owned(), id.to_owned()))
            .collect()
    }

    fn pushed(&self) -> Vec<cove_core::events::RepositoryPushed> {
        self.log
            .of_kind("repository.pushed")
            .into_iter()
            .map(|e| match e.event {
                Event::RepositoryPushed(p) => p,
                other => panic!("{other:?}"),
            })
            .collect()
    }
}

fn find<'a>(refs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    refs.iter().find(|(n, _)| n == name).map(|(_, id)| id.as_str())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_push_sets_head_and_the_event_carries_old_and_new_ids() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    assert!(s.repository("demo").await.empty);
    // The repository's default branch is `main`; the pusher has `trunk` only.
    let work = s.local("work", "trunk");
    let head = s.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    let out = s.push(&work, &s.url("demo"), ["trunk"]);
    out.assert_success();
    // The repository URL is printed to the client.
    let expected = format!("remote: repository: {}", s.server.url("/alice/demo.git"));
    assert!(out.stderr().contains(&expected), "{}", out.stderr());

    let repo = s.repository("demo").await;
    assert_eq!(repo.default_branch, "trunk");
    assert!(!repo.empty);
    assert!(repo.git_size > 0);
    let row = cove_store::repos::get(s.server.store().reader(), repo.id)
        .await
        .unwrap()
        .unwrap();
    assert!(row.pushed_at.is_some());

    let events = s.pushed();
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!((event.owner, event.name.as_str()), (repo.owner.id, "demo"));
    assert_eq!(event.default_branch.as_deref(), Some("trunk"));
    assert_eq!(event.refs.len(), 1);
    assert_eq!(event.refs[0].name, "refs/heads/trunk");
    assert_eq!(event.refs[0].old, None);
    assert_eq!(event.refs[0].new.as_deref(), Some(head.as_str()));
    let envelope = &s.log.of_kind("repository.pushed")[0];
    assert!(matches!(envelope.actor, cove_core::ActorRef::Token { .. }));

    // A clone checks out the branch HEAD names.
    let clone = s.git.env().work_dir().join("clone");
    s.git.run(
        s.git.env().work_dir(),
        ["clone", "-q", &s.url("demo"), clone.to_str().unwrap()],
    );
    assert_eq!(s.git.run(&clone, ["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(s.git.run(&clone, ["branch", "--show-current"]).trim(), "trunk");
    s.git.run(&clone, ["fsck", "--strict"]);
    s.server.assert_no_child_processes();
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_push_with_the_default_branch_keeps_it_and_prefers_it_among_several() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "zeta");
    s.git.run(&work, ["branch", "alpha"]);
    s.git.run(&work, ["branch", "main"]);
    s.push(&work, &s.url("demo"), ["zeta", "alpha", "main"])
        .assert_success();
    // `main` is among the pushed branches, so it stays the default whatever the order was.
    assert_eq!(s.repository("demo").await.default_branch, "main");
    assert_eq!(s.pushed()[0].default_branch, None);

    // Without `main`, the first branch of the push wins.
    let Some(t) = serve("other", |_| {}).await else {
        return;
    };
    let work = t.local("work", "zeta");
    t.git.run(&work, ["branch", "alpha"]);
    t.push(&work, &t.url("other"), ["zeta", "alpha"]).assert_success();
    assert_eq!(t.repository("other").await.default_branch, "zeta");
    // A later push of another branch leaves the default alone.
    t.git.run(&work, ["branch", "beta"]);
    t.push(&work, &t.url("other"), ["beta"]).assert_success();
    assert_eq!(t.repository("other").await.default_branch, "zeta");
    assert_eq!(t.pushed()[1].default_branch, None);
    s.server.shutdown().await;
    t.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pushes_update_force_push_tags_and_delete_branches() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "main");
    let one = s.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    s.push(&work, &s.url("demo"), ["main"]).assert_success();
    let two = s.commit(&work, "two");
    s.git.run(&work, ["tag", "-a", "v1", "-m", "release"]);
    s.push(&work, &s.url("demo"), ["main", "v1"]).assert_success();
    let remote = s.ls_remote("demo");
    assert_eq!(find(&remote, "refs/heads/main"), Some(two.as_str()));
    assert!(find(&remote, "refs/tags/v1").is_some());

    let events = s.pushed();
    assert_eq!(events.len(), 2);
    let main = events[1]
        .refs
        .iter()
        .find(|r| r.name == "refs/heads/main")
        .unwrap();
    assert_eq!(
        (main.old.as_deref(), main.new.as_deref()),
        (Some(one.as_str()), Some(two.as_str()))
    );
    assert!(
        events[1]
            .refs
            .iter()
            .any(|r| r.name == "refs/tags/v1" && r.old.is_none())
    );

    // A rewrite is refused without force, accepted with it.
    s.git.run(&work, ["reset", "-q", "--hard", &one]);
    let three = s.commit(&work, "three");
    let refused = s.push(&work, &s.url("demo"), ["main"]);
    refused.assert_failure();
    assert!(refused.stderr().contains("rejected"), "{}", refused.stderr());
    s.push(&work, &s.url("demo"), ["--force", "main"])
        .assert_success();
    assert_eq!(
        find(&s.ls_remote("demo"), "refs/heads/main"),
        Some(three.as_str())
    );
    let forced = s.pushed().pop().unwrap();
    assert_eq!(
        (forced.refs[0].old.as_deref(), forced.refs[0].new.as_deref()),
        (Some(two.as_str()), Some(three.as_str()))
    );

    // Deleting a branch.
    s.git.run(&work, ["branch", "feature"]);
    s.push(&work, &s.url("demo"), ["feature"]).assert_success();
    assert!(find(&s.ls_remote("demo"), "refs/heads/feature").is_some());
    s.push(&work, &s.url("demo"), ["--delete", "feature"])
        .assert_success();
    assert!(find(&s.ls_remote("demo"), "refs/heads/feature").is_none());
    let deleted = s.pushed().pop().unwrap();
    assert_eq!(deleted.refs[0].name, "refs/heads/feature");
    assert_eq!(deleted.refs[0].old.as_deref(), Some(three.as_str()));
    assert_eq!(deleted.refs[0].new, None);

    // What arrived is whole.
    let clone = s.git.env().work_dir().join("clone");
    s.git.run(
        s.git.env().work_dir(),
        ["clone", "-q", &s.url("demo"), clone.to_str().unwrap()],
    );
    s.git.run(&clone, ["fsck", "--strict"]);
    s.server.assert_no_child_processes();
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_atomic_push_changes_all_references_or_none() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "main");
    s.git.run(&work, ["branch", "dir"]);
    s.push(&work, &s.url("demo"), ["main", "dir"]).assert_success();
    let before = s.ls_remote("demo");
    let events = s.pushed().len();

    // `dir/sub` cannot be created while the branch `dir` exists: the server refuses that reference. The
    // atomic push takes `fine` down with it, the plain push does not.
    s.git.run(&work, ["branch", "fine"]);
    s.git.run(&work, ["branch", "sub-src"]);
    let url = s.url("demo");
    let atomic = s.push(&work, &url, ["--atomic", "fine", "sub-src:refs/heads/dir/sub"]);
    atomic.assert_failure();
    assert_eq!(s.ls_remote("demo"), before, "{}", atomic.stderr());
    assert_eq!(s.pushed().len(), events);

    let plain = s.push(&work, &url, ["fine", "sub-src:refs/heads/dir/sub"]);
    plain.assert_failure();
    let after = s.ls_remote("demo");
    assert!(find(&after, "refs/heads/fine").is_some(), "{}", plain.stderr());
    assert!(find(&after, "refs/heads/dir/sub").is_none());
    let event = s.pushed().pop().unwrap();
    assert_eq!(event.refs.len(), 1, "only what changed is published: {event:?}");
    assert_eq!(event.refs[0].name, "refs/heads/fine");
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_options_reach_the_hooks() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "main");
    s.push(
        &work,
        &s.url("demo"),
        ["-o", "topic=x y", "-o", "ci.skip", "main"],
    )
    .assert_success();
    assert_eq!(s.pushed()[0].push_options, ["topic=x y", "ci.skip"]);
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_oversized_push_is_refused_with_a_readable_message() {
    let Some(s) = serve("demo", |s| s.git.max_push_bytes = 64 * 1024).await else {
        return;
    };
    let work = s.local("work", "main");
    // Incompressible data, so the pack is as big as the file.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let noise: Vec<u8> = (0..300_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect();
    std::fs::write(work.join("big.bin"), noise).unwrap();
    s.git.run(&work, ["add", "-A"]);
    s.git.run(&work, ["commit", "-q", "-m", "big"]);
    let out = s.push(&work, &s.url("demo"), ["main"]);
    out.assert_failure();
    assert!(
        out.stderr()
            .contains("remote: fatal: pack exceeds maximum allowed size (64.00 KiB)"),
        "{}",
        out.stderr()
    );
    assert!(s.ls_remote("demo").is_empty());
    assert!(s.pushed().is_empty());
    // A small push still works.
    let small = s.local("small", "main");
    s.push(&small, &s.url("demo"), ["main"]).assert_success();
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusals_at_the_door_anonymous_read_only_and_archived() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "main");
    let client = s.server.client();
    let advert = "/alice/demo.git/info/refs?service=git-receive-pack";

    // Anonymous: 401 with a challenge; the client does not push.
    let response = client.get(advert).await;
    response.assert_status(401);
    assert!(
        response
            .header("www-authenticate")
            .is_some_and(|h| h.starts_with("Basic "))
    );
    let anonymous = s.push(&work, &s.server.url("/alice/demo.git"), ["main"]);
    anonymous.assert_failure();

    // A read scope, a read-only token and a collaborator with the read role.
    let read = token(&s.server, "alice", "read:repository", false).await;
    let ro = token(&s.server, "alice", "write:repository", true).await;
    for secret in [&read, &ro] {
        s.push(&work, &s.url_as("alice", secret, "demo"), ["main"])
            .assert_failure();
    }
    cove_core::collaborators::add_collaborator(
        s.server.services(),
        &Actor::System,
        cove_core::collaborators::AddCollaborator {
            repo: RepoRef::name("alice", "demo"),
            user: UserRef::Name("bob".into()),
            role: Role::Read,
        },
    )
    .await
    .unwrap();
    let bob = token(&s.server, "bob", "write:repository", false).await;
    let refused = s.push(&work, &s.url_as("bob", &bob, "demo"), ["main"]);
    refused.assert_failure();
    assert!(s.ls_remote("demo").is_empty());

    // Archived: refused for the owner too.
    repos::archive_repository(
        s.server.services(),
        &Actor::System,
        RepoRef::name("alice", "demo"),
    )
    .await
    .unwrap();
    s.push(&work, &s.url("demo"), ["main"]).assert_failure();
    assert!(s.ls_remote("demo").is_empty());
    assert!(s.pushed().is_empty());
    s.server.shutdown().await;
}

/// The request body of a push that creates `refs/heads/new` with the commits of `dir`: the command, a
/// flush and a pack made by the client.
fn push_request(git: &GitClient, dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let id = git.run(dir, ["rev-parse", "HEAD"]).trim().to_owned();
    let pack = git
        .command(dir)
        .args(["pack-objects", "--revs", "--stdout", "-q"])
        .stdin(b"HEAD\n".to_vec())
        .output();
    pack.assert_success();
    let command = format!(
        "{} {id} refs/heads/new\0 report-status side-band-64k\n",
        "0".repeat(40)
    );
    let mut head = format!("{:04x}{command}", command.len() + 4).into_bytes();
    head.extend_from_slice(b"0000");
    (head, pack.stdout_bytes().to_vec())
}

/// Sends a push by hand: the first part, then `between` runs (the test changes the world while the push
/// is in flight), then the rest. Returns the whole response.
async fn raw_push<F: std::future::Future<Output = ()>>(
    s: &Served,
    token: &str,
    first: &[u8],
    rest: &[u8],
    between: F,
) -> String {
    let mut stream = tokio::net::TcpStream::connect(s.server.addr()).await.unwrap();
    let length = first.len() + rest.len();
    let head = format!(
        "POST /alice/demo.git/git-receive-pack HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/x-git-receive-pack-request\r\nContent-Length: {length}\r\n\
         Connection: close\r\n\r\n",
        s.server.addr()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(first).await.unwrap();
    stream.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    between.await;
    stream.write_all(rest).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), stream.read_to_end(&mut response))
        .await
        .expect("the server answers")
        .unwrap();
    String::from_utf8_lossy(&response).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_lost_while_the_push_runs_is_refused_with_a_message() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "main");
    let (first, pack) = push_request(&s.git, &work);
    let (head, tail) = pack.split_at(pack.len() / 2);
    let mut first_part = first.clone();
    first_part.extend_from_slice(head);
    let ctx = s.server.services();

    // The repository is archived after the push started.
    let response = raw_push(&s, &s.token, &first_part, tail, async {
        repos::archive_repository(ctx, &Actor::System, RepoRef::name("alice", "demo"))
            .await
            .unwrap();
    })
    .await;
    assert!(response.contains("the repository is archived"), "{response}");
    assert!(response.contains("ng refs/heads/new"), "{response}");
    assert!(s.ls_remote("demo").is_empty());
    repos::unarchive_repository(ctx, &Actor::System, RepoRef::name("alice", "demo"))
        .await
        .unwrap();

    // Bob may write as a collaborator; his role is lowered after the push started.
    cove_core::collaborators::add_collaborator(
        ctx,
        &Actor::System,
        cove_core::collaborators::AddCollaborator {
            repo: RepoRef::name("alice", "demo"),
            user: UserRef::Name("bob".into()),
            role: Role::Write,
        },
    )
    .await
    .unwrap();
    let bob = token(&s.server, "bob", "write:repository", false).await;
    let response = raw_push(&s, &bob, &first_part, tail, async {
        cove_core::collaborators::set_collaborator_role(
            ctx,
            &Actor::System,
            cove_core::collaborators::SetCollaboratorRole {
                repo: RepoRef::name("alice", "demo"),
                user: UserRef::Name("bob".into()),
                role: Role::Read,
            },
        )
        .await
        .unwrap();
    })
    .await;
    assert!(response.contains("you have no write access"), "{response}");
    assert!(s.ls_remote("demo").is_empty());
    assert!(s.pushed().is_empty());

    // Control: the same request without interference is accepted and recorded.
    let response = raw_push(&s, &s.token, &first_part, tail, async {}).await;
    assert!(response.contains("ok refs/heads/new"), "{response}");
    assert_eq!(s.pushed().len(), 1);
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pushes_to_one_reference_have_one_winner() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    for round in 0..4 {
        let a = s.local(&format!("a{round}"), "main");
        let b = s.local(&format!("b{round}"), "main");
        let ida = s.commit(&a, &format!("from-a-{round}"));
        let idb = s.commit(&b, &format!("from-b-{round}"));
        let target = format!("main:refs/heads/race{round}");
        let url = s.url("demo");
        let spawn = |dir: &Path| s.git.command(dir).args(["push", "-q", &url, &target]).spawn();
        let (ra, rb) = (spawn(&a), spawn(&b));
        let (oa, ob) = (ra.wait(), rb.wait());
        assert!(
            oa.success() != ob.success(),
            "exactly one push wins:\n{}\n{}",
            oa.stderr(),
            ob.stderr()
        );
        let winner = if oa.success() { ida } else { idb };
        assert_eq!(
            find(&s.ls_remote("demo"), &format!("refs/heads/race{round}")),
            Some(winner.as_str())
        );
    }
    s.server.assert_no_child_processes();
    s.server.shutdown().await;
}

/// The same incompressible bytes as a file of the working tree.
fn write_noise(work: &Path, name: &str, size: usize) {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let noise: Vec<u8> = (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect();
    std::fs::write(work.join(name), noise).unwrap();
}

async fn set_limits(s: &Served, update: cove_core::instance::UpdateInstanceSettings) {
    cove_core::instance::update_instance_settings(s.server.services(), &Actor::System, update)
        .await
        .unwrap();
}

/// E14.14: a file over the limit refuses the whole push, in the pre-receive hook, naming the size.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_over_the_limit_refuses_the_push() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "main");
    write_noise(&work, "big.bin", 1_500_000);
    s.git.run(&work, ["add", "-A"]);
    s.git.run(&work, ["commit", "-q", "-m", "big"]);
    set_limits(
        &s,
        cove_core::instance::UpdateInstanceSettings {
            max_push_file_size_mb: Some(1),
            ..Default::default()
        },
    )
    .await;
    let out = s.push(&work, &s.url("demo"), ["main"]);
    out.assert_failure();
    assert!(
        out.stderr().contains("over the limit of 1 MB per file"),
        "{}",
        out.stderr()
    );
    assert!(s.ls_remote("demo").is_empty(), "nothing was stored");
    assert!(s.pushed().is_empty());
    // A smaller file passes, and so does the same file once the limit is higher or gone.
    let small = s.local("small", "main");
    s.push(&small, &s.url("demo"), ["main"]).assert_success();
    set_limits(
        &s,
        cove_core::instance::UpdateInstanceSettings {
            max_push_file_size_mb: Some(2),
            ..Default::default()
        },
    )
    .await;
    s.push(&work, &s.url("demo"), ["+main"]).assert_success();
    // A file that is in the repository already does not block pushes that build on it.
    set_limits(
        &s,
        cove_core::instance::UpdateInstanceSettings {
            max_push_file_size_mb: Some(1),
            ..Default::default()
        },
    )
    .await;
    s.commit(&work, "next");
    s.push(&work, &s.url("demo"), ["main"]).assert_success();
    s.server.shutdown().await;
}

/// E14.14: over its size limit a repository takes no more pushes, but still lets references be deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repository_over_its_size_limit_takes_no_more_pushes() {
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let work = s.local("work", "main");
    write_noise(&work, "big.bin", 1_500_000);
    s.git.run(&work, ["add", "-A"]);
    s.git.run(&work, ["commit", "-q", "-m", "big"]);
    s.push(&work, &s.url("demo"), ["main"]).assert_success();
    s.push(&work, &s.url("demo"), ["main:extra"]).assert_success();
    assert!(s.repository("demo").await.git_size > 1_000_000);

    // The limit of the instance, and the smaller limit of the repository itself.
    for (instance_mb, repository_mb) in [(1, 0), (0, 1), (5, 1)] {
        set_limits(
            &s,
            cove_core::instance::UpdateInstanceSettings {
                max_repository_size_mb: Some(instance_mb),
                ..Default::default()
            },
        )
        .await;
        repos::update_repository_features(
            s.server.services(),
            &Actor::System,
            RepoRef::name("alice", "demo"),
            repos::UpdateRepositoryFeatures {
                size_limit_mb: Some(repository_mb),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        s.commit(&work, &format!("more-{instance_mb}-{repository_mb}"));
        let out = s.push(&work, &s.url("demo"), ["main"]);
        out.assert_failure();
        assert!(
            out.stderr().contains("the repository is over its size limit"),
            "{instance_mb}/{repository_mb}: {}",
            out.stderr()
        );
    }
    // Deleting a branch is always allowed.
    s.push(&work, &s.url("demo"), [":extra"]).assert_success();
    // Without limits pushes work again.
    set_limits(
        &s,
        cove_core::instance::UpdateInstanceSettings {
            max_repository_size_mb: Some(0),
            ..Default::default()
        },
    )
    .await;
    repos::update_repository_features(
        s.server.services(),
        &Actor::System,
        RepoRef::name("alice", "demo"),
        repos::UpdateRepositoryFeatures {
            size_limit_mb: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    s.push(&work, &s.url("demo"), ["main"]).assert_success();
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_rule_refuses_a_push_and_a_push_option_lets_it_pass() {
    use cove_core::push_rules::{self, CreatePushRule, RuleAction};
    let Some(s) = serve("demo", |_| {}).await else {
        return;
    };
    let ctx = s.server.services();
    let rule = |glob: &str, actions: Vec<RuleAction>, option: Option<&str>, repository: Option<RepoRef>| {
        CreatePushRule {
            repository,
            name: None,
            ref_glob: glob.into(),
            actions,
            require_push_option: option.map(str::to_owned),
            message: Some("frozen".into()),
        }
    };
    push_rules::create_push_rule(ctx, &Actor::System, rule("refs/heads/frozen", vec![], None, None))
        .await
        .unwrap();
    push_rules::create_push_rule(
        ctx,
        &Actor::System,
        rule(
            "refs/tags/*",
            vec![RuleAction::Delete],
            Some("confirm-delete"),
            Some(RepoRef::name("alice", "demo")),
        ),
    )
    .await
    .unwrap();
    let work = s.local("work", "main");
    s.push(&work, &s.url("demo"), ["main"]).assert_success();
    s.git.run(&work, ["branch", "frozen"]);
    let out = s.push(&work, &s.url("demo"), ["frozen"]);
    out.assert_failure();
    assert!(out.stderr().contains("refused by push rule"), "{}", out.stderr());
    assert!(out.stderr().contains("frozen"), "{}", out.stderr());
    assert!(find(&s.ls_remote("demo"), "refs/heads/frozen").is_none());

    s.git.run(&work, ["tag", "v1"]);
    s.push(&work, &s.url("demo"), ["v1"]).assert_success();
    let out = s.push(&work, &s.url("demo"), [":refs/tags/v1"]);
    out.assert_failure();
    assert!(out.stderr().contains("-o confirm-delete"), "{}", out.stderr());
    s.push(&work, &s.url("demo"), ["-o", "confirm-delete", ":refs/tags/v1"])
        .assert_success();
    assert!(find(&s.ls_remote("demo"), "refs/tags/v1").is_none());
    s.server.shutdown().await;
}
