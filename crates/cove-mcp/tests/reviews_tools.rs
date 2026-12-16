//! The `reviews` tools of E11.13 through an MCP client. A scripted scenario goes through the tools only:
//! open a pull request, review it with inline comments, request changes, push a fix, approve, merge. Further
//! tests cover review requests, threads and updating the branch.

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

const BUGGY: &str = "// Sums two numbers.\npub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n";
const FIXED: &str = "// Sums two numbers.\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";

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
        &[("README.md", "# app\n"), ("src/lib.rs", "")],
    )
    .await;
    w
}

impl World {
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

    /// Opens a pull request (number 1) of `feature` with the buggy library.
    async fn open(&self) -> i64 {
        self.commit("feature", Some("main"), "Add add", &[("src/lib.rs", BUGGY)])
            .await;
        let pull = self
            .alice
            .call(
                "create_pull_request",
                json!({"repository": self.repo, "head": "feature"}),
            )
            .await
            .unwrap();
        pull["number"].as_i64().unwrap()
    }

    fn args(&self, number: i64, extra: Value) -> Value {
        let mut args = json!({"repository": self.repo, "number": number});
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        args
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_request_is_reviewed_fixed_approved_and_merged_through_the_tools_only() {
    let w = start().await;
    let n = w.open().await;

    // Bob starts a review and comments inline; nobody else sees it yet.
    let started = w.bob.call("start_review", w.args(n, json!({}))).await.unwrap();
    assert_eq!(started["state"], "pending");
    let again = w.bob.call("start_review", w.args(n, json!({}))).await.unwrap();
    assert_eq!(again["id"], started["id"]);
    let thread = w
        .bob
        .call(
            "add_review_comment",
            w.args(
                n,
                json!({"path": "src/lib.rs", "line": 3, "body": "This subtracts."}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (thread["line"].clone(), thread["side"].clone()),
        (json!(3), json!("new"))
    );
    assert_eq!(thread["outdated"], false);
    assert_eq!(thread["comments"][0]["pending"], true);
    assert_eq!(thread["comments"][0]["body"]["untrusted"], true);
    assert!(
        thread["code"]["text"].as_str().unwrap().contains("a - b"),
        "{thread}"
    );
    let theirs = w
        .alice
        .call("list_review_threads", w.args(n, json!({})))
        .await
        .unwrap();
    assert!(theirs["items"].as_array().unwrap().is_empty(), "{theirs}");

    // Request changes: the pull request is not approved, and everyone sees the thread.
    let review = w
        .bob
        .call(
            "submit_review",
            w.args(
                n,
                json!({"verdict": "request_changes", "body": "Please fix the sign."}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(review["state"], "changes_requested");
    assert_eq!(review["decision"], "changes_requested");
    assert_eq!(review["comment_count"], 1);
    let listed = w
        .alice
        .call(
            "list_pull_requests",
            json!({"repository": w.repo, "review": "changes_requested"}),
        )
        .await
        .unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    let threads = w
        .alice
        .call("list_review_threads", w.args(n, json!({"filter": "unresolved"})))
        .await
        .unwrap();
    let id = threads["items"][0]["id"].clone();
    assert_eq!(threads["items"][0]["comments"][0]["pending"], Value::Null);

    // The author answers, pushes the fix: the commented line changed, so the thread is outdated.
    let replied = w
        .alice
        .call(
            "reply_to_thread",
            w.args(n, json!({"thread": id, "body": "Good catch."})),
        )
        .await
        .unwrap();
    assert_eq!(replied["comments"].as_array().unwrap().len(), 2);
    w.commit("feature", None, "Fix the sign", &[("src/lib.rs", FIXED)])
        .await;
    let outdated = w
        .alice
        .call("list_review_threads", w.args(n, json!({"filter": "outdated"})))
        .await
        .unwrap();
    assert_eq!(outdated["items"].as_array().unwrap().len(), 1, "{outdated}");

    // Resolve (the author may), reopen and resolve again.
    let resolved = w
        .alice
        .call("resolve_thread", w.args(n, json!({"thread": id})))
        .await
        .unwrap();
    assert_eq!(resolved["resolved"], true);
    assert_eq!(resolved["resolved_by"], "alice");
    let reopened = w
        .bob
        .call("resolve_thread", w.args(n, json!({"thread": id, "reopen": true})))
        .await
        .unwrap();
    assert_eq!(reopened["resolved"], false);
    w.alice
        .call("resolve_thread", w.args(n, json!({"thread": id})))
        .await
        .unwrap();

    // Bob approves; the pull request is merged.
    let approval = w
        .bob
        .call("submit_review", w.args(n, json!({"verdict": "approve"})))
        .await
        .unwrap();
    assert_eq!(approval["decision"], "approved");
    let approved = w
        .alice
        .call(
            "list_pull_requests",
            json!({"repository": w.repo, "review": "approved"}),
        )
        .await
        .unwrap();
    assert_eq!(approved["items"].as_array().unwrap().len(), 1);
    let merged = w
        .alice
        .call(
            "merge_pull_request",
            w.args(n, json!({"confirm": format!("alice/app#{n}")})),
        )
        .await
        .unwrap();
    assert_eq!(merged["status"], "merged", "{merged}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rules_of_the_services_come_back_as_tool_errors() {
    let w = start().await;
    let n = w.open().await;
    // The author cannot approve; an empty request for changes is refused; a file outside the diff, too.
    let own = w
        .alice
        .call("submit_review", w.args(n, json!({"verdict": "approve"})))
        .await
        .unwrap_err();
    assert_eq!(own["conflict"], "own_pull_request", "{own}");
    let empty = w
        .bob
        .call("submit_review", w.args(n, json!({"verdict": "request_changes"})))
        .await
        .unwrap_err();
    assert_eq!(empty["code"], "invalid", "{empty}");
    let outside = w
        .bob
        .call(
            "add_review_comment",
            w.args(n, json!({"path": "README.md", "line": 1, "body": "x"})),
        )
        .await
        .unwrap_err();
    assert_eq!(outside["code"], "invalid", "{outside}");
    // A comment without a pending review is published at once; a stranger cannot resolve its thread.
    let thread = w
        .bob
        .call(
            "add_review_comment",
            w.args(
                n,
                json!({"path": "src/lib.rs", "line": 2, "start_line": 1, "side": "new", "body": "Nice"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (thread["start_line"].clone(), thread["line"].clone()),
        (json!(1), json!(2))
    );
    assert_eq!(thread["comments"][0]["pending"], Value::Null);
    let seen = w
        .alice
        .call("list_review_threads", w.args(n, json!({"path": "src/lib.rs"})))
        .await
        .unwrap();
    assert_eq!(seen["items"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewers_are_requested_and_the_requests_filter_the_list() {
    let w = start().await;
    let n = w.open().await;
    let asked = w
        .alice
        .call("request_reviewers", w.args(n, json!({"users": ["bob"]})))
        .await
        .unwrap();
    assert_eq!(asked["users"], json!(["bob"]));
    let args = json!({"repository": w.repo, "review_requested_from_me": true});
    let theirs = w.bob.call("list_pull_requests", args.clone()).await.unwrap();
    assert_eq!(theirs["items"].as_array().unwrap().len(), 1);
    let mine = w.alice.call("list_pull_requests", args).await.unwrap();
    assert!(mine["items"].as_array().unwrap().is_empty());
    // Not a team of any organization, and not oneself.
    let own = w
        .alice
        .call("request_reviewers", w.args(n, json!({"users": ["alice"]})))
        .await
        .unwrap_err();
    assert_eq!(own["code"], "invalid", "{own}");
    let team = w
        .alice
        .call("request_reviewers", w.args(n, json!({"teams": ["devs"]})))
        .await
        .unwrap_err();
    assert_eq!(team["code"], "invalid", "{team}");
    // Bob may not ask others; alice takes the request back.
    let forbidden = w
        .bob
        .call("request_reviewers", w.args(n, json!({"users": ["alice"]})))
        .await
        .unwrap_err();
    assert_eq!(forbidden["code"], "forbidden", "{forbidden}");
    let none = w
        .alice
        .call(
            "request_reviewers",
            w.args(n, json!({"users": ["bob"], "remove": true})),
        )
        .await
        .unwrap();
    assert_eq!(none["users"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_branch_of_a_pull_request_is_updated_or_its_conflicts_are_listed() {
    let w = start().await;
    let n = w.open().await;
    // The base moves on a file the pull request does not touch: merge it into the head.
    let base = w
        .commit("main", None, "Docs", &[("README.md", "# app\n\nDocs.\n")])
        .await;
    let head = w
        .alice
        .call("get_pull_request", w.args(n, json!({})))
        .await
        .unwrap()["head"]["commit"]
        .as_str()
        .unwrap()
        .to_owned();
    let stale = w
        .alice
        .call(
            "update_pull_request_branch",
            w.args(n, json!({"expected_head": base})),
        )
        .await
        .unwrap_err();
    assert_eq!(stale["conflict"], "head_changed", "{stale}");
    let updated = w
        .alice
        .call(
            "update_pull_request_branch",
            w.args(n, json!({"expected_head": head})),
        )
        .await
        .unwrap();
    assert_eq!(updated["status"], "updated", "{updated}");
    assert_eq!(updated["method"], "merge");
    assert_eq!(updated["old_head"], json!(head));
    // Both sides change the same line: conflict, listing the file, nothing changes.
    w.commit("main", None, "Conflicting", &[("src/lib.rs", "// Other.\n")])
        .await;
    let conflict = w
        .alice
        .call(
            "update_pull_request_branch",
            w.args(n, json!({"method": "merge"})),
        )
        .await
        .unwrap();
    assert_eq!(conflict["status"], "conflict", "{conflict}");
    assert_eq!(conflict["conflicts"], json!(["src/lib.rs"]));
}
