//! The `code` toolset (E07.7) through an MCP client: every tool, its errors, paging and the shape of
//! results (untrusted content, resource links, hints).

mod support;

use cove_test::{GitClient, TestServer};
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

/// A server with `alice`'s public repository `site` (three commits on `main`, a branch `feature/x`, a
/// lightweight and an annotated tag, a binary file) and her private repository `secret`.
async fn start() -> Option<(TestServer, String)> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let token = create_token(server.services(), "alice", "all").await;
    let alice = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    for (name, visibility) in [("site", "public"), ("secret", "private")] {
        alice
            .call(
                "create_repository",
                json!({"name": name, "visibility": visibility}),
            )
            .await
            .unwrap();
        let work = git.env().work_dir();
        git.run(&work, ["init", "-q", "-b", "main", name]);
        let local = work.join(name);
        let write = |path: &str, text: &str| {
            let file = local.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write("README.md", "# site\nline two\nline three\n");
        write("src/lib.rs", "pub fn site() {}\n// needle here\n");
        write("src/util.rs", "pub fn util() {}\n");
        std::fs::write(local.join("logo.bin"), [0u8, 1, 2, 3, 0, 255]).unwrap();
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "first commit"]);
        git.run(&local, ["tag", "v1"]);
        write("README.md", "# site\nline two changed\nline three\nline four\n");
        write("docs/guide.md", "Guide\n");
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "second commit\n\nWith a body."]);
        git.run(&local, ["tag", "-a", "v2", "-m", "release two"]);
        git.run(&local, ["switch", "-q", "-c", "feature/x"]);
        write("x.txt", "on the branch\n");
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "branch work"]);
        git.run(&local, ["switch", "-q", "main"]);
        write("src/lib.rs", "pub fn site() {}\n// needle here\n// third\n");
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "third commit"]);
        let url = server.url(&format!("/alice/{name}.git")).replacen(
            "http://",
            &format!("http://x-access-token:{token}@"),
            1,
        );
        git.run(&local, ["push", "-q", &url, "main", "feature/x", "--tags"]);
    }
    alice.close().await;
    Some((server, token))
}

async fn client(server: &TestServer, token: &str) -> support::Client {
    connect(&server.url("/mcp?toolsets=code"), Some(token)).await
}

fn site() -> Value {
    json!({"owner": "alice", "name": "site"})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branches_and_tags() {
    let Some((server, token)) = start().await else {
        return;
    };
    let c = client(&server, &token).await;

    let branches = c
        .call("list_branches", json!({"repository": site(), "divergence": true}))
        .await
        .unwrap();
    let names: Vec<_> = branches["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["feature/x", "main"]);
    assert_eq!(branches["items"][1]["is_default"], true);
    assert_eq!(branches["items"][0]["ahead"], 1);
    assert_eq!(branches["items"][0]["summary"]["untrusted"], true);
    let paged = c
        .call("list_branches", json!({"repository": site(), "limit": 1}))
        .await
        .unwrap();
    let next = paged["next_cursor"].as_str().unwrap();
    let second = c
        .call(
            "list_branches",
            json!({"repository": site(), "limit": 1, "cursor": next}),
        )
        .await
        .unwrap();
    assert_eq!(second["items"][0]["name"], "main");
    let filtered = c
        .call("list_branches", json!({"repository": site(), "query": "feat"}))
        .await
        .unwrap();
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    let bad = c
        .call("list_branches", json!({"repository": site(), "cursor": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "cursor");
    let missing = c
        .call(
            "list_branches",
            json!({"repository": {"owner": "alice", "name": "nope"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");

    let tags = c.call("list_tags", json!({"repository": site()})).await.unwrap();
    let tags: Vec<_> = tags["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap().to_owned(), t["annotated"] == true))
        .collect();
    assert_eq!(tags, [("v1".to_owned(), false), ("v2".to_owned(), true)]);
    c.close().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directories_and_file_names() {
    let Some((server, token)) = start().await else {
        return;
    };
    let c = client(&server, &token).await;

    let root = c
        .call_raw(
            "list_directory",
            json!({"repository": site(), "last_commits": true}),
        )
        .await;
    let out = support::ok(&root).clone();
    assert_eq!(out["repository"], "alice/site");
    let names: Vec<_> = out["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["docs", "src", "README.md", "logo.bin"]);
    assert_eq!(out["entries"][0]["kind"], "directory");
    assert_eq!(out["total_entries"], 4);
    assert!(out["entries"][2]["last_commit"]["summary"]["untrusted"] == true);
    // The result links to the directory it lists.
    let links = serde_json::to_string(&root.content).unwrap();
    assert!(links.contains("cove://alice/site/"), "{links}");

    let sub = c
        .call(
            "list_directory",
            json!({"repository": site(), "path": "src", "rev": "feature/x"}),
        )
        .await
        .unwrap();
    assert_eq!(sub["entries"][0]["path"], "src/lib.rs");
    let paged = c
        .call("list_directory", json!({"repository": site(), "limit": 2}))
        .await
        .unwrap();
    assert!(paged["next_cursor"].is_string() && paged["hint"].is_string());
    let file = c
        .call(
            "list_directory",
            json!({"repository": site(), "path": "README.md"}),
        )
        .await
        .unwrap_err();
    assert!(file["message"].as_str().unwrap().contains("read_file"), "{file}");
    let unknown = c
        .call("list_directory", json!({"repository": site(), "rev": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(unknown["fields"][0]["field"], "rev");

    let found = c
        .call("find_files", json!({"repository": site(), "query": "gde"}))
        .await
        .unwrap();
    assert_eq!(found["matches"][0]["path"], "docs/guide.md");
    let none = c
        .call("find_files", json!({"repository": site(), "query": "zzz"}))
        .await
        .unwrap();
    assert_eq!(none["matches"].as_array().unwrap().len(), 0);
    let under = c
        .call(
            "find_files",
            json!({"repository": site(), "query": "rs", "under": "src"}),
        )
        .await
        .unwrap();
    assert_eq!(under["matches"].as_array().unwrap().len(), 2);
    c.close().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reading_files() {
    let Some((server, token)) = start().await else {
        return;
    };
    let c = client(&server, &token).await;

    let file = c
        .call("read_file", json!({"repository": site(), "path": "README.md"}))
        .await
        .unwrap();
    assert_eq!(file["kind"], "text");
    assert_eq!(file["content"]["untrusted"], true);
    assert_eq!(
        file["content"]["text"],
        "# site\nline two changed\nline three\nline four\n"
    );
    assert_eq!(
        (
            file["start_line"].as_u64(),
            file["end_line"].as_u64(),
            file["total_lines"].as_u64()
        ),
        (Some(1), Some(4), Some(4))
    );
    let range = c
        .call(
            "read_file",
            json!({"repository": site(), "path": "README.md", "start_line": 2, "end_line": 3, "rev": "main"}),
        )
        .await
        .unwrap();
    assert_eq!(range["content"]["text"], "line two changed\nline three\n");
    let old = c
        .call(
            "read_file",
            json!({"repository": site(), "path": "README.md", "rev": "v1"}),
        )
        .await
        .unwrap();
    assert_eq!(old["total_lines"], 3);
    // A small byte limit cuts the text and says where to go on.
    let cut = c
        .call(
            "read_file",
            json!({"repository": site(), "path": "README.md", "max_bytes": 10}),
        )
        .await
        .unwrap();
    assert!(cut["next_line"].is_u64(), "{cut}");
    assert!(cut["hint"].as_str().unwrap().contains("start_line"));
    let bin = c
        .call("read_file", json!({"repository": site(), "path": "logo.bin"}))
        .await
        .unwrap();
    assert_eq!(
        (bin["kind"].as_str(), bin["content"].is_null()),
        (Some("binary"), true)
    );
    let dir = c
        .call("read_file", json!({"repository": site(), "path": "src"}))
        .await
        .unwrap_err();
    assert!(
        dir["message"].as_str().unwrap().contains("list_directory"),
        "{dir}"
    );
    let out = c
        .call(
            "read_file",
            json!({"repository": site(), "path": "README.md", "start_line": 99}),
        )
        .await
        .unwrap_err();
    assert_eq!(out["fields"][0]["field"], "start_line");
    c.close().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn searching_code() {
    let Some((server, token)) = start().await else {
        return;
    };
    let c = client(&server, &token).await;

    let hit = c
        .call(
            "search_code",
            json!({"repository": site(), "query": "NEEDLE", "context": 1}),
        )
        .await
        .unwrap();
    assert_eq!(hit["status"], "complete");
    assert_eq!(hit["files"][0]["path"], "src/lib.rs");
    let snippet = hit["files"][0]["snippet"]["text"].as_str().unwrap();
    assert!(
        snippet.contains("2:// needle here") && snippet.contains("1-pub fn site"),
        "{snippet}"
    );
    assert_eq!(hit["files"][0]["snippet"]["untrusted"], true);
    let exact = c
        .call(
            "search_code",
            json!({"repository": site(), "query": "NEEDLE", "case_sensitive": true}),
        )
        .await
        .unwrap();
    assert_eq!(exact["matches"], 0);
    let regex = c
        .call("search_code", json!({"repository": site(), "query": "pub fn \\w+", "mode": "regex", "include": ["*.rs"], "max_matches": 1}))
        .await
        .unwrap();
    assert_eq!(regex["matches"], 1);
    assert!(
        regex["next_cursor"].is_string() && regex["hint"].is_string(),
        "{regex}"
    );
    let rest = c
        .call("search_code", json!({"repository": site(), "query": "pub fn \\w+", "mode": "regex", "include": ["*.rs"], "max_matches": 5, "cursor": regex["next_cursor"]}))
        .await
        .unwrap();
    assert_eq!(rest["matches"], 1);
    let bad = c
        .call(
            "search_code",
            json!({"repository": site(), "query": "(", "mode": "regex"}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "query");
    c.close().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_commits_and_blame() {
    let Some((server, token)) = start().await else {
        return;
    };
    let c = client(&server, &token).await;

    let log = c
        .call(
            "list_commits",
            json!({"repository": site(), "with_total": true, "limit": 2}),
        )
        .await
        .unwrap();
    assert_eq!(log["total"], 3);
    assert_eq!(log["commits"][0]["summary"]["text"], "third commit");
    let next = log["next_cursor"].as_str().unwrap();
    let page2 = c
        .call(
            "list_commits",
            json!({"repository": site(), "limit": 2, "cursor": next}),
        )
        .await
        .unwrap();
    assert_eq!(page2["commits"].as_array().unwrap().len(), 1);
    assert!(page2["next_cursor"].is_null());
    let touched = c
        .call("list_commits", json!({"repository": site(), "path": "README.md"}))
        .await
        .unwrap();
    assert_eq!(touched["commits"].as_array().unwrap().len(), 2);
    let branch_only = c
        .call(
            "list_commits",
            json!({"repository": site(), "rev": "feature/x", "exclude": ["main"]}),
        )
        .await
        .unwrap();
    assert_eq!(branch_only["commits"].as_array().unwrap().len(), 1);

    let id = log["commits"][1]["id"].as_str().unwrap().to_owned();
    let commit = c
        .call(
            "get_commit",
            json!({"repository": site(), "rev": id, "containing": true}),
        )
        .await
        .unwrap();
    assert_eq!(commit["message"]["text"], "second commit\n\nWith a body.\n");
    assert_eq!(commit["parents"].as_array().unwrap().len(), 1);
    let containing: Vec<_> = commit["containing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert!(
        containing.contains(&"main") && containing.contains(&"v2"),
        "{containing:?}"
    );
    let unknown = c
        .call("get_commit", json!({"repository": site(), "rev": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(unknown["fields"][0]["field"], "rev");

    let blame = c
        .call("blame_file", json!({"repository": site(), "path": "README.md"}))
        .await
        .unwrap();
    assert_eq!(blame["total_lines"], 4);
    let hunks = blame["hunks"].as_array().unwrap();
    assert_eq!(hunks.len(), 4, "{blame}");
    assert_eq!(hunks[1]["text"]["text"], "line two changed");
    assert_eq!(blame["commits"].as_array().unwrap().len(), 2);
    let part = c
        .call(
            "blame_file",
            json!({"repository": site(), "path": "README.md", "start_line": 4, "end_line": 4}),
        )
        .await
        .unwrap();
    assert_eq!(part["hunks"].as_array().unwrap().len(), 1);
    let dir = c
        .call("blame_file", json!({"repository": site(), "path": "src"}))
        .await
        .unwrap_err();
    assert_eq!(dir["fields"][0]["field"], "path");
    c.close().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn diffs_and_comparisons() {
    let Some((server, token)) = start().await else {
        return;
    };
    let c = client(&server, &token).await;

    let stats = c
        .call("get_diff", json!({"repository": site(), "rev": "v2"}))
        .await
        .unwrap();
    assert_eq!(stats["totals"]["files"], 2);
    let files: Vec<_> = stats["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["README.md", "docs/guide.md"]);
    assert!(
        stats["files"][0]["hunks"].is_null(),
        "statistics come without patches"
    );
    assert!(stats["hint"].as_str().unwrap().contains("patch"));
    let patch = c
        .call(
            "get_diff",
            json!({"repository": site(), "rev": "v2", "detail": "patch", "paths": ["README.md"]}),
        )
        .await
        .unwrap();
    let text = patch["files"][0]["hunks"][0]["patch"]["text"].as_str().unwrap();
    assert!(
        text.contains("-line two\n+line two changed") && text.contains("+line four"),
        "{text}"
    );
    assert!(
        patch["files"][0]["hunks"][0]["header"]
            .as_str()
            .unwrap()
            .starts_with("@@ -1,3 +1,4 @@")
    );
    let paged = c
        .call("get_diff", json!({"repository": site(), "rev": "v2", "files": 1}))
        .await
        .unwrap();
    let cursor = paged["next_cursor"].as_str().unwrap();
    let second = c
        .call(
            "get_diff",
            json!({"repository": site(), "rev": "v2", "files": 1, "cursor": cursor}),
        )
        .await
        .unwrap();
    assert_eq!(second["files"][0]["path"], "docs/guide.md");
    let bad = c
        .call(
            "get_diff",
            json!({"repository": site(), "rev": "v2", "parent": 3}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "parent");

    let compare = c
        .call(
            "compare_refs",
            json!({"repository": site(), "base": "main", "head": "feature/x"}),
        )
        .await
        .unwrap();
    assert_eq!(
        (compare["ahead"].as_u64(), compare["behind"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(compare["commits"][0]["summary"]["text"], "branch work");
    assert_eq!(compare["files"][0]["path"], "x.txt");
    let two = c
        .call(
            "compare_refs",
            json!({"repository": site(), "base": "v1", "mode": "two_dot"}),
        )
        .await
        .unwrap();
    assert_eq!(two["mode"], "two_dot");
    assert!(two["totals"]["files"].as_u64().unwrap() >= 2);
    let unknown = c
        .call("compare_refs", json!({"repository": site(), "base": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(unknown["code"], "invalid");
    c.close().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_repositories_stay_hidden() {
    let Some((server, token)) = start().await else {
        return;
    };
    let bob_token = create_token(server.services(), "bob", "all").await;
    let bob = client(&server, &bob_token).await;
    let secret = json!({"owner": "alice", "name": "secret"});
    for (tool, args) in [
        ("list_branches", json!({"repository": secret})),
        ("list_directory", json!({"repository": secret})),
        ("read_file", json!({"repository": secret, "path": "README.md"})),
        ("list_commits", json!({"repository": secret})),
    ] {
        assert_eq!(
            bob.call(tool, args).await.unwrap_err()["code"],
            "not_found",
            "{tool}"
        );
    }
    assert!(
        bob.call("list_branches", json!({"repository": site()}))
            .await
            .is_ok()
    );
    // Without the code toolset the tools do not exist.
    let default = connect(&server.url("/mcp?toolsets=instance"), Some(&token)).await;
    assert!(!default.tool_names().await.iter().any(|n| n == "read_file"));
    bob.close().await;
    default.close().await;
    server.shutdown().await;
}
