//! Reactions, pins, locks, due dates and organization labels through an MCP client (E10.15, E10.16,
//! E10.21).

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn start() -> (TestServer, support::Client, support::Client) {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner_token = create_token(server.services(), "owner", "all").await;
    let bob_token = create_token(server.services(), "bob", "all").await;
    let owner = connect(&server.url("/mcp?toolsets=all"), Some(&owner_token)).await;
    let bob = connect(&server.url("/mcp?toolsets=all"), Some(&bob_token)).await;
    (server, owner, bob)
}

#[tokio::test]
async fn reactions() {
    let (_server, owner, bob) = start().await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call("create_issue", json!({"repository": id, "title": "One"}))
        .await
        .unwrap();
    let comment = owner
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 1, "body": "hello"}),
        )
        .await
        .unwrap();
    let comment = comment["id"].as_i64().unwrap();

    let added = bob
        .call(
            "add_reaction",
            json!({"repository": id, "number": 1, "reaction": "+1"}),
        )
        .await
        .unwrap();
    assert_eq!(added["reactions"][0]["reaction"], "+1");
    assert_eq!(added["reactions"][0]["count"], 1);
    assert_eq!(added["reactions"][0]["reacted"], true);
    assert_eq!(added["reactions"][0]["users"][0], "bob");
    bob.call(
        "add_reaction",
        json!({"repository": id, "number": 1, "comment": comment, "reaction": "heart"}),
    )
    .await
    .unwrap();
    let listed = owner
        .call("list_reactions", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert_eq!(listed["reactions"].as_array().unwrap().len(), 1);
    assert_eq!(listed["reactions"][0]["reacted"], false);
    let on_comment = owner
        .call(
            "list_reactions",
            json!({"repository": id, "number": 1, "comment": comment}),
        )
        .await
        .unwrap();
    assert_eq!(on_comment["reactions"][0]["reaction"], "heart");

    let unknown = bob
        .call(
            "add_reaction",
            json!({"repository": id, "number": 1, "reaction": "thumbsup"}),
        )
        .await
        .unwrap_err();
    assert_eq!(unknown["code"], "invalid");
    let missing = bob
        .call(
            "add_reaction",
            json!({"repository": id, "number": 1, "comment": 9999, "reaction": "eyes"}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");

    let removed = bob
        .call(
            "remove_reaction",
            json!({"repository": id, "number": 1, "reaction": "+1"}),
        )
        .await
        .unwrap();
    assert!(removed["reactions"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn pins_locks_and_due_dates() {
    let (_server, owner, bob) = start().await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    for title in ["One", "Two", "Three", "Four"] {
        owner
            .call("create_issue", json!({"repository": id, "title": title}))
            .await
            .unwrap();
    }

    // Pins: three at most, in order, writers only.
    for number in 1..=3 {
        let pinned = owner
            .call("pin_issue", json!({"repository": id, "number": number}))
            .await
            .unwrap();
        assert_eq!(pinned["pin_position"], number);
    }
    let full = owner
        .call("pin_issue", json!({"repository": id, "number": 4}))
        .await
        .unwrap_err();
    assert_eq!(full["conflict"], "pin_limit");
    let moved = owner
        .call("pin_issue", json!({"repository": id, "number": 3, "position": 1}))
        .await
        .unwrap();
    assert_eq!(moved["pin_position"], 1);
    let listed = owner
        .call("list_pinned_issues", json!({"repository": id}))
        .await
        .unwrap();
    let order: Vec<i64> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["number"].as_i64().unwrap())
        .collect();
    assert_eq!(order, [3, 1, 2]);
    let denied = bob
        .call("pin_issue", json!({"repository": id, "number": 4}))
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    let unpinned = owner
        .call("unpin_issue", json!({"repository": id, "number": 3}))
        .await
        .unwrap();
    assert!(unpinned.get("pin_position").is_none());

    // Locks: a stranger may no longer comment or react; the timeline tells.
    let locked = owner
        .call(
            "lock_issue",
            json!({"repository": id, "number": 1, "reason": "too_heated"}),
        )
        .await
        .unwrap();
    assert_eq!(locked["locked"], true);
    assert_eq!(locked["lock_reason"], "too_heated");
    let refused = bob
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 1, "body": "hi"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["conflict"], "conversation_locked");
    let refused = bob
        .call(
            "add_reaction",
            json!({"repository": id, "number": 1, "reaction": "eyes"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["conflict"], "conversation_locked");
    let issue = bob
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert_eq!(issue["locked"], true);
    let kinds: Vec<&str> = issue["timeline"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["pinned", "locked"]);
    let unlocked = owner
        .call("unlock_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert_eq!(unlocked["locked"], false);
    bob.call(
        "comment_on_issue",
        json!({"repository": id, "number": 1, "body": "hi"}),
    )
    .await
    .unwrap();

    // Due dates, the overdue marker and the list filters.
    let due = owner
        .call(
            "set_due_date",
            json!({"repository": id, "number": 2, "due_at": "2020-01-01T00:00:00Z"}),
        )
        .await
        .unwrap();
    assert_eq!(due["overdue"], true);
    owner
        .call(
            "set_due_date",
            json!({"repository": id, "number": 3, "due_at": "2999-01-01T00:00:00Z"}),
        )
        .await
        .unwrap();
    let overdue = owner
        .call("list_issues", json!({"repository": id, "overdue": true}))
        .await
        .unwrap();
    assert_eq!(overdue["items"].as_array().unwrap().len(), 1);
    assert_eq!(overdue["items"][0]["number"], 2);
    assert_eq!(overdue["items"][0]["overdue"], true);
    let before = owner
        .call(
            "list_issues",
            json!({"repository": id, "due_before": "3000-01-01T00:00:00Z"}),
        )
        .await
        .unwrap();
    assert_eq!(before["items"].as_array().unwrap().len(), 2);
    let none = owner
        .call("list_issues", json!({"repository": id, "no_due_date": true}))
        .await
        .unwrap();
    assert_eq!(none["items"].as_array().unwrap().len(), 2);
    let cleared = owner
        .call(
            "set_due_date",
            json!({"repository": id, "number": 2, "clear": true}),
        )
        .await
        .unwrap();
    assert!(cleared.get("due_at").is_none());
    let neither = owner
        .call("set_due_date", json!({"repository": id, "number": 2}))
        .await
        .unwrap_err();
    assert_eq!(neither["fields"][0]["field"], "due_at");
    let bad = owner
        .call(
            "set_due_date",
            json!({"repository": id, "number": 2, "due_at": "soon"}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "due_at");
}

#[tokio::test]
async fn organization_labels() {
    let (_server, owner, bob) = start().await;
    owner
        .call("create_organization", json!({"name": "team"}))
        .await
        .unwrap();
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "owner": "team", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call("create_issue", json!({"repository": id, "title": "One"}))
        .await
        .unwrap();
    let label = owner
        .call(
            "create_org_label",
            json!({"organization": "team", "name": "Bug", "color": "#ff0000"}),
        )
        .await
        .unwrap();
    assert_eq!(label["origin"], "organization");
    let label_id = label["id"].as_i64().unwrap();
    let taken = owner
        .call(
            "create_org_label",
            json!({"organization": "team", "name": "bug", "color": "#ff0000"}),
        )
        .await
        .unwrap_err();
    assert_eq!(taken["conflict"], "name_taken");
    // Only owners change them.
    let refused = bob
        .call(
            "create_org_label",
            json!({"organization": "team", "name": "x", "color": "#ff0000"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["code"], "forbidden");
    let listed = bob
        .call("list_org_labels", json!({"organization": "team"}))
        .await
        .unwrap();
    assert_eq!(listed["items"][0]["name"], "Bug");

    // A repository of the organization lists, assigns and filters them.
    let labels = owner
        .call("list_labels", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(labels["items"][0]["origin"], "organization");
    let issue = owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 1, "add_labels": [{"organization_label": label_id}]}),
        )
        .await
        .unwrap();
    assert_eq!(issue["labels"][0]["origin"], "organization");
    let found = owner
        .call("list_issues", json!({"repository": id, "labels": ["bug"]}))
        .await
        .unwrap();
    assert_eq!(found["items"].as_array().unwrap().len(), 1);
    // list_labels' delete does not reach an organization label.
    let not_repo = owner
        .call(
            "delete_label",
            json!({"repository": id, "label": "Bug", "confirm": "Bug"}),
        )
        .await
        .unwrap_err();
    assert_eq!(not_repo["code"], "not_found");

    let updated = owner
        .call(
            "update_org_label",
            json!({"organization": "team", "label": "bug", "description": "broken"}),
        )
        .await
        .unwrap();
    assert_eq!(updated["description"]["text"], "broken");
    let wrong = owner
        .call(
            "delete_org_label",
            json!({"organization": "team", "label": "bug", "confirm": "nope"}),
        )
        .await
        .unwrap_err();
    assert!(wrong.is_object());
    owner
        .call(
            "delete_org_label",
            json!({"organization": "team", "label": "bug", "confirm": "Bug"}),
        )
        .await
        .unwrap();
    let after = owner
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert!(after["labels"].as_array().unwrap().is_empty());
}
