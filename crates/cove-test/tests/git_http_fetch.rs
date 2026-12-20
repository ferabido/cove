//! Smart HTTP, fetch side (E06.2): the real `git` client clones, fetches, shallow- and partial-clones
//! from a repository served by `ferabido::serve::upload_pack`, with protocol v0, v1 and v2. Private
//! repositories answer 404 to anonymous clients.

use std::path::Path;

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::{GitClient, RepoFixture, TestServer};

struct Served {
    server: TestServer,
    git: GitClient,
    /// A bare repository with the same history, to push new commits from.
    source: cove_test::FixtureRepo,
}

async fn serve(visibility: Visibility, name: &str) -> Option<Served> {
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
    .expect("create alice");
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: name.into(),
            visibility,
            ..Default::default()
        },
    )
    .await
    .expect("create the repository");
    // Populate it the way a test may: a local push into its directory.
    let source = RepoFixture::new()
        .commit("one", &[("README.md", "# demo\n")])
        .tag("v1")
        .commit("two", &[("src/main.rs", "fn main() {}\n")])
        .commit(
            "three",
            &[
                ("src/lib.rs", "pub fn f() {}\n"),
                ("big.txt", &"line\n".repeat(5000)),
            ],
        )
        .build_bare(&git, git.env().root().join("source.git"));
    let dir = cove_git::repo_path(server.data_dir().join("repos"), repo.id.get());
    git.run(source.path(), ["push", "-q", "--mirror", dir.to_str().unwrap()]);
    Some(Served { server, git, source })
}

fn count(git: &GitClient, dir: &Path, args: &[&str]) -> usize {
    git.run(dir, args).trim().parse().expect("a number")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clone_and_fetch_with_protocol_v0_v1_and_v2() {
    let Some(s) = serve(Visibility::Public, "demo").await else {
        return;
    };
    for version in ["0", "1", "2"] {
        let work = s.git.env().work_dir().join(format!("clone-v{version}"));
        let url = s.server.url("/alice/demo.git");
        let config = format!("protocol.version={version}");
        s.git.run(
            s.git.env().work_dir(),
            ["-c", &config, "clone", "-q", &url, work.to_str().unwrap()],
        );
        assert_eq!(
            count(&s.git, &work, &["rev-list", "--count", "HEAD"]),
            3,
            "v{version}"
        );
        assert_eq!(
            s.git.run(&work, ["rev-parse", "HEAD"]),
            s.source.rev_parse("main") + "\n"
        );
        assert_eq!(s.git.run(&work, ["tag"]).trim(), "v1");
        s.git.run(&work, ["fsck", "--strict"]);
    }
    s.server.assert_no_child_processes();

    // A new commit arrives in the repository, a clone fetches it.
    let work = s.git.env().work_dir().join("clone-v2");
    let dir = cove_git::repo_path(s.server.data_dir().join("repos"), 1);
    s.git.run(
        s.git.env().work_dir(),
        ["clone", "-q", s.source.path().to_str().unwrap(), "pusher"],
    );
    let pusher = s.git.env().work_dir().join("pusher");
    std::fs::write(pusher.join("new.txt"), "new\n").unwrap();
    s.git.run(&pusher, ["add", "-A"]);
    s.git.run(&pusher, ["commit", "-q", "-m", "four"]);
    s.git.run(
        &pusher,
        ["push", "-q", dir.to_str().unwrap(), "HEAD:refs/heads/main"],
    );
    s.git.run(&work, ["fetch", "-q", "origin"]);
    assert_eq!(count(&s.git, &work, &["rev-list", "--count", "origin/main"]), 4);
    s.git.run(&work, ["fsck", "--strict"]);
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_path_without_dot_git_works_too() {
    let Some(s) = serve(Visibility::Public, "demo").await else {
        return;
    };
    let work = s.git.env().work_dir().join("plain");
    s.git.run(
        s.git.env().work_dir(),
        [
            "clone",
            "-q",
            &s.server.url("/alice/demo"),
            work.to_str().unwrap(),
        ],
    );
    assert_eq!(count(&s.git, &work, &["rev-list", "--count", "HEAD"]), 3);
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shallow_clone_has_one_commit_and_can_be_deepened() {
    let Some(s) = serve(Visibility::Public, "demo").await else {
        return;
    };
    let work = s.git.env().work_dir().join("shallow");
    let url = s.server.url("/alice/demo.git");
    // `file://` style depth needs the smart protocol; over http it is the default.
    s.git.run(
        s.git.env().work_dir(),
        ["clone", "-q", "--depth", "1", &url, work.to_str().unwrap()],
    );
    assert_eq!(count(&s.git, &work, &["rev-list", "--count", "HEAD"]), 1);
    assert_eq!(
        s.git.run(&work, ["rev-parse", "--is-shallow-repository"]).trim(),
        "true"
    );
    s.git.run(&work, ["fetch", "-q", "--deepen", "1", "origin"]);
    assert_eq!(count(&s.git, &work, &["rev-list", "--count", "HEAD"]), 2);
    s.git.run(&work, ["fetch", "-q", "--unshallow", "origin"]);
    assert_eq!(count(&s.git, &work, &["rev-list", "--count", "HEAD"]), 3);
    s.git.run(&work, ["fsck", "--strict"]);
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partial_clone_leaves_blobs_out_and_fetches_them_on_demand() {
    let Some(s) = serve(Visibility::Public, "demo").await else {
        return;
    };
    let work = s.git.env().work_dir().join("partial");
    let url = s.server.url("/alice/demo.git");
    s.git.run(
        s.git.env().work_dir(),
        [
            "clone",
            "-q",
            "--no-checkout",
            "--filter=blob:none",
            &url,
            work.to_str().unwrap(),
        ],
    );
    assert_eq!(
        s.git.run(&work, ["config", "remote.origin.promisor"]).trim(),
        "true"
    );
    assert_eq!(count(&s.git, &work, &["rev-list", "--count", "HEAD"]), 3);
    // Nothing was checked out, so no blob was fetched.
    let missing = s
        .git
        .run(&work, ["rev-list", "--objects", "--missing=print", "--all"]);
    assert!(
        missing.lines().any(|l| l.starts_with('?')),
        "some blobs are missing:\n{missing}"
    );
    // A blob on demand.
    assert_eq!(s.git.run(&work, ["show", "HEAD~2:README.md"]), "# demo\n");
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_repository_asks_anonymous_clients_to_sign_in_and_opens_for_a_token() {
    let Some(s) = serve(Visibility::Private, "secret").await else {
        return;
    };
    let client = s.server.client();
    // Anonymous: 401 with a challenge (so git asks for credentials), for a missing repository too.
    for path in [
        "/alice/secret.git/info/refs?service=git-upload-pack",
        "/alice/secret/info/refs?service=git-upload-pack",
        "/alice/nothing.git/info/refs?service=git-upload-pack",
    ] {
        let response = client.get(path).await;
        response.assert_status(401);
        assert!(
            response
                .header("www-authenticate")
                .is_some_and(|h| h.starts_with("Basic "))
        );
    }
    let work = s.git.env().work_dir().join("denied");
    let out = s
        .git
        .command(s.git.env().work_dir())
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "clone",
            "-q",
            &s.server.url("/alice/secret.git"),
            work.to_str().unwrap(),
        ])
        .output();
    out.assert_failure();
    assert!(!work.exists());

    // A token over Basic auth in the URL.
    let token = tokens::create_token(
        s.server.services(),
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("alice".into())),
            name: "clone".into(),
            scopes: Scopes::parse("read:repository").expect("scopes"),
            read_only: true,
            ..Default::default()
        },
    )
    .await
    .expect("create a token");
    let url = s.server.url("/alice/secret.git").replacen(
        "http://",
        &format!("http://alice:{}@", token.secret.expose()),
        1,
    );
    let work = s.git.env().work_dir().join("allowed");
    s.git
        .command(s.git.env().work_dir())
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["clone", "-q", &url, work.to_str().unwrap()])
        .run();
    assert_eq!(count(&s.git, &work, &["rev-list", "--count", "HEAD"]), 3);
    s.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn headers_of_the_advertisement_and_the_refused_requests() {
    let Some(s) = serve(Visibility::Public, "demo").await else {
        return;
    };
    let client = s.server.client();
    let response = client
        .get("/alice/demo.git/info/refs?service=git-upload-pack")
        .await;
    response.assert_status(200);
    assert_eq!(
        response.header("content-type"),
        Some("application/x-git-upload-pack-advertisement")
    );
    assert_eq!(
        response.header("cache-control"),
        Some("no-cache, max-age=0, must-revalidate")
    );
    assert_eq!(response.header("pragma"), Some("no-cache"));
    assert!(response.text().starts_with("001e# service=git-upload-pack\n0000"));
    // Without the service parameter (dumb protocol) and for the other service: refused.
    client.get("/alice/demo.git/info/refs").await.assert_status(403);
    client
        .get("/alice/demo.git/info/refs?service=git-nothing")
        .await
        .assert_status(403);
    s.server.shutdown().await;
}
