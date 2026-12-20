//! Tests of the harness itself: servers side by side, start errors, the process check, client programs,
//! repository fixtures and query budgets.

use std::io::Write;

use cove_test::{FerabidoClient, GitClient, RepoFixture, TestServer, assert_query_budget, processes};

#[tokio::test]
async fn servers_run_side_by_side_with_their_own_directories() {
    let a = TestServer::start().await;
    let b = TestServer::start().await;
    assert_ne!(a.addr(), b.addr());
    assert_ne!(a.data_dir(), b.data_dir());
    assert!(a.data_dir().starts_with(a.root()));
    for server in [&a, &b] {
        let client = server.client();
        client.get("/healthz").await.assert_status(200);
        client.get("/-/no-such-page").await.assert_status(404);
        assert!(cove_store::POSTGRES || server.data_dir().join("ferabido-cove.db").is_file());
    }
    let root = a.root().to_owned();
    a.shutdown().await;
    assert!(
        !root.exists(),
        "the temporary directory is deleted after the shutdown"
    );
    drop(b);
}

#[tokio::test]
async fn start_errors_are_returned_by_try_start() {
    let builder = TestServer::builder();
    let file = builder.root().join("not-a-directory");
    std::fs::write(&file, "x").unwrap();
    let err = builder
        .settings(|s| s.data_dir = file.clone())
        .try_start()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is not a directory"), "{err}");
}

#[tokio::test]
async fn the_server_starts_no_processes() {
    let server = TestServer::start().await;
    let client = server.client();
    for path in ["/healthz", "/", "/-/no-such-page"] {
        client.get(path).await;
    }
    assert!(
        server.child_processes().is_empty(),
        "{:?}",
        server.child_processes()
    );
    server.assert_no_child_processes();
    server.shutdown().await;
}

#[cfg(target_os = "linux")]
#[test]
fn harness_clients_are_not_reported_as_server_processes() {
    let Some(git) = GitClient::find() else { return };
    // `hash-object --stdin` waits for its input: a client process that stays alive.
    let mut running = git
        .command(git.env().work_dir())
        .args(["hash-object", "--stdin"])
        .spawn();
    let pid = running.pid();
    let all = processes::all_child_processes();
    let child = all.iter().find(|c| c.pid == pid);
    assert!(
        child.is_some(),
        "the process table misses the client {pid}: {all:?}"
    );
    assert!(child.unwrap().command.contains("hash-object"), "{all:?}");
    assert!(
        processes::unexpected_child_processes()
            .iter()
            .all(|c| c.pid != pid),
        "a harness client was reported as a process of the server"
    );

    running.stdin().unwrap().write_all(b"hello").unwrap();
    let output = running.wait();
    output.assert_success();
    assert_eq!(output.stdout().trim(), "b6fc4c620b67d95f953a5c1c1230aaab5db5a1b0");
    assert!(processes::all_child_processes().iter().all(|c| c.pid != pid));
}

#[test]
fn repo_fixture_builds_history_with_reproducible_ids() {
    let Some(git) = GitClient::find() else { return };
    let fixture = RepoFixture::new()
        .commit("Initial commit", &[("README.md", "# Demo\n")])
        .tag("v1")
        .branch("dev")
        .commit("Add code", &[("src/main.rs", "fn main() {}\n")])
        .annotated_tag("v2", "Second release")
        .checkout("main")
        .commit("Update readme", &[("README.md", "# Demo\n\nMore.\n")]);
    let root = git.env().root();
    let one = fixture.build_bare(&git, root.join("one.git"));
    let two = fixture.build_bare(&git, root.join("two.git"));

    // Same fixture, same ids.
    let refs = one.refs();
    assert_eq!(refs, two.refs());
    let names: Vec<&str> = refs.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "refs/heads/dev",
            "refs/heads/main",
            "refs/tags/v1",
            "refs/tags/v2"
        ]
    );

    // History and HEAD.
    let log = git.run(one.path(), ["log", "--format=%s", "main"]);
    assert_eq!(log, "Update readme\nInitial commit\n");
    assert_eq!(one.rev_parse("dev~1"), one.rev_parse("v1"));
    assert_eq!(git.run(one.path(), ["cat-file", "-t", "v2"]).trim(), "tag");
    assert_eq!(
        git.run(one.path(), ["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );
    assert_eq!(git.run(one.path(), ["config", "core.bare"]).trim(), "true");

    // The bare repository opens through the ferabido library as well.
    let repo = cove_git::GitRepo::open(one.path()).expect("open with cove-git");
    let library_refs: Vec<String> = repo
        .references("refs/")
        .unwrap()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(library_refs, names);
}

#[test]
fn repo_fixture_with_a_work_tree() {
    let Some(git) = GitClient::find() else { return };
    let repo = RepoFixture::new()
        .default_branch("trunk")
        .commit("One", &[("a/b/c.txt", "c\n")])
        .build(&git, git.env().work_dir().join("wt"));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a/b/c.txt")).unwrap(),
        "c\n"
    );
    assert_eq!(
        git.run(repo.path(), ["status", "--porcelain"]),
        "",
        "the work tree is clean"
    );
    assert_eq!(git.run(repo.path(), ["branch", "--show-current"]).trim(), "trunk");
}

#[test]
fn ferabido_client_runs_isolated() {
    let Some(ferabido) = FerabidoClient::find() else {
        return;
    };
    let work = ferabido.env().work_dir();
    assert!(ferabido.run(&work, ["--version"]).contains("ferabido"));
    ferabido.run(&work, ["config", "--global", "user.name", "ferabido-user"]);
    let global = std::fs::read_to_string(ferabido.env().global_config()).unwrap();
    assert!(global.contains("ferabido-user"), "{global}");
    assert_eq!(
        ferabido.run(&work, ["config", "--global", "user.name"]).trim(),
        "ferabido-user"
    );
}

#[tokio::test]
async fn query_budgets_count_store_and_http_queries() {
    let server = TestServer::start().await;
    let store = server.store();
    let total = store.query_total();
    let value = assert_query_budget(1, cove_store::meta::get(store.reader(), "nothing"))
        .await
        .unwrap();
    assert_eq!(value, None);
    assert_eq!(store.query_total(), total + 1);
    let (_, queries) = server
        .count_queries(cove_store::meta::get(store.reader(), "nothing"))
        .await;
    assert_eq!(queries, 1);
    server.shutdown().await;
}

#[tokio::test]
#[should_panic(expected = "query budget exceeded")]
async fn query_budget_violations_fail() {
    let server = TestServer::start().await;
    let store = server.store();
    assert_query_budget(1, async {
        cove_store::meta::get(store.reader(), "a").await.unwrap();
        cove_store::meta::get(store.reader(), "b").await.unwrap();
    })
    .await;
}
