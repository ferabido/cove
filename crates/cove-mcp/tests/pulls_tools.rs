//! The `pulls` tools of E11.7 through an MCP client. A scripted scenario goes through the tools only:
//! commit on a branch (`commit_files`), open a pull request, read it, its commits and its diff, change it,
//! merge it; the result is what git makes of the same merge. Further tests cover the other styles, conflicts,
//! close and reopen, closing keywords and access.

mod support;

use cove_test::{GitClient, TestServer};
use serde_json::{Value, json};
use support::{Client, connect, create_token, create_user};

struct World {
    server: TestServer,
    git: GitClient,
    alice: Client,
    bob: Client,
    token: String,
    repo: Value,
}

async fn start() -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let token = create_token(server.services(), "alice", "all").await;
    let bob_token = create_token(server.services(), "bob", "all").await;
    let alice = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let bob = connect(&server.url("/mcp?toolsets=all"), Some(&bob_token)).await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap();
    let repo = repo["id"].clone();
    let w = World {
        server,
        git,
        alice,
        bob,
        token,
        repo,
    };
    w.commit(
        "main",
        None,
        "Add the calculator",
        &[("README.md", "# app\n"), ("src/lib.rs", BUGGY)],
    )
    .await;
    Some(w)
}

const BUGGY: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n";
const FIXED: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";

impl World {
    /// `commit_files` on `branch` (created at `start` when given); returns the commit.
    async fn commit(
        &self,
        branch: &str,
        start: Option<&str>,
        message: &str,
        files: &[(&str, &str)],
    ) -> String {
        let files: Vec<Value> = files
            .iter()
            .map(|(path, content)| json!({"action": "write", "path": path, "content": content}))
            .collect();
        let mut args = json!({"repository": self.repo, "branch": branch, "message": message, "files": files});
        if let Some(start) = start {
            args["create_branch"] = json!(true);
            args["start"] = json!(start);
        }
        let done = self.alice.call("commit_files", args).await.unwrap();
        assert_eq!(done["status"], "committed", "{done}");
        done["commit"]["commit"].as_str().unwrap().to_owned()
    }

    async fn open(&self, head: &str) -> Value {
        self.alice
            .call(
                "create_pull_request",
                json!({"repository": self.repo, "head": head}),
            )
            .await
            .unwrap()
    }

    fn url(&self) -> String {
        self.server.url("/alice/app.git").replacen(
            "http://",
            &format!("http://x-access-token:{}@", self.token),
            1,
        )
    }

    fn clone_dir(&self, name: &str) -> std::path::PathBuf {
        let dir = self.git.env().work_dir().join(name);
        self.git
            .run(self.git.env().work_dir(), ["clone", "-q", &self.url(), name]);
        dir
    }
}

fn confirm(number: i64) -> String {
    format!("alice/app#{number}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_request_is_opened_inspected_and_merged_through_the_tools_only() {
    let Some(w) = start().await else {
        return;
    };
    let repo = w.repo.clone();
    // Commit the fix on a branch, then more work on it.
    let first = w
        .commit("fix/add", Some("main"), "Fix add", &[("src/lib.rs", FIXED)])
        .await;
    let second = w
        .commit(
            "fix/add",
            None,
            "Document the fix",
            &[("docs/fix.md", "Fixed.\n")],
        )
        .await;

    // Open it; the title and body come from the commits.
    let opened = w.open("fix/add").await;
    assert_eq!(opened["number"], 1);
    assert_eq!(opened["state"], "open");
    assert_eq!(opened["head"]["branch"], "fix/add");
    assert_eq!(opened["head"]["commit"], second);
    assert_eq!(opened["base"]["branch"], "main");
    assert_eq!(opened["title"]["untrusted"], true);
    assert_eq!(opened["checks"], json!({"state": "none", "items": []}));
    assert_eq!(opened["reference"], "refs/pull/1/head");

    // Reading it: state, mergeability, styles, timeline. The mergeability may still be computed.
    let got = w
        .alice
        .call("get_pull_request", json!({"repository": repo, "number": 1}))
        .await
        .unwrap();
    assert_eq!(got["state"], "open");
    assert!(["checking", "mergeable"].contains(&got["mergeability"]["state"].as_str().unwrap()));
    assert_eq!(got["merge_styles"]["default"], "merge");
    assert_eq!(
        got["merge_styles"]["allowed"],
        json!(["merge", "squash", "rebase", "fast_forward_only"])
    );
    assert_eq!(got["timeline"]["items"], json!([]));

    // Its commits, newest first.
    let commits = w
        .alice
        .call(
            "list_pull_request_commits",
            json!({"repository": repo, "number": 1, "with_total": true}),
        )
        .await
        .unwrap();
    assert_eq!(commits["total"], 2);
    assert_eq!(commits["commits"][0]["id"], second);
    assert_eq!(commits["commits"][1]["id"], first);

    // The diff: statistics first, then one patch, then one commit.
    let stats = w
        .alice
        .call("get_pull_request_diff", json!({"repository": repo, "number": 1}))
        .await
        .unwrap();
    assert_eq!(stats["totals"]["files"], 2);
    assert_eq!(stats["head_commit"], second);
    assert!(
        stats["files"][0].get("hunks").is_none(),
        "statistics carry no patches"
    );
    let patch = w
        .alice
        .call(
            "get_pull_request_diff",
            json!({"repository": repo, "number": 1, "detail": "patch", "paths": ["src/lib.rs"]}),
        )
        .await
        .unwrap();
    assert_eq!(patch["files"][0]["path"], "src/lib.rs");
    assert!(
        patch["files"][0]["hunks"][0]["patch"]["text"]
            .as_str()
            .unwrap()
            .contains("+    a + b")
    );
    let one = w
        .alice
        .call(
            "get_pull_request_diff",
            json!({"repository": repo, "number": 1, "scope": "commit", "commit": first}),
        )
        .await
        .unwrap();
    assert_eq!(one["totals"]["files"], 1);
    let range = w
        .alice
        .call(
            "get_pull_request_diff",
            json!({"repository": repo, "number": 1, "scope": "range", "from": first, "to": second}),
        )
        .await
        .unwrap();
    assert_eq!(range["files"][0]["path"], "docs/fix.md");
    let foreign = w
        .alice
        .call(
            "get_pull_request_diff",
            json!({"repository": repo, "number": 1, "scope": "commit", "commit": "0".repeat(40)}),
        )
        .await
        .unwrap_err();
    assert_eq!(foreign["code"], "invalid");
    let missing = w
        .alice
        .call(
            "get_pull_request_diff",
            json!({"repository": repo, "number": 1, "scope": "range"}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "invalid");

    // Update: title, then a draft cannot be merged.
    let updated = w
        .alice
        .call(
            "update_pull_request",
            json!({"repository": repo, "number": 1, "title": "Fix the calculator", "draft": true}),
        )
        .await
        .unwrap();
    assert_eq!(updated["title"]["text"], "Fix the calculator");
    assert_eq!(updated["draft"], true);
    let draft = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 1, "confirm": confirm(1)}),
        )
        .await
        .unwrap_err();
    assert_eq!(draft["conflict"], "draft", "{draft}");
    w.alice
        .call(
            "update_pull_request",
            json!({"repository": repo, "number": 1, "draft": false}),
        )
        .await
        .unwrap();

    // The listing.
    let list = w
        .alice
        .call("list_pull_requests", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["head"], "fix/add");

    // The merge needs the confirmation.
    let unconfirmed = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 1, "confirm": "alice/app#2"}),
        )
        .await
        .unwrap_err();
    assert_eq!(unconfirmed["code"], "invalid");

    // Expected: the same merge made with git (tree equality).
    let local = w.clone_dir("expected");
    w.git.run(&local, ["fetch", "-q", "origin", "fix/add"]);
    w.git.run(
        &local,
        [
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.org",
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "x",
            "FETCH_HEAD",
        ],
    );
    let expected_tree = w.git.run(&local, ["rev-parse", "HEAD^{tree}"]).trim().to_owned();

    // Merge, with the head branch deleted.
    let merged = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 1, "style": "merge", "delete_branch": true,
                   "expected_head": second, "confirm": confirm(1)}),
        )
        .await
        .unwrap();
    assert_eq!(merged["status"], "merged", "{merged}");
    assert_eq!(merged["style"], "merge");
    assert_eq!(merged["head_branch_deleted"], true);
    assert_eq!(merged["pull_request"]["state"], "merged");
    assert_eq!(merged["pull_request"]["merge_commit"], merged["commit"]);
    let fetched = w.clone_dir("check");
    assert_eq!(
        w.git.run(&fetched, ["rev-parse", "HEAD^{tree}"]).trim(),
        expected_tree,
        "the merged tree equals the one git makes"
    );
    assert_eq!(
        w.git.run(&fetched, ["rev-parse", "HEAD"]).trim(),
        merged["commit"].as_str().unwrap()
    );
    assert!(
        w.git
            .run(&fetched, ["branch", "-r"])
            .lines()
            .all(|l| !l.contains("fix/add")),
        "the head branch is gone"
    );

    // The merged pull request: state, timeline entry, closing and reopening are refused.
    let after = w
        .alice
        .call("get_pull_request", json!({"repository": repo, "number": 1}))
        .await
        .unwrap();
    assert_eq!(after["state"], "merged");
    assert_eq!(after["mergeability"]["state"], "closed");
    let kinds: Vec<_> = after["timeline"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"pull_merged"), "{kinds:?}");
    for tool in ["close_pull_request", "reopen_pull_request"] {
        let refused = w
            .alice
            .call(tool, json!({"repository": repo, "number": 1}))
            .await
            .unwrap_err();
        assert_eq!(refused["conflict"], "merged", "{tool}");
    }
    let merged_list = w
        .alice
        .call(
            "list_pull_requests",
            json!({"repository": repo, "state": "merged"}),
        )
        .await
        .unwrap();
    assert_eq!(merged_list["items"][0]["state"], "merged");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn squash_rebase_and_fast_forward_work_and_conflicts_are_reported() {
    let Some(w) = start().await else {
        return;
    };
    let repo = w.repo.clone();
    // Squash.
    w.commit("one", Some("main"), "Add one", &[("one.txt", "1\n")])
        .await;
    w.commit("one", None, "Add one more", &[("one2.txt", "1\n")])
        .await;
    w.open("one").await;
    let squashed = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 1, "style": "squash", "confirm": confirm(1)}),
        )
        .await
        .unwrap();
    assert_eq!(squashed["style"], "squash");
    let local = w.clone_dir("squash");
    assert_eq!(
        w.git.run(&local, ["log", "-1", "--format=%s%n%b"]).trim(),
        "One (#1)\n* Add one\n* Add one more"
    );
    assert_eq!(w.git.run(&local, ["rev-list", "--count", "HEAD"]).trim(), "2");

    // Rebase (main moved in between).
    w.commit("two", Some("main"), "Add two", &[("two.txt", "2\n")])
        .await;
    w.commit("main", None, "Main moves", &[("m.txt", "m\n")]).await;
    w.open("two").await;
    let rebased = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 2, "style": "rebase", "confirm": confirm(2)}),
        )
        .await
        .unwrap();
    assert_eq!(rebased["style"], "rebase");
    let local = w.clone_dir("rebase");
    assert_eq!(w.git.run(&local, ["log", "-1", "--format=%s"]).trim(), "Add two");
    assert_eq!(
        w.git
            .run(&local, ["rev-list", "--merges", "--count", "HEAD"])
            .trim(),
        "0"
    );

    // Fast-forward only: possible only on top of the base.
    w.commit("three", Some("main"), "Add three", &[("three.txt", "3\n")])
        .await;
    w.open("three").await;
    let ff = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 3, "style": "fast_forward_only", "confirm": confirm(3)}),
        )
        .await
        .unwrap();
    assert_eq!(ff["style"], "fast_forward_only");
    assert_eq!(ff["commit"], ff["pull_request"]["head"]["commit"]);
    w.commit("four", Some("main"), "Add four", &[("four.txt", "4\n")])
        .await;
    w.commit("main", None, "Main moves again", &[("m2.txt", "m\n")])
        .await;
    w.open("four").await;
    let refused = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 4, "style": "fast_forward_only", "confirm": confirm(4)}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["conflict"], "not_fast_forward");

    // Conflicts come back as data and change nothing.
    w.commit("left", Some("main"), "Left", &[("c.txt", "left\n")])
        .await;
    w.commit("main", None, "Right", &[("c.txt", "right\n")]).await;
    w.open("left").await;
    let before = w.git.run(w.clone_dir("before"), ["rev-parse", "HEAD"]);
    let conflict = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": 5, "confirm": confirm(5)}),
        )
        .await
        .unwrap();
    assert_eq!(conflict["status"], "conflict");
    assert_eq!(conflict["conflicts"], json!(["c.txt"]));
    assert_eq!(w.git.run(w.clone_dir("after"), ["rev-parse", "HEAD"]), before);
    let pr = w
        .alice
        .call("get_pull_request", json!({"repository": repo, "number": 5}))
        .await
        .unwrap();
    assert_eq!(pr["state"], "open");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_reopen_closing_keywords_and_access() {
    let Some(w) = start().await else {
        return;
    };
    let repo = w.repo.clone();
    let issue = w
        .alice
        .call(
            "create_issue",
            json!({"repository": repo, "title": "Add is broken"}),
        )
        .await
        .unwrap();
    let number = issue["number"].as_i64().unwrap();
    w.commit("fix", Some("main"), "Fix add", &[("src/lib.rs", FIXED)])
        .await;
    let pull = w
        .alice
        .call(
            "create_pull_request",
            json!({"repository": repo, "head": "fix", "title": "Fix it", "body": format!("Fixes #{number}")}),
        )
        .await
        .unwrap();
    let pn = pull["number"].as_i64().unwrap();

    // Close, close again, reopen.
    let closed = w
        .alice
        .call("close_pull_request", json!({"repository": repo, "number": pn}))
        .await
        .unwrap();
    assert_eq!(closed["state"], "closed");
    let again = w
        .alice
        .call("close_pull_request", json!({"repository": repo, "number": pn}))
        .await
        .unwrap();
    assert_eq!(again["state"], "closed");
    let list = w
        .alice
        .call(
            "list_pull_requests",
            json!({"repository": repo, "state": "closed"}),
        )
        .await
        .unwrap();
    assert_eq!(list["items"][0]["number"], pn);
    let reopened = w
        .alice
        .call("reopen_pull_request", json!({"repository": repo, "number": pn}))
        .await
        .unwrap();
    assert_eq!(reopened["state"], "open");
    // A second open pull request with the same pair cannot be made.
    let dup = w
        .alice
        .call("create_pull_request", json!({"repository": repo, "head": "fix"}))
        .await
        .unwrap_err();
    assert_eq!(dup["conflict"], "pull_request_exists");

    // bob reads but may not merge; the merge needs write access.
    let seen = w
        .bob
        .call("get_pull_request", json!({"repository": repo, "number": pn}))
        .await
        .unwrap();
    assert_eq!(seen["state"], "open");
    let denied = w
        .bob
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": pn, "confirm": confirm(pn)}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");

    // Merging closes the issue named in the body.
    let merged = w
        .alice
        .call(
            "merge_pull_request",
            json!({"repository": repo, "number": pn, "style": "squash", "confirm": confirm(pn)}),
        )
        .await
        .unwrap();
    assert_eq!(merged["closed_issues"], json!([number]));
    let issue = w
        .alice
        .call("get_issue", json!({"repository": repo, "number": number}))
        .await
        .unwrap();
    assert_eq!(issue["state"], "closed");
}
