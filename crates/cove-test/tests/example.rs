//! The example test of the harness (E24.1, docs/dev/testing.md): state created through the services, a
//! query budget, a response asserted over HTTP, no process started by the server, and isolation of the
//! client programs from the machine's git configuration.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cove_core::users::{self, CreateUser, UserQuery};
use cove_core::{Actor, PageRequest};
use cove_test::{GitClient, TestServer, assert_query_budget};

#[tokio::test]
async fn example_state_response_query_budget_and_no_processes() {
    let server = TestServer::start().await;

    // Create state through a service, as the system (local administration).
    let alice = CreateUser {
        name: "alice".into(),
        email: "alice@example.com".into(),
        ..Default::default()
    };
    let created = users::create_user(server.services(), &Actor::System, alice)
        .await
        .unwrap();

    // Read it back as an anonymous visitor within a budget of one query (counted on this task).
    let list = users::list_users(
        server.services(),
        &Actor::Anonymous,
        UserQuery::default(),
        PageRequest::first(),
    );
    let page = assert_query_budget(1, list).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, created.id);
    assert_eq!(page.items[0].private, None, "e-mail addresses are not public");

    // A response over HTTP, with the queries the server ran for it (counted on the server's tasks).
    let client = server.client();
    let (response, queries) = server.count_queries(client.get("/healthz")).await;
    response.assert_status(200);
    assert_eq!(response.text(), "ok\n");
    assert_eq!(response.header("cache-control"), Some("no-store"));
    assert_eq!(queries, 0, "/healthz must not touch the database");

    // The server started no program.
    server.assert_no_child_processes();
    server.shutdown().await;
}

/// Inode, size and modification time of a file, or `None` when it does not exist. Only the metadata is
/// looked at: no test reads the machine's git configuration (CLAUDE.md).
#[derive(PartialEq, Eq)]
struct FileState(Option<(u64, u64, SystemTime)>);

fn state(path: &Path) -> FileState {
    use std::os::unix::fs::MetadataExt;
    FileState(
        std::fs::metadata(path)
            .ok()
            .and_then(|m| Some((m.ino(), m.len(), m.modified().ok()?))),
    )
}

/// The machine's global git configuration files: `$HOME/.gitconfig` and `$XDG_CONFIG_HOME/git/config`
/// (`~/.config/git/config` without `XDG_CONFIG_HOME`).
fn machine_git_config_files() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let mut files = Vec::new();
    if let Some(home) = home {
        files.push(home.join(".gitconfig"));
    }
    if let Some(xdg) = xdg {
        files.push(xdg.join("git/config"));
    }
    files
}

#[test]
fn example_isolation_from_the_machine_git_configuration() {
    let Some(git) = GitClient::find() else { return };
    let files = machine_git_config_files();
    let before: Vec<FileState> = files.iter().map(|f| state(f)).collect();

    // A global write and a listing of every configuration value with its origin.
    let work = git.env().work_dir();
    git.run(&work, ["config", "--global", "user.name", "x"]);
    let list = git.run(&work, ["config", "--list", "--show-origin"]);

    let root = git.env().root();
    let mut found = false;
    for line in list.lines() {
        let (origin, entry) = line
            .split_once('\t')
            .unwrap_or_else(|| panic!("unexpected line {line:?}"));
        let path = origin
            .strip_prefix("file:")
            .unwrap_or_else(|| panic!("origin {origin:?} is not a file in the temporary directory"))
            .trim_matches('"');
        assert!(
            Path::new(path).starts_with(root),
            "{origin} lies outside the temporary directory {}",
            root.display()
        );
        found |= entry == "user.name=x";
    }
    assert!(found, "user.name=x missing:\n{list}");
    let global = std::fs::read_to_string(git.env().global_config()).unwrap();
    assert!(global.contains("name = x"), "{global}");

    // The machine's files were not written (they were only read, here, for the comparison).
    let after: Vec<FileState> = files.iter().map(|f| state(f)).collect();
    for ((file, before), after) in files.iter().zip(&before).zip(&after) {
        assert!(before == after, "{} changed during the test", file.display());
    }
}
