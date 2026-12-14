//! The planning tools of the `issues` toolset through an MCP client (E10.17 to E10.19): dependencies, the
//! settings, time tracking and bulk changes.

mod support;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

async fn start() -> (TestServer, support::Client, support::Client, i64) {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner_token = create_token(server.services(), "owner", "all").await;
    let owner = connect(&server.url("/mcp?toolsets=all"), Some(&owner_token)).await;
    let bob_token = create_token(server.services(), "bob", "all").await;
    let bob = connect(&server.url("/mcp?toolsets=all"), Some(&bob_token)).await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    for title in ["one", "two", "three"] {
        owner
            .call("create_issue", json!({"repository": id, "title": title}))
            .await
            .unwrap();
    }
    (server, owner, bob, id)
}

fn numbers(list: &Value) -> Vec<i64> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|i| i["number"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn dependencies_and_the_closing_rule() {
    let (_server, owner, _bob, id) = start().await;
    let added = owner
        .call(
            "add_issue_dependency",
            json!({"repository": id, "number": 1, "blocked_by": {"repository": id, "number": 2}}),
        )
        .await
        .unwrap();
    assert_eq!(numbers(&added["blocked_by"]), [2]);
    assert_eq!(added["open_blockers"], 1);
    assert_eq!(added["blocked_by"][0]["title"]["untrusted"], true);
    let other_way = owner
        .call("get_issue_dependencies", json!({"repository": id, "number": 2}))
        .await
        .unwrap();
    assert_eq!(numbers(&other_way["blocks"]), [1]);

    // Arguments: exactly one side; a circle is refused.
    let neither = owner
        .call("add_issue_dependency", json!({"repository": id, "number": 1}))
        .await
        .unwrap_err();
    assert_eq!(neither["fields"][0]["code"], "required");
    let circle = owner
        .call(
            "add_issue_dependency",
            json!({"repository": id, "number": 2, "blocked_by": {"repository": id, "number": 1}}),
        )
        .await
        .unwrap_err();
    assert_eq!(circle["fields"][0]["code"], "dependency_cycle");

    // The closing rule and its setting.
    let blocked = owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 1, "state": "closed"}),
        )
        .await
        .unwrap_err();
    assert_eq!(blocked["conflict"], "has_open_blockers");
    let settings = owner
        .call(
            "update_issue_settings",
            json!({"repository": id, "block_close_with_open_blockers": false}),
        )
        .await
        .unwrap();
    assert_eq!(settings["block_close_with_open_blockers"], false);
    let read = owner
        .call("get_issue_settings", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(read["time_trackers"], "writers");
    owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 1, "state": "closed"}),
        )
        .await
        .unwrap();

    let removed = owner
        .call(
            "remove_issue_dependency",
            json!({"repository": id, "number": 2, "blocks": {"repository": id, "number": 1}}),
        )
        .await
        .unwrap();
    assert!(removed["blocks"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn time_tracking_with_the_stopwatch_and_entries() {
    let (_server, owner, bob, id) = start().await;
    let status = owner
        .call("track_time", json!({"action": "status"}))
        .await
        .unwrap();
    assert!(status.get("stopwatch").is_none());
    let started = owner
        .call(
            "track_time",
            json!({"action": "start", "repository": id, "number": 1}),
        )
        .await
        .unwrap();
    assert_eq!(started["stopwatch"]["number"], 1);
    let second = owner
        .call(
            "track_time",
            json!({"action": "start", "repository": id, "number": 2}),
        )
        .await
        .unwrap_err();
    assert_eq!(second["conflict"], "stopwatch_running");
    let stopped = owner
        .call(
            "track_time",
            json!({"action": "stop", "repository": id, "number": 1}),
        )
        .await
        .unwrap();
    assert!(stopped["entry"]["seconds"].as_i64().unwrap() >= 1);
    owner
        .call(
            "track_time",
            json!({"action": "start", "repository": id, "number": 2}),
        )
        .await
        .unwrap();
    owner
        .call(
            "track_time",
            json!({"action": "cancel", "repository": id, "number": 2}),
        )
        .await
        .unwrap();
    let missing = owner
        .call(
            "track_time",
            json!({"action": "add", "repository": id, "number": 1}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["fields"][0]["field"], "seconds");
    let added = owner
        .call(
            "track_time",
            json!({"action": "add", "repository": id, "number": 1, "seconds": 3600}),
        )
        .await
        .unwrap();
    let entry = added["entry"]["id"].as_i64().unwrap();
    let estimate = owner
        .call(
            "set_issue_estimate",
            json!({"repository": id, "number": 1, "seconds": 7200}),
        )
        .await
        .unwrap();
    assert_eq!(estimate["estimate_seconds"], 7200);

    let time = owner
        .call(
            "get_issue_time",
            json!({"repository": id, "number": 1, "limit": 1}),
        )
        .await
        .unwrap();
    assert_eq!(time["entry_count"], 2);
    assert_eq!(time["can_track"], true);
    assert_eq!(time["entries"][0]["id"], entry);
    assert!(time["next_cursor"].is_string());

    let ms = owner
        .call("create_milestone", json!({"repository": id, "title": "v1"}))
        .await
        .unwrap();
    owner
        .call(
            "update_issue",
            json!({"repository": id, "number": 1, "milestone": "v1"}),
        )
        .await
        .unwrap();
    let totals = owner
        .call(
            "get_milestone_time",
            json!({"repository": id, "milestone": ms["id"]}),
        )
        .await
        .unwrap();
    assert_eq!(totals["estimate_seconds"], 7200);
    assert!(totals["spent_seconds"].as_i64().unwrap() >= 3601);

    // Bob only reads the repository: no tracking by default, and he cannot delete the owner's entry.
    let refused = bob
        .call(
            "track_time",
            json!({"action": "add", "repository": id, "number": 1, "seconds": 5}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["code"], "forbidden");
    let wrong = owner
        .call(
            "delete_time_entry",
            json!({"repository": id, "number": 1, "entry": entry, "confirm": "0"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    owner
        .call(
            "delete_time_entry",
            json!({"repository": id, "number": 1, "entry": entry, "confirm": entry.to_string()}),
        )
        .await
        .unwrap();

    // Off: the call says why.
    owner
        .call(
            "update_issue_settings",
            json!({"repository": id, "time_tracking": false}),
        )
        .await
        .unwrap();
    let off = owner
        .call(
            "track_time",
            json!({"action": "add", "repository": id, "number": 1, "seconds": 5}),
        )
        .await
        .unwrap_err();
    assert_eq!(off["conflict"], "time_tracking_disabled");
}

#[tokio::test]
async fn bulk_changes_report_per_issue() {
    let (_server, owner, bob, id) = start().await;
    owner
        .call(
            "create_label",
            json!({"repository": id, "name": "bug", "color": "#ff0000"}),
        )
        .await
        .unwrap();
    // Bob reads the repository only: every issue fails for him with forbidden, none changes.
    let denied = bob
        .call(
            "bulk_update_issues",
            json!({"issues": [{"repository": id, "number": 1}], "add_labels": ["bug"]}),
        )
        .await
        .unwrap();
    assert_eq!(
        (denied["applied"].as_i64(), denied["failed"].as_i64()),
        (Some(0), Some(1))
    );
    assert_eq!(denied["results"][0]["error"], "forbidden");
    assert_eq!(denied["results"][0]["failed_part"], "add_labels");

    owner
        .call(
            "add_issue_dependency",
            json!({"repository": id, "number": 3, "blocked_by": {"repository": id, "number": 2}}),
        )
        .await
        .unwrap();
    let result = owner
        .call(
            "bulk_update_issues",
            json!({"issues": [{"repository": id, "number": 1}, {"repository": id, "number": 3},
                              {"repository": id, "number": 9}],
                   "add_labels": ["bug"], "state": "closed", "state_reason": "not_planned"}),
        )
        .await
        .unwrap();
    assert_eq!(
        (result["applied"].as_i64(), result["failed"].as_i64()),
        (Some(1), Some(2))
    );
    assert_eq!(result["results"][0]["ok"], true);
    assert_eq!(result["results"][1]["failed_part"], "state");
    assert_eq!(result["results"][1]["message"], "has_open_blockers");
    assert_eq!(result["results"][2]["error"], "not_found");
    let closed = owner
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["state_reason"], "not_planned");
    // Invalid as a whole.
    let none = owner
        .call(
            "bulk_update_issues",
            json!({"issues": [{"repository": id, "number": 1}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(none["fields"][0]["code"], "required");
}
