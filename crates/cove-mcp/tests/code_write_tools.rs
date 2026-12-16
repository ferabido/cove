//! The `code_write` tools of E07.12 through an MCP client: a scripted scenario fixes a bug through the
//! tools and the result equals the same change made with git.

mod support;

use cove_test::{GitClient, TestServer};
use serde_json::{Value, json};
use support::{Client, connect, create_token, create_user};

struct World {
    server: TestServer,
    git: GitClient,
    alice: Client,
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
    let alice = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap();
    Some(World {
        server,
        git,
        alice,
        token,
        repo,
    })
}

impl World {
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

    fn tree_of(&self, dir: &std::path::Path, rev: &str) -> String {
        self.git
            .run(dir, ["rev-parse", &format!("{rev}^{{tree}}")])
            .trim()
            .to_owned()
    }
}

const BUGGY: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n";
const FIXED: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bug_fixed_through_the_tools_equals_the_fix_made_with_git() {
    let Some(w) = start().await else {
        return;
    };
    let repo = w.repo["id"].clone();

    // The first commit fills the empty repository and creates the branch.
    let first = w
        .alice
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "Add the calculator", "files": [
                {"action": "write", "path": "README.md", "content": "# app\n"},
                {"action": "write", "path": "src/lib.rs", "content": BUGGY, "create_only": true},
            ]}),
        )
        .await
        .unwrap();
    assert_eq!(first["status"], "committed");
    assert_eq!(first["commit"]["reference"], "refs/heads/main");
    assert_eq!(first["commit"]["created_branch"], true);
    let blob = first["commit"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "src/lib.rs")
        .unwrap()["blob"]
        .as_str()
        .unwrap()
        .to_owned();
    let tip = first["commit"]["commit"].as_str().unwrap().to_owned();

    // Expected: the same fix made with git on a clone.
    let local = w.clone_dir("expected");
    std::fs::write(local.join("src/lib.rs"), FIXED).unwrap();
    w.git.run(&local, ["add", "-A"]);
    w.git.run(&local, ["commit", "-q", "-m", "Fix add"]);
    let expected_tree = w.tree_of(&local, "HEAD");
    let patch = w.git.run(&local, ["diff", "HEAD~1", "HEAD"]);

    // A stale blob is a conflict that names the path, and writes nothing.
    let stale = w
        .alice
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "x", "files": [
                {"action": "write", "path": "src/lib.rs", "content": FIXED, "expected_blob": "0".repeat(40)},
                {"action": "delete", "path": "nope.txt"},
            ]}),
        )
        .await
        .unwrap();
    assert_eq!(stale["status"], "conflict");
    let reasons: Vec<_> = stale["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, ["changed", "not_found"]);
    assert_eq!(stale["conflicts"][0]["actual_blob"], blob);

    // The fix through commit_files on a new branch.
    let fix = w
        .alice
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "fix/add", "create_branch": true, "start": "main",
                   "message": "Fix add", "files": [
                {"action": "write", "path": "src/lib.rs", "content": FIXED, "expected_blob": blob},
            ]}),
        )
        .await
        .unwrap();
    assert_eq!(fix["status"], "committed");
    assert_eq!(fix["commit"]["parent"], tip);
    // With a tip of the existing branch, a stale base is refused.
    let moved = w
        .alice
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "expected_tip": "0".repeat(40),
              "message": "x", "files": [{"action": "write", "path": "z", "content": "z"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(moved["conflict"], "branch_changed");
    assert_eq!(fix["commit"]["files"][0]["change"], "modified");

    // The same through apply_patch, checked first.
    let dry = w
        .alice
        .call(
            "apply_patch",
            json!({"repository": repo, "branch": "main", "patch": patch, "dry_run": true}),
        )
        .await
        .unwrap();
    assert_eq!(
        (dry["status"].as_str(), dry["applies_cleanly"].as_bool()),
        (Some("checked"), Some(true))
    );
    let applied = w
        .alice
        .call(
            "apply_patch",
            json!({"repository": repo, "branch": "fix/patch", "create_branch": true, "start": "main",
                   "patch": patch, "message": "Fix add"}),
        )
        .await
        .unwrap();
    assert_eq!(applied["status"], "committed");
    assert_eq!(applied["files"][0]["state"], "applied");

    // A patch that no longer applies is rejected with its hunk, and nothing moves.
    let again = w
        .alice
        .call(
            "apply_patch",
            json!({"repository": repo, "branch": "fix/patch", "patch": patch, "message": "Again"}),
        )
        .await
        .unwrap();
    assert_eq!(again["status"], "rejected");
    assert!(
        again["files"][0]["state"] == "rejected" || again["files"][0]["state"] == "failed",
        "{again}"
    );

    // Both branches hold the tree git made.
    let fetched = w.clone_dir("check");
    w.git
        .run(&fetched, ["fetch", "-q", "origin", "fix/add", "fix/patch"]);
    assert_eq!(w.tree_of(&fetched, "origin/fix/add"), expected_tree);
    assert_eq!(w.tree_of(&fetched, "origin/fix/patch"), expected_tree);
    assert_eq!(
        w.git.run(&fetched, ["rev-parse", "origin/fix/add"]).trim(),
        fix["commit"]["commit"].as_str().unwrap()
    );
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branches_and_tags_are_created_and_deleted_with_confirmation() {
    let Some(w) = start().await else {
        return;
    };
    let repo = w.repo["id"].clone();
    let first = w
        .alice
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "init", "files": [
                {"action": "write", "path": "a.txt", "content": "a\n"}]}),
        )
        .await
        .unwrap();
    let tip = first["commit"]["commit"].as_str().unwrap().to_owned();

    let branch = w
        .alice
        .call("create_branch", json!({"repository": repo, "name": "topic/one"}))
        .await
        .unwrap();
    assert_eq!(branch["reference"], "refs/heads/topic/one");
    assert_eq!(branch["commit"], tip);
    let dup = w
        .alice
        .call("create_branch", json!({"repository": repo, "name": "topic/one"}))
        .await
        .unwrap_err();
    assert_eq!(dup["code"], "conflict");
    assert_eq!(dup["conflict"], "branch_exists", "{dup}");

    let light = w
        .alice
        .call("create_tag", json!({"repository": repo, "name": "v1"}))
        .await
        .unwrap();
    assert_eq!(light["reference"], "refs/tags/v1");
    assert_eq!(light["commit"], tip);
    assert!(light.get("tag_object").is_none());
    let note = w
        .alice
        .call(
            "create_tag",
            json!({"repository": repo, "name": "v2", "target": "topic/one", "message": "Second\n"}),
        )
        .await
        .unwrap();
    assert_eq!(note["commit"], tip);
    let object = note["tag_object"].as_str().unwrap().to_owned();
    assert_ne!(object, tip);

    // The tags are what git sees.
    let local = w.clone_dir("tags");
    let tags = w.git.run(&local, ["tag", "-n1", "--list"]);
    assert!(
        tags.contains("v1") && tags.contains("v2") && tags.contains("Second"),
        "{tags}"
    );
    assert_eq!(w.git.run(&local, ["rev-parse", "v2"]).trim(), object);
    assert_eq!(w.git.run(&local, ["rev-parse", "v2^{commit}"]).trim(), tip);

    // Deleting needs the target named exactly.
    let wrong = w
        .alice
        .call(
            "delete_branch",
            json!({"repository": repo, "name": "topic/one", "confirm": "alice/app"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["code"], "invalid");
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let wrong_case = w
        .alice
        .call(
            "delete_branch",
            json!({"repository": repo, "name": "topic/one", "confirm": "alice/app:Topic/One"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong_case["fields"][0]["field"], "confirm");
    let default = w
        .alice
        .call(
            "delete_branch",
            json!({"repository": repo, "name": "main", "confirm": "alice/app:main"}),
        )
        .await
        .unwrap_err();
    assert_eq!(default["conflict"], "default_branch", "{default}");
    let stale = w
        .alice
        .call(
            "delete_branch",
            json!({"repository": repo, "name": "topic/one", "confirm": "Alice/app:topic/one", "expected_tip": "0".repeat(40)}),
        )
        .await
        .unwrap_err();
    assert_eq!(stale["conflict"], "reference_changed", "{stale}");
    let gone = w
        .alice
        .call("delete_branch", json!({"repository": repo, "name": "topic/one", "confirm": "alice/app:topic/one", "expected_tip": tip}))
        .await
        .unwrap();
    assert_eq!(gone["action"], "deleted");
    assert_eq!(gone["commit"], tip);
    let tag_gone = w
        .alice
        .call(
            "delete_tag",
            json!({"repository": repo, "name": "v2", "confirm": "alice/app:v2", "expected": object}),
        )
        .await
        .unwrap();
    assert_eq!(tag_gone["tag_object"], object);
    w.alice
        .call(
            "delete_tag",
            json!({"repository": repo, "name": "v1", "confirm": "alice/app:v1"}),
        )
        .await
        .unwrap();
    let after = w.git.run(&local, ["ls-remote", "--heads", "--tags", "origin"]);
    assert!(
        !after.contains("topic/one") && !after.contains("refs/tags/v"),
        "{after}"
    );
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writing_needs_write_access_and_a_write_scope() {
    let Some(w) = start().await else {
        return;
    };
    let repo = w.repo["id"].clone();
    let bob_token = create_token(w.server.services(), "bob", "all").await;
    let bob = connect(&w.server.url("/mcp?toolsets=all"), Some(&bob_token)).await;
    let err = bob
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "x", "files": [{"action": "write", "path": "a", "content": "a"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], "forbidden");
    let read_token = create_token(w.server.services(), "alice", "read:repository").await;
    let reader = connect(&w.server.url("/mcp?toolsets=all"), Some(&read_token)).await;
    let tools = reader.list_tools().await;
    assert!(
        tools.iter().all(|t| t.name != "commit_files"),
        "a read-only token does not see the write tools"
    );
    w.server.shutdown().await;
}
