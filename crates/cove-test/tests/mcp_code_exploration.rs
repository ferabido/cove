//! An agent explores the reference repository through the `code` toolset of MCP alone (E07.7): branches,
//! directories, file search, a file range, a code search, the log, a commit, its diff, a comparison and
//! blame. The budget `mcp.code_exploration` caps the time and queries of the whole script and the total
//! size of its results (the text an agent would read); every single result also stays within the tool's
//! output budget of 24 KiB. See docs/dev/budgets.md.

use cove_test::budget::BudgetHarness;
use cove_test::mcp::{self, text};
use serde_json::{Value, json};

/// The output budget of one tool call (`Budget::DEFAULT`).
const ONE_RESULT: usize = 24 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_exploration() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let m = h.reference.manifest.clone();
    // The reference repository is public: an anonymous connection reads it.
    let client = cove_test::McpClient::connect(&h.server.url("/mcp?toolsets=code"), None).await;
    let repo = json!({"owner": h.owner, "name": "reference"});

    let _total = h
        .check("mcp.code_exploration", async {
            let mut total = 0u64;
            let call = |name: &'static str, args: Value| {
                let client = &client;
                async move {
                    let result = client.call_raw(name, args).await;
                    assert_ne!(result.is_error, Some(true), "{name}: {}", text(&result));
                    let size = text(&result).len();
                    assert!(size <= ONE_RESULT, "{name} returned {size} bytes");
                    (mcp::structured(&result).clone(), size as u64)
                }
            };

            // 1. Branches and tags.
            let (branches, size) = call("list_branches", json!({"repository": repo, "limit": 20})).await;
            total += size;
            let names: Vec<&str> = branches["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["name"].as_str().unwrap())
                .collect();
            for branch in &m.branches {
                assert!(names.contains(&branch.as_str()), "{branch} in {names:?}");
            }
            total += call("list_tags", json!({"repository": repo})).await.1;

            // 2. The root, then a directory below it.
            let (root, size) = call("list_directory", json!({"repository": repo})).await;
            total += size;
            let dir = root["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["kind"] == "directory")
                .expect("a directory in the root");
            let (sub, size) = call(
                "list_directory",
                json!({"repository": repo, "path": dir["path"], "limit": 30}),
            )
            .await;
            total += size;
            assert!(!sub["entries"].as_array().unwrap().is_empty());

            // 3. Find the deep file by a part of its name.
            let base = m.deep_file.rsplit('/').next().unwrap().to_owned();
            let (found, size) = call("find_files", json!({"repository": repo, "query": base})).await;
            total += size;
            assert_eq!(found["matches"][0]["path"], m.deep_file.as_str());

            // 4. Read a range of the hot file.
            let (file, size) = call(
                "read_file",
                json!({"repository": repo, "path": m.hot_file, "start_line": 1, "end_line": 40}),
            )
            .await;
            total += size;
            assert_eq!(file["kind"], "text");
            let first = file["content"]["text"]
                .as_str()
                .unwrap()
                .lines()
                .find(|l| l.len() > 3)
                .unwrap()
                .to_owned();

            // 5. Search for a line of it.
            let query: String = first.chars().take(20).collect();
            let (hits, size) = call(
                "search_code",
                json!({"repository": repo, "query": query, "max_matches": 20}),
            )
            .await;
            total += size;
            assert!(hits["matches"].as_u64().unwrap() >= 1, "{hits}");

            // 6. The log of the hot file, a commit of it, and its changes.
            let (log, size) = call(
                "list_commits",
                json!({"repository": repo, "path": m.hot_file, "limit": 20}),
            )
            .await;
            total += size;
            let commit = log["commits"][0]["id"].as_str().unwrap().to_owned();
            assert!(log["next_cursor"].is_string(), "the hot file has a long history");
            let (page2, size) = call(
                "list_commits",
                json!({"repository": repo, "path": m.hot_file, "limit": 20, "cursor": log["next_cursor"]}),
            )
            .await;
            total += size;
            assert_eq!(page2["commits"].as_array().unwrap().len(), 20);
            total += call("get_commit", json!({"repository": repo, "rev": commit}))
                .await
                .1;
            let (stats, size) = call("get_diff", json!({"repository": repo, "rev": commit})).await;
            total += size;
            let path = stats["files"][0]["path"].as_str().unwrap().to_owned();
            total += call(
                "get_diff",
                json!({"repository": repo, "rev": commit, "detail": "patch", "paths": [path]}),
            )
            .await
            .1;

            // 7. A branch against main, and who wrote the hot file.
            let (cmp, size) = call(
                "compare_refs",
                json!({"repository": repo, "base": "main", "head": "feature/alpha/one"}),
            )
            .await;
            total += size;
            assert!(cmp["ahead"].is_u64() && cmp["behind"].is_u64(), "{cmp}");
            total += call(
                "blame_file",
                json!({"repository": repo, "path": m.hot_file, "start_line": 1, "end_line": 50}),
            )
            .await
            .1;

            (total, total)
        })
        .await;
    client.close().await;
    h.server.shutdown().await;
}
