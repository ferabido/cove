//! The `notifications` toolset through an MCP client (E13.2): the inbox, the counters, marking and pinning,
//! watching and subscribing.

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
    server.services().events().wait_idle().await;
    (server, owner, bob, id)
}

async fn settle(server: &TestServer) {
    server.services().events().wait_idle().await;
}

fn kinds(list: &Value) -> Vec<String> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            format!(
                "#{} {}/{}",
                n["number"],
                n["kind"].as_str().unwrap(),
                n["reason"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn the_inbox_is_listed_counted_marked_and_pinned() {
    let (server, owner, bob, repo) = start().await;
    for title in ["one", "two"] {
        bob.call(
            "create_issue",
            json!({"repository": repo, "title": title, "body": "hi"}),
        )
        .await
        .unwrap();
    }
    bob.call(
        "comment_on_issue",
        json!({"repository": repo, "number": 1, "body": "again @owner"}),
    )
    .await
    .unwrap();
    settle(&server).await;

    let counts = owner
        .call("get_notification_counts", json!({"by_repository": true}))
        .await
        .unwrap();
    assert_eq!(
        (counts["unread"].as_i64(), counts["pinned"].as_i64()),
        (Some(2), Some(0))
    );
    assert_eq!(counts["repositories"][0]["repository"], "site");
    assert_eq!(counts["repositories"][0]["unread"], 2);
    assert_eq!(
        bob.call("get_notification_counts", json!({})).await.unwrap()["unread"],
        0
    );

    let list = owner.call("list_notifications", json!({})).await.unwrap();
    assert_eq!(
        kinds(&list),
        ["#1 user.mentioned/mentioned", "#2 issue.opened/watching"]
    );
    let first = &list["items"][0];
    assert_eq!(first["title"]["untrusted"], true);
    assert_eq!(first["title"]["text"], "one");
    assert_eq!(first["actor"], "bob");
    assert_eq!(first["unread"], true);
    assert_eq!(first["owner"], "owner");
    let (first_id, second_id) = (
        first["id"].as_i64().unwrap(),
        list["items"][1]["id"].as_i64().unwrap(),
    );

    // Pages.
    let page = owner
        .call("list_notifications", json!({"limit": 1}))
        .await
        .unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let next = owner
        .call(
            "list_notifications",
            json!({"limit": 1, "cursor": page["next_cursor"]}),
        )
        .await
        .unwrap();
    assert_eq!(next["items"][0]["id"], second_id);
    assert!(next.get("next_cursor").is_none());

    // Filters and errors.
    let by_kind = owner
        .call(
            "list_notifications",
            json!({"kind": "issue.opened", "repository": {"owner": "owner", "name": "site"}}),
        )
        .await
        .unwrap();
    assert_eq!(by_kind["items"].as_array().unwrap().len(), 1);
    let bad = owner
        .call("list_notifications", json!({"kind": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "kind");

    // Pin, mark read one, look at the tabs.
    let pinned = owner
        .call("pin_notification", json!({"id": second_id}))
        .await
        .unwrap();
    assert_eq!(pinned["pinned"], true);
    let marked = owner
        .call("mark_notifications_read", json!({"ids": [first_id]}))
        .await
        .unwrap();
    assert_eq!(marked["marked"], 1);
    assert_eq!(
        kinds(
            &owner
                .call("list_notifications", json!({"state": "read"}))
                .await
                .unwrap()
        ),
        ["#1 user.mentioned/mentioned"]
    );
    assert_eq!(
        kinds(
            &owner
                .call("list_notifications", json!({"state": "pinned"}))
                .await
                .unwrap()
        ),
        ["#2 issue.opened/watching"]
    );
    assert_eq!(
        kinds(
            &owner
                .call("list_notifications", json!({"state": "all"}))
                .await
                .unwrap()
        )
        .len(),
        2
    );
    owner
        .call("unpin_notification", json!({"id": second_id}))
        .await
        .unwrap();
    assert_eq!(
        owner.call("get_notification_counts", json!({})).await.unwrap()["pinned"],
        0
    );

    // Somebody else's entry is "not found"; the selector must be exactly one.
    let foreign = bob
        .call("pin_notification", json!({"id": first_id}))
        .await
        .unwrap_err();
    assert_eq!(foreign["code"], "not_found");
    let none = owner
        .call("mark_notifications_read", json!({}))
        .await
        .unwrap_err();
    assert_eq!(none["code"], "invalid");
    let two = owner
        .call(
            "mark_notifications_read",
            json!({"all": true, "repository": repo}),
        )
        .await
        .unwrap_err();
    assert_eq!(two["code"], "invalid");
    let by_repo = owner
        .call("mark_notifications_read", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(by_repo["marked"], 1);
    // A new event makes it unread again; all clears everything.
    bob.call(
        "comment_on_issue",
        json!({"repository": repo, "number": 2, "body": "more"}),
    )
    .await
    .unwrap();
    settle(&server).await;
    assert_eq!(
        owner.call("get_notification_counts", json!({})).await.unwrap()["unread"],
        1
    );
    let all = owner
        .call("mark_notifications_read", json!({"all": true}))
        .await
        .unwrap();
    assert_eq!(all["marked"], 1);
    let before = owner
        .call(
            "mark_notifications_read",
            json!({"before": "2030-01-01T00:00:00Z"}),
        )
        .await
        .unwrap();
    assert_eq!(before["marked"], 0);
    let bad_time = owner
        .call("mark_notifications_read", json!({"before": "yesterday"}))
        .await
        .unwrap_err();
    assert_eq!(bad_time["fields"][0]["field"], "before");
}

#[tokio::test]
async fn watching_and_subscribing_change_who_is_notified() {
    let (server, owner, bob, repo) = start().await;
    let status = bob
        .call("get_watch_status", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(
        (status["level"].as_str(), status["watchers"].as_i64()),
        (Some("participating"), Some(1))
    );

    let watched = bob
        .call(
            "watch_repository",
            json!({"repository": {"owner": "owner", "name": "site"}, "level": "all"}),
        )
        .await
        .unwrap();
    assert_eq!(
        (watched["level"].as_str(), watched["watchers"].as_i64()),
        (Some("all"), Some(2))
    );
    let list = bob.call("list_watched_repositories", json!({})).await.unwrap();
    assert_eq!(list["items"][0]["repository"], "site");
    assert_eq!(list["items"][0]["level"], "all");
    let only_ignoring = bob
        .call("list_watched_repositories", json!({"level": "ignoring"}))
        .await
        .unwrap();
    assert!(only_ignoring["items"].as_array().unwrap().is_empty());

    owner
        .call("create_issue", json!({"repository": repo, "title": "news"}))
        .await
        .unwrap();
    settle(&server).await;
    assert_eq!(
        kinds(&bob.call("list_notifications", json!({})).await.unwrap()),
        ["#1 issue.opened/watching"]
    );

    // Mute the issue: the comment does not reach bob; the status says so.
    let muted = bob
        .call("unsubscribe_issue", json!({"repository": repo, "number": 1}))
        .await
        .unwrap();
    assert_eq!(
        (muted["state"].as_str(), muted["notified"].as_bool()),
        (Some("muted"), Some(false))
    );
    bob.call("mark_notifications_read", json!({"all": true}))
        .await
        .unwrap();
    owner
        .call(
            "comment_on_issue",
            json!({"repository": repo, "number": 1, "body": "hello"}),
        )
        .await
        .unwrap();
    settle(&server).await;
    assert_eq!(
        bob.call("get_notification_counts", json!({})).await.unwrap()["unread"],
        0
    );
    let subscribed = bob
        .call("subscribe_issue", json!({"repository": repo, "number": 1}))
        .await
        .unwrap();
    assert_eq!(
        (subscribed["state"].as_str(), subscribed["source"].as_str()),
        (Some("following"), Some("manual"))
    );
    owner
        .call(
            "comment_on_issue",
            json!({"repository": repo, "number": 1, "body": "hello again"}),
        )
        .await
        .unwrap();
    settle(&server).await;
    assert_eq!(
        bob.call("get_notification_counts", json!({})).await.unwrap()["unread"],
        1
    );

    let status = bob
        .call("get_watch_status", json!({"repository": repo, "number": 1}))
        .await
        .unwrap();
    assert_eq!(status["issue"]["state"], "following");
    assert_eq!(status["issue"]["notified"], true);

    // Ignoring silences it all and is listed.
    bob.call(
        "watch_repository",
        json!({"repository": repo, "level": "ignoring"}),
    )
    .await
    .unwrap();
    assert_eq!(
        bob.call("list_watched_repositories", json!({"level": "ignoring"}))
            .await
            .unwrap()["items"][0]["level"],
        "ignoring"
    );
    let missing = bob
        .call("subscribe_issue", json!({"repository": repo, "number": 99}))
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");
}

#[tokio::test]
async fn tokens_need_the_notification_scope() {
    let (server, _owner, _bob, repo) = start().await;
    let read = create_token(server.services(), "bob", "read:notification,read:repository").await;
    let reader = connect(&server.url("/mcp?toolsets=all"), Some(&read)).await;
    assert!(reader.call("get_notification_counts", json!({})).await.is_ok());
    assert!(
        reader
            .call("get_watch_status", json!({"repository": repo}))
            .await
            .is_ok()
    );
    // The write tools are not offered to a read-only scope; a token without the scope sees none.
    let names = reader.tool_names().await;
    assert!(names.iter().any(|n| n == "list_notifications"));
    assert!(
        !names
            .iter()
            .any(|n| n == "watch_repository" || n == "mark_notifications_read")
    );
    assert!(
        reader
            .try_call_raw("watch_repository", json!({"repository": repo, "level": "all"}))
            .await
            .is_err()
    );
    let other = create_token(server.services(), "bob", "read:issue").await;
    let without = connect(&server.url("/mcp?toolsets=all"), Some(&other)).await;
    assert!(
        !without
            .tool_names()
            .await
            .iter()
            .any(|n| n.contains("notification"))
    );
}
