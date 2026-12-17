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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_owners_are_listed_asked_and_enforced_by_the_protection_rule() {
    let w = start().await;
    w.alice
        .call(
            "add_collaborator",
            json!({"repository": w.repo, "user": "bob", "role": "write"}),
        )
        .await
        .unwrap();
    w.commit(
        "main",
        None,
        "Owners",
        &[("CODEOWNERS", "# who owns what\nsrc/.* @bob\ndocs/.* @alice\n")],
    )
    .await;
    w.alice
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "branch", "pattern": "main",
                   "require_code_owner_reviews": true}),
        )
        .await
        .unwrap();
    w.commit(
        "feature",
        Some("main"),
        "Change",
        &[("src/lib.rs", "pub fn f() {}\n"), ("docs/a.md", "# a\n")],
    )
    .await;
    let n = w.open("feature").await;

    let owners = w
        .alice
        .call("get_code_owners", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(owners["file"], "CODEOWNERS");
    let groups = owners["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{owners}");
    assert_eq!(groups[0]["users"][0], "bob");
    assert_eq!(groups[0]["state"], "waiting");
    assert_eq!(groups[0]["files"][0]["text"], "src/lib.rs");
    assert_eq!(groups[1]["state"], "exempt", "the author owns docs alone");

    let pull = w
        .alice
        .call("get_pull_request", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(pull["blockers"][0]["code"], "code_owner_review_required");
    assert_eq!(pull["blockers"][0]["owners"][0], "bob");

    // Bob was asked when the pull request opened; asking again changes nothing.
    let again = w
        .alice
        .call("request_code_owner_reviews", w.args(n, json!({})))
        .await
        .unwrap();
    assert!(again["users"].as_array().unwrap().is_empty(), "{again}");

    w.bob
        .call(
            "submit_review",
            w.args(n, json!({"verdict": "approve", "body": "Mine."})),
        )
        .await
        .unwrap();
    let owners = w
        .alice
        .call("get_code_owners", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(owners["groups"][0]["state"], "approved");
    assert_eq!(owners["groups"][0]["approved_by"], "bob");
    let pull = w
        .alice
        .call("get_pull_request", w.args(n, json!({})))
        .await
        .unwrap();
    assert!(pull["blockers"].as_array().is_none_or(Vec::is_empty), "{pull}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn suggestions_are_applied_in_one_commit_and_only_once() {
    let w = start().await;
    w.commit(
        "feature",
        Some("main"),
        "Change",
        &[("src/lib.rs", "one\ntwo\nthree\nfour\n")],
    )
    .await;
    let n = w.open("feature").await;
    let thread = w
        .bob
        .call(
            "add_review_comment",
            w.args(
                n,
                json!({"path": "src/lib.rs", "line": 2, "body": "Spell it:\n```suggestion\nTWO\n```"}),
            ),
        )
        .await
        .unwrap();
    let comment = &thread["comments"][0];
    assert_eq!(comment["suggestion"], true, "{thread}");
    let id = comment["id"].as_i64().unwrap();

    // Bob has no write access.
    let refused = w
        .bob
        .call("apply_suggestions", w.args(n, json!({"comment_ids": [id]})))
        .await
        .unwrap_err();
    assert!(
        ["forbidden", "not_found"].contains(&refused["code"].as_str().unwrap()),
        "{refused}"
    );

    let done = w
        .alice
        .call("apply_suggestions", w.args(n, json!({"comment_ids": [id]})))
        .await
        .unwrap();
    assert_eq!(done["applied"], 1);
    assert_eq!(done["files"][0], "src/lib.rs");
    let file = w
        .alice
        .call(
            "read_file",
            json!({"repository": w.repo, "path": "src/lib.rs", "rev": "feature"}),
        )
        .await
        .unwrap();
    assert_eq!(file["content"]["text"], "one\nTWO\nthree\nfour\n", "{file}");

    // The thread's lines changed: the same suggestion cannot be applied again.
    let again = w
        .alice
        .call("apply_suggestions", w.args(n, json!({"comment_ids": [id]})))
        .await
        .unwrap_err();
    assert_eq!(again["code"], "invalid", "{again}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commits_and_merged_pull_requests_are_picked_and_reverted_as_branches() {
    let w = start().await;
    let side = w.commit("side", Some("main"), "Add b", &[("b.txt", "b\n")]).await;
    let picked = w
        .alice
        .call(
            "cherry_pick_commit",
            json!({"repository": w.repo, "commit": side, "new_branch": "backport"}),
        )
        .await
        .unwrap();
    assert_eq!(picked["status"], "picked", "{picked}");
    assert_eq!(picked["branch"], "backport");
    assert_eq!(
        picked["pull_request"]["head"]["branch"]
            .as_str()
            .unwrap_or("backport"),
        "backport"
    );

    // Merge the pull request of `side`, then revert it.
    let n = w.open("side").await;
    // Let the mergeability job run.
    for _ in 0..50 {
        let pull = w
            .alice
            .call("get_pull_request", w.args(n, json!({})))
            .await
            .unwrap();
        if pull["mergeable"] != json!("unknown") && pull["mergeable"] != json!("checking") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    w.alice
        .call(
            "merge_pull_request",
            w.args(n, json!({"style": "squash", "confirm": format!("alice/app#{n}")})),
        )
        .await
        .unwrap();
    let reverted = w
        .alice
        .call("revert_pull_request", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(reverted["status"], "picked", "{reverted}");
    let branch = reverted["branch"].as_str().unwrap().to_owned();
    assert!(branch.starts_with("revert-"));
    let gone = w
        .alice
        .call(
            "read_file",
            json!({"repository": w.repo, "path": "b.txt", "rev": branch}),
        )
        .await
        .unwrap_err();
    assert_eq!(gone["code"], "invalid", "{gone}");

    // A revert of the commit on a branch that has it works as well.
    let refused = w
        .alice
        .call(
            "revert_commit",
            json!({"repository": w.repo, "commit": side, "onto": "backport", "open_pull_request": false,
                   "new_branch": "again"}),
        )
        .await
        .unwrap();
    assert_eq!(refused["status"], "picked", "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_is_proposed_through_a_fork_and_maintainers_may_edit_it() {
    let w = start().await;
    let proposed = w
        .bob
        .call(
            "propose_change",
            json!({"repository": w.repo, "message": "Add a note",
                   "files": [{"action": "write", "path": "NOTE.md", "content": "note\n"}]}),
        )
        .await
        .unwrap();
    assert_eq!(proposed["status"], "proposed", "{proposed}");
    assert_eq!(proposed["fork"], "bob/app");
    let branch = proposed["branch"].as_str().unwrap().to_owned();
    let n = proposed["pull_request"]["number"].as_i64().unwrap();
    assert_eq!(proposed["pull_request"]["maintainer_edits"], true);

    // Stale expectations change nothing.
    let stale = w
        .bob
        .call(
            "propose_change",
            json!({"repository": w.repo, "message": "Edit",
                   "files": [{"action": "write", "path": "README.md", "content": "x\n",
                              "expected_blob": "0000000000000000000000000000000000000000"}]}),
        )
        .await
        .unwrap();
    assert_eq!(stale["status"], "conflict", "{stale}");

    // alice owns the base repository: she edits the head branch in bob's fork.
    let edited = w
        .alice
        .call(
            "commit_files",
            json!({"repository": {"owner": "bob", "name": "app"}, "branch": branch,
                   "message": "Maintainer edit",
                   "files": [{"action": "write", "path": "NOTE.md", "content": "note, edited\n"}]}),
        )
        .await
        .unwrap();
    assert_eq!(edited["status"], "committed", "{edited}");

    // Only the author switches it; with it off the edit is refused.
    let denied = w
        .alice
        .call("set_maintainer_edits", w.args(n, json!({"allow": false})))
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden", "{denied}");
    let off = w
        .bob
        .call("set_maintainer_edits", w.args(n, json!({"allow": false})))
        .await
        .unwrap();
    assert_eq!(off["maintainer_edits"], false);
    let refused = w
        .alice
        .call(
            "commit_files",
            json!({"repository": {"owner": "bob", "name": "app"}, "branch": branch,
                   "message": "Again",
                   "files": [{"action": "write", "path": "NOTE.md", "content": "again\n"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["code"], "forbidden", "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_conflicted_files_are_listed_and_resolved() {
    let w = start().await;
    w.commit(
        "feature",
        Some("main"),
        "Feature edits",
        &[
            ("README.md", "# feature\n"),
            ("src/lib.rs", "one\nFEATURE\nthree\n"),
        ],
    )
    .await;
    let n = w.open("feature").await;
    w.commit(
        "main",
        None,
        "Main edits",
        &[("README.md", "# main\n"), ("src/lib.rs", "one\nMAIN\nthree\n")],
    )
    .await;
    let found = w
        .alice
        .call("get_merge_conflicts", w.args(n, json!({})))
        .await
        .unwrap();
    assert_eq!(found["total"], 2, "{found}");
    let files = found["files"].as_array().unwrap();
    assert_eq!(files[0]["path"], "README.md");
    assert!(
        files[1]["merged"]["text"].as_str().unwrap().contains("<<<<<<<"),
        "{found}"
    );
    let head = found["head"].as_str().unwrap().to_owned();

    // One resolution is not enough.
    let partial = w
        .alice
        .call(
            "resolve_conflicts",
            w.args(
                n,
                json!({"expected_head": head, "files": [{"path": "README.md", "choice": "base"}]}),
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(partial["code"], "conflict", "{partial}");
    // Somebody without write access cannot.
    let refused = w
        .bob
        .call(
            "resolve_conflicts",
            w.args(n, json!({"files": [{"path": "README.md", "choice": "base"}]})),
        )
        .await
        .unwrap_err();
    assert!(
        ["forbidden", "not_found"].contains(&refused["code"].as_str().unwrap()),
        "{refused}"
    );

    let done = w
        .alice
        .call(
            "resolve_conflicts",
            w.args(
                n,
                json!({"expected_head": head, "files": [
                    {"path": "README.md", "choice": "base"},
                    {"path": "src/lib.rs", "choice": "content", "content": "one\nBOTH\nthree\n"}]}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(done["files"], 2, "{done}");
    let read = |path: &str| json!({"repository": w.repo, "path": path, "rev": "feature"});
    assert_eq!(
        w.alice.call("read_file", read("src/lib.rs")).await.unwrap()["content"]["text"],
        "one\nBOTH\nthree\n"
    );
    assert_eq!(
        w.alice.call("read_file", read("README.md")).await.unwrap()["content"]["text"],
        "# main\n"
    );
}
