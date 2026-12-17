//! The `issues` toolset through an MCP client (E10.9): a triage scenario and the error cases.

mod support;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

async fn start() -> (TestServer, support::Client) {
    let server = TestServer::start().await;
    for name in ["owner", "bob", "carol"] {
        create_user(server.services(), name, None, false).await;
    }
    let token = create_token(server.services(), "owner", "all").await;
    let client = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    (server, client)
}

fn numbers(list: &Value) -> Vec<i64> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["number"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn triage_scenario() {
    let (server, owner) = start().await;
    let repo = owner
        .call("create_repository", json!({"name": "site"}))
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call(
            "add_collaborator",
            json!({"repository": id, "user": "bob", "role": "write"}),
        )
        .await
        .unwrap();

    // Labels and a milestone.
    let bug = owner
        .call(
            "create_label",
            json!({"repository": id, "name": "bug", "color": "#d73a4a", "description": "Broken"}),
        )
        .await
        .unwrap();
    assert_eq!(bug["description"]["untrusted"], true);
    owner
        .call(
            "create_label",
            json!({"repository": id, "name": "prio/high", "color": "f00", "exclusive": true}),
        )
        .await
        .unwrap();
    let taken = owner
        .call(
            "create_label",
            json!({"repository": id, "name": "BUG", "color": "#fff"}),
        )
        .await
        .unwrap_err();
    assert_eq!(taken["conflict"], "name_taken");
    let updated = owner
        .call(
            "update_label",
            json!({"repository": id, "label": "bug", "color": "#ff0000"}),
        )
        .await
        .unwrap();
    assert_eq!(updated["color"], "#ff0000");
    let labels = owner
        .call("list_labels", json!({"repository": id, "limit": 1}))
        .await
        .unwrap();
    assert_eq!(labels["items"][0]["name"], "bug");
    assert!(labels["next_cursor"].is_string());

    let milestone = owner
        .call(
            "create_milestone",
            json!({"repository": id, "title": "v1", "due_at": "2030-01-01T00:00:00Z"}),
        )
        .await
        .unwrap();
    assert_eq!(milestone["state"], "open");
    let bad_date = owner
        .call(
            "create_milestone",
            json!({"repository": id, "title": "v2", "due_at": "soon"}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad_date["fields"][0]["field"], "due_at");

    // Issues: one with everything, one plain, a repeat with the same key.
    let first = owner
        .call(
            "create_issue",
            json!({"repository": id, "title": "Crash on start", "body": "It crashes, ping @bob",
                   "labels": ["bug"], "assignees": ["bob"], "milestone": "v1",
                   "idempotency_key": "k1"}),
        )
        .await
        .unwrap();
    assert_eq!(first["number"], 1);
    assert_eq!(first["title"]["untrusted"], true);
    assert_eq!(first["labels"][0]["name"], "bug");
    assert_eq!(first["assignees"][0], "bob");
    assert_eq!(first["milestone"]["title"]["text"], "v1");
    let again = owner
        .call(
            "create_issue",
            json!({"repository": id, "title": "Crash on start", "idempotency_key": "k1"}),
        )
        .await
        .unwrap();
    assert_eq!(again["number"], 1);
    owner
        .call("create_issue", json!({"repository": id, "title": "Typo in docs"}))
        .await
        .unwrap();

    // A label that does not exist and a user who cannot be assigned: nothing is opened for the first.
    let unknown = owner
        .call(
            "create_issue",
            json!({"repository": id, "title": "x", "labels": ["nope"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(unknown["fields"][0]["field"], "labels");
    assert_eq!(unknown["fields"][0]["code"], "unknown");
    let not_assignable = owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 2, "add_assignees": ["carol"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(not_assignable["fields"][0]["code"], "not_assignable");
    assert_eq!(not_assignable["fields"][0]["field"], "add_assignees");
    assert!(
        not_assignable["message"]
            .as_str()
            .unwrap()
            .contains("write access")
    );

    // Comments.
    let comment = owner
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 2, "body": "Looks trivial"}),
        )
        .await
        .unwrap();
    let comment_id = comment["id"].as_i64().unwrap();
    let edited = owner
        .call(
            "update_comment",
            json!({"repository": id, "number": 2, "comment": comment_id, "body": "Trivial fix"}),
        )
        .await
        .unwrap();
    assert_eq!(edited["body"]["text"], "Trivial fix");
    assert!(edited["edited_at"].is_string());

    // Triage with update_issue.
    let triaged = owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 2, "add_labels": ["prio/high"],
                   "add_assignees": ["bob"], "milestone": "v1", "title": "Typo in the docs"}),
        )
        .await
        .unwrap();
    assert_eq!(triaged["labels"][0]["name"], "prio/high");
    assert_eq!(triaged["milestone"]["id"], milestone["id"]);

    // Filters.
    let by_label = owner
        .call("list_issues", json!({"repository": id, "labels": ["bug"]}))
        .await
        .unwrap();
    assert_eq!(numbers(&by_label), [1]);
    let by_assignee = owner
        .call(
            "list_issues",
            json!({"repository": id, "assignee": "bob", "sort": "created", "order": "asc"}),
        )
        .await
        .unwrap();
    assert_eq!(numbers(&by_assignee), [1, 2]);
    let mentioned = owner
        .call("list_issues", json!({"repository": id, "mentioned": "bob"}))
        .await
        .unwrap();
    assert_eq!(numbers(&mentioned), [1]);
    let by_text = owner
        .call("list_issues", json!({"repository": id, "text": "typ"}))
        .await
        .unwrap();
    assert_eq!(numbers(&by_text), [2]);
    let in_milestone = owner
        .call("list_issues", json!({"repository": id, "milestone": "v1"}))
        .await
        .unwrap();
    assert_eq!(in_milestone["items"].as_array().unwrap().len(), 2);

    // get_issue: issue, participants and timeline.
    let got = owner
        .call(
            "get_issue",
            json!({"repository": id, "number": 2, "timeline_limit": 3}),
        )
        .await
        .unwrap();
    assert_eq!(got["comment_count"], 1);
    assert!(
        got["participants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "owner")
    );
    assert_eq!(got["timeline"]["items"][0]["kind"], "comment");
    assert_eq!(got["timeline"]["items"].as_array().unwrap().len(), 3);
    let rest = owner
        .call(
            "get_issue",
            json!({"repository": id, "number": 2, "timeline_cursor": got["timeline"]["next_cursor"]}),
        )
        .await
        .unwrap();
    assert!(rest["timeline"]["items"].as_array().unwrap().len() >= 2);

    // Close: with a reason, then it leaves the open list.
    let wrong_reason = owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 2, "state_reason": "duplicate"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong_reason["fields"][0]["field"], "state_reason");
    let closed = owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 2, "state": "closed", "state_reason": "not_planned"}),
        )
        .await
        .unwrap();
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["state_reason"], "not_planned");
    let open = owner
        .call("list_issues", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(numbers(&open), [1]);
    let all = owner.call("list_issues", json!({"state": "all"})).await.unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let unassigned = owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 2, "remove_assignees": ["bob"],
                   "remove_labels": ["prio/high"], "clear_milestone": true, "state": "open"}),
        )
        .await
        .unwrap();
    assert!(unassigned["assignees"].as_array().unwrap().is_empty());
    assert!(unassigned.get("milestone").is_none());

    // Milestone: close, then list by state.
    let closed_ms = owner
        .call(
            "update_milestone",
            json!({"repository": id, "milestone": "v1", "state": "closed", "title": "v1.0"}),
        )
        .await
        .unwrap();
    assert_eq!(closed_ms["state"], "closed");
    let open_ms = owner
        .call("list_milestones", json!({"repository": id, "state": "open"}))
        .await
        .unwrap();
    assert!(open_ms["items"].as_array().unwrap().is_empty());

    // Destructive tools need their confirmation.
    let wrong = owner
        .call(
            "delete_comment",
            json!({"repository": id, "number": 2, "comment": comment_id, "confirm": "0"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    owner
        .call(
            "delete_comment",
            json!({"repository": id, "number": 2, "comment": comment_id, "confirm": comment_id.to_string()}),
        )
        .await
        .unwrap();
    let wrong = owner
        .call(
            "delete_label",
            json!({"repository": id, "label": "bug", "confirm": "nope"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    owner
        .call(
            "delete_label",
            json!({"repository": id, "label": "bug", "confirm": "bug"}),
        )
        .await
        .unwrap();
    owner
        .call(
            "delete_milestone",
            json!({"repository": id, "milestone": "v1.0", "confirm": "v1.0"}),
        )
        .await
        .unwrap();
    let gone = owner
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert!(gone["labels"].as_array().unwrap().is_empty());

    // A reference shows in the timeline of the mentioned issue.
    owner
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 2, "body": "Same as #1"}),
        )
        .await
        .unwrap();
    let one = owner
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    let kinds: Vec<&str> = one["timeline"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"referenced"), "{kinds:?}");

    owner.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn access_is_enforced() {
    let (server, owner) = start().await;
    let repo = owner
        .call("create_repository", json!({"name": "secret"}))
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call("create_issue", json!({"repository": id, "title": "Private"}))
        .await
        .unwrap();
    let token = create_token(server.services(), "carol", "all").await;
    let carol = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let hidden = carol
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");
    carol.close().await;
    owner.close().await;
    server.shutdown().await;
}
