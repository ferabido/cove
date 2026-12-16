//! The tools of milestone M42 (E11.28 to E11.35) through an MCP client: auto-merge, code owners, suggested
//! changes, revert and cherry-pick, maintainer edits, merge message templates and conflict resolution.

mod support;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{Client, connect, create_token, create_user};

struct World {
    _server: TestServer,
    alice: Client,
    bob: Client,
    repo: Value,
}

async fn start() -> World {
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let alice_token = create_token(server.services(), "alice", "all").await;
    let bob_token = create_token(server.services(), "bob", "all").await;
    let alice = connect(&server.url("/mcp?toolsets=all"), Some(&alice_token)).await;
    let bob = connect(&server.url("/mcp?toolsets=all"), Some(&bob_token)).await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .clone();
    let w = World {
        _server: server,
        alice,
        bob,
        repo,
    };
    w.commit(
        "main",
        None,
        "Start",
        &[("README.md", "# app\n"), ("src/lib.rs", "one\ntwo\nthree\n")],
    )
    .await;
    w
}

impl World {
    async fn commit_as(
        &self,
        who: &Client,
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
        let done = who.call("commit_files", args).await.unwrap();
        assert_eq!(done["status"], "committed", "{done}");
        done["commit"]["commit"].as_str().unwrap().to_owned()
    }

    async fn commit(
        &self,
        branch: &str,
        start: Option<&str>,
        message: &str,
        files: &[(&str, &str)],
    ) -> String {
        self.commit_as(&self.alice, branch, start, message, files).await
    }

    async fn open(&self, head: &str) -> i64 {
        self.alice
            .call(
                "create_pull_request",
                json!({"repository": self.repo, "head": head}),
            )
            .await
            .unwrap()["number"]
            .as_i64()
            .unwrap()
    }

    fn args(&self, number: i64, extra: Value) -> Value {
        let mut args = json!({"repository": self.repo, "number": number});
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        args
    }

    async fn state_of(&self, number: i64) -> String {
        self.alice
            .call("get_pull_request", self.args(number, json!({})))
            .await
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_merge_waits_for_the_approval_and_the_check_and_can_be_cancelled() {
    let w = start().await;
    w.alice
        .call(
            "add_collaborator",
            json!({"repository": w.repo, "user": "bob", "role": "write"}),
        )
        .await
        .unwrap();
    w.alice
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "branch", "pattern": "main",
                   "required_approvals": 1, "required_contexts": ["ci/build"]}),
        )
        .await
        .unwrap();
    let head = w
        .commit("feature", Some("main"), "Feature", &[("f.txt", "f\n")])
        .await;
    let n = w.open("feature").await;

    let none = w
        .alice
        .call("get_auto_merge", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(none["scheduled"], false);
    let scheduled = w
        .alice
        .call("enable_auto_merge", w.args(n, json!({"style": "squash"})))
        .await
        .unwrap();
    assert_eq!(scheduled["status"], "scheduled", "{scheduled}");
    assert_eq!(scheduled["auto_merge"]["style"], "squash");
    assert_eq!(scheduled["auto_merge"]["blocker"], "approvals_required");
    let got = w
        .alice
        .call("get_auto_merge", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(got["scheduled"], true);

    w.bob
        .call(
            "submit_review",
            w.args(n, json!({"verdict": "approve", "body": "Fine."})),
        )
        .await
        .unwrap();
    assert_eq!(w.state_of(n).await, "open", "the check is still missing");
    let got = w
        .alice
        .call("get_auto_merge", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(got["auto_merge"]["blocker"], "status_missing");
    w.alice
        .call(
            "create_commit_status",
            json!({"repository": w.repo, "revision": head, "state": "success", "context": "ci/build"}),
        )
        .await
        .unwrap();
    assert_eq!(w.state_of(n).await, "merged");
    assert_eq!(
        w.alice
            .call("get_auto_merge", w.args(n, json!({})))
            .await
            .unwrap()["scheduled"],
        false
    );

    // A second pull request: schedule, then cancel.
    w.commit("other", Some("main"), "Other", &[("o.txt", "o\n")])
        .await;
    let m = w.open("other").await;
    w.alice
        .call("enable_auto_merge", w.args(m, json!({})))
        .await
        .unwrap();
    let cancelled = w
        .alice
        .call("cancel_auto_merge", w.args(m, json!({})))
        .await
        .unwrap();
    assert_eq!(cancelled["cancelled"], true);
    let again = w
        .alice
        .call("cancel_auto_merge", w.args(m, json!({})))
        .await
        .unwrap();
    assert_eq!(again["cancelled"], false);
}
