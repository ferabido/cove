//! The `projects` toolset through an MCP client (E21.2): projects, columns and cards.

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

fn titles(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"]["text"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn projects_are_created_listed_changed_and_deleted() {
    let (_server, owner, bob, repo) = start().await;
    let created = owner
        .call(
            "create_project",
            json!({"repository": repo, "title": "Roadmap", "description": "Q1", "template": "basic_kanban"}),
        )
        .await
        .unwrap();
    assert_eq!(created["scope"], "repository");
    assert_eq!(created["repository"], "owner/site");
    assert_eq!(created["title"]["untrusted"], true);
    assert_eq!(created["template"], "basic_kanban");
    assert_eq!(created["state"], "open");
    let id = created["id"].as_i64().unwrap();
    owner
        .call("create_project", json!({"user": "owner", "title": "Mine"}))
        .await
        .unwrap();

    // Exactly one owner.
    let none = owner.call("list_projects", json!({})).await.unwrap_err();
    assert_eq!(none["fields"][0]["field"], "repository");
    let two = owner
        .call("list_projects", json!({"repository": repo, "user": "owner"}))
        .await
        .unwrap_err();
    assert_eq!(two["fields"][0]["code"], "invalid");

    let list = owner
        .call("list_projects", json!({"repository": repo, "limit": 1}))
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let by_user = owner
        .call("list_projects", json!({"user": "owner"}))
        .await
        .unwrap();
    assert_eq!(titles(&by_user["items"]), ["Mine"]);

    // The board.
    let board = owner.call("get_project", json!({"project": id})).await.unwrap();
    let columns: Vec<&str> = board["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(columns, ["To Do", "In Progress", "Done"]);
    assert_eq!(board["columns"][0]["is_default"], true);
    assert_eq!(board["version"], 1);

    // Update, close, filter, reopen.
    let changed = owner
        .call(
            "update_project",
            json!({"project": id, "title": "Plan", "state": "closed"}),
        )
        .await
        .unwrap();
    assert_eq!(changed["title"]["text"], "Plan");
    assert_eq!(changed["state"], "closed");
    let open = owner
        .call("list_projects", json!({"repository": repo, "state": "open"}))
        .await
        .unwrap();
    assert!(open["items"].as_array().unwrap().is_empty());
    owner
        .call("update_project", json!({"project": id, "state": "open"}))
        .await
        .unwrap();

    // Others read a public repository's project but cannot change it; a private user project is hidden.
    assert!(bob.call("get_project", json!({"project": id})).await.is_ok());
    let forbidden = bob
        .call("update_project", json!({"project": id, "title": "x"}))
        .await
        .unwrap_err();
    assert_eq!(forbidden["code"], "forbidden");
    let mine = by_user["items"][0]["id"].as_i64().unwrap();
    let hidden = bob
        .call("get_project", json!({"project": mine}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");

    // Delete needs the title.
    let wrong = owner
        .call("delete_project", json!({"project": id, "confirm": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    owner
        .call("delete_project", json!({"project": id, "confirm": "plan"}))
        .await
        .unwrap();
    let gone = owner
        .call("get_project", json!({"project": id}))
        .await
        .unwrap_err();
    assert_eq!(gone["code"], "not_found");
}

#[tokio::test]
async fn columns_are_added_changed_moved_and_deleted() {
    let (_server, owner, _bob, repo) = start().await;
    let project = owner
        .call(
            "create_project",
            json!({"repository": repo, "title": "B", "template": "basic_kanban"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let board = owner
        .call("get_project", json!({"project": project}))
        .await
        .unwrap();
    let doing = board["columns"][1]["id"].as_i64().unwrap();
    let done = board["columns"][2]["id"].as_i64().unwrap();

    let review = owner
        .call(
            "add_project_column",
            json!({"project": project, "title": "Review", "color": "#AABBCC", "after_column": doing}),
        )
        .await
        .unwrap();
    assert_eq!(review["color"], "#aabbcc");
    assert_eq!(review["is_default"], false);
    let bad = owner
        .call(
            "add_project_column",
            json!({"project": project, "title": "x", "position": "top", "after_column": doing}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["code"], "invalid");

    let version = owner
        .call("get_project", json!({"project": project}))
        .await
        .unwrap()["version"]
        .as_i64()
        .unwrap();
    owner
        .call(
            "move_project_column",
            json!({"project": project, "column": done, "position": "top", "if_version": version}),
        )
        .await
        .unwrap();
    let stale = owner
        .call(
            "move_project_column",
            json!({"project": project, "column": done, "position": "bottom", "if_version": version}),
        )
        .await
        .unwrap_err();
    assert_eq!(stale["conflict"], "stale_board");
    let board = owner
        .call("get_project", json!({"project": project}))
        .await
        .unwrap();
    let order: Vec<&str> = board["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["Done", "To Do", "In Progress", "Review"]);

    let renamed = owner
        .call(
            "update_project_column",
            json!({"project": project, "column": doing, "title": "Doing", "default": true}),
        )
        .await
        .unwrap();
    assert_eq!(renamed["is_default"], true);
    let default_delete = owner
        .call(
            "delete_project_column",
            json!({"project": project, "column": doing, "confirm": "Doing"}),
        )
        .await
        .unwrap_err();
    assert_eq!(default_delete["conflict"], "default_column");
    let wrong = owner
        .call(
            "delete_project_column",
            json!({"project": project, "column": done, "confirm": "Nope"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    owner
        .call(
            "delete_project_column",
            json!({"project": project, "column": done, "confirm": "done"}),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn cards_are_added_moved_listed_and_removed() {
    let (_server, owner, _bob, repo) = start().await;
    let project = owner
        .call(
            "create_project",
            json!({"repository": repo, "title": "B", "template": "basic_kanban"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let board = owner
        .call("get_project", json!({"project": project}))
        .await
        .unwrap();
    let (todo, doing) = (
        board["columns"][0]["id"].as_i64().unwrap(),
        board["columns"][1]["id"].as_i64().unwrap(),
    );
    let mut ids = Vec::new();
    for number in 1..=3 {
        let card = owner
            .call(
                "add_project_card",
                json!({"project": project, "repository": repo, "number": number}),
            )
            .await
            .unwrap();
        assert_eq!(card["column"], todo, "the default column takes it");
        assert_eq!(card["item"], "issue");
        assert_eq!(card["title"]["untrusted"], true);
        ids.push(card["id"].as_i64().unwrap());
    }
    // Top of the column, after another card, by issue number.
    owner
        .call(
            "move_project_card",
            json!({"project": project, "card": ids[2], "column": todo, "position": "top"}),
        )
        .await
        .unwrap();
    owner
        .call(
            "move_project_card",
            json!({"project": project, "repository": repo, "number": 1, "column": todo, "after_card": ids[2]}),
        )
        .await
        .unwrap();
    let list = owner
        .call(
            "list_project_cards",
            json!({"project": project, "column": todo, "limit": 2}),
        )
        .await
        .unwrap();
    assert_eq!(titles(&list["items"]), ["three", "one"]);
    let next = owner
        .call(
            "list_project_cards",
            json!({"project": project, "column": todo, "cursor": list["next_cursor"]}),
        )
        .await
        .unwrap();
    assert_eq!(titles(&next["items"]), ["two"]);

    let moved = owner
        .call(
            "move_project_card",
            json!({"project": project, "card": ids[0], "column": doing}),
        )
        .await
        .unwrap();
    assert_eq!(moved["column"], doing);
    let board = owner
        .call("get_project", json!({"project": project, "cards_per_column": 2}))
        .await
        .unwrap();
    assert_eq!(board["columns"][0]["cards"].as_array().unwrap().len(), 2);
    assert_eq!(board["columns"][1]["cards"][0]["number"], 1);
    let bare = owner
        .call("get_project", json!({"project": project, "cards_per_column": 0}))
        .await
        .unwrap();
    assert!(bare["columns"][0]["cards"].as_array().unwrap().is_empty());

    // Errors: a stale neighbour, a missing card reference, an unknown column.
    let stale = owner
        .call(
            "move_project_card",
            json!({"project": project, "card": ids[1], "column": doing, "after_card": ids[2]}),
        )
        .await
        .unwrap_err();
    assert_eq!(stale["conflict"], "stale_board");
    let nothing = owner
        .call("move_project_card", json!({"project": project, "column": todo}))
        .await
        .unwrap_err();
    assert_eq!(nothing["fields"][0]["field"], "card");
    let unknown = owner
        .call(
            "add_project_card",
            json!({"project": project, "repository": repo, "number": 1, "column": 999}),
        )
        .await
        .unwrap_err();
    assert_eq!(unknown["fields"][0]["field"], "column");

    // A repository project refuses another repository's issue.
    let other = owner
        .call(
            "create_repository",
            json!({"name": "other", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    owner
        .call("create_issue", json!({"repository": other, "title": "elsewhere"}))
        .await
        .unwrap();
    let refused = owner
        .call(
            "add_project_card",
            json!({"project": project, "repository": other, "number": 1}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["fields"][0]["code"], "not_allowed");

    // The issue shows the timeline of its moves; removing takes the card off.
    let issue = owner
        .call("get_issue", json!({"repository": repo, "number": 1}))
        .await
        .unwrap();
    assert!(issue["timeline"]["items"].is_array());
    owner
        .call(
            "remove_project_card",
            json!({"project": project, "repository": repo, "number": 1}),
        )
        .await
        .unwrap();
    let again = owner
        .call("remove_project_card", json!({"project": project, "card": ids[0]}))
        .await
        .unwrap_err();
    assert_eq!(again["code"], "not_found");
}

#[tokio::test]
async fn the_toolset_is_off_by_default() {
    let server = TestServer::start().await;
    create_user(server.services(), "owner", None, false).await;
    let token = create_token(server.services(), "owner", "all").await;
    let client = connect(&server.url("/mcp"), Some(&token)).await;
    let tools = client.tool_names().await;
    assert!(!tools.iter().any(|name| name == "list_projects"));
}

#[tokio::test]
async fn issues_show_their_projects_filter_by_them_and_join_them_in_bulk() {
    let (_server, owner, bob, repo) = start().await;
    let project = owner
        .call(
            "create_project",
            json!({"repository": repo, "title": "Board", "template": "basic_kanban"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let doing = owner
        .call("get_project", json!({"project": project}))
        .await
        .unwrap()["columns"][1]["id"]
        .as_i64()
        .unwrap();

    // Bulk add: issues 1 and 2 (3 does not exist), then the project field of an issue.
    let bulk = owner
        .call(
            "bulk_update_issues",
            json!({"issues": [
                {"repository": repo, "number": 1},
                {"repository": repo, "number": 2},
                {"repository": repo, "number": 99},
            ], "add_to_project": project}),
        )
        .await
        .unwrap();
    assert_eq!(
        (bulk["applied"].as_u64(), bulk["failed"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(bulk["results"][2]["failed_part"], "add_to_project");
    owner
        .call(
            "move_project_card",
            json!({"project": project, "repository": repo, "number": 2, "column": doing}),
        )
        .await
        .unwrap();
    let issue = owner
        .call("get_issue", json!({"repository": repo, "number": 2}))
        .await
        .unwrap();
    assert_eq!(issue["projects"][0]["id"], project);
    assert_eq!(issue["projects"][0]["column"]["text"], "In Progress");
    assert_eq!(issue["projects"][0]["title"]["untrusted"], true);
    let kinds: Vec<&str> = issue["timeline"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["project_added", "project_moved"]);
    assert_eq!(issue["timeline"]["items"][1]["from"]["text"], "To Do");
    assert_eq!(issue["timeline"]["items"][1]["project"]["text"], "Board");

    // The filter.
    let on = owner
        .call("list_issues", json!({"repository": repo, "project": project}))
        .await
        .unwrap();
    assert_eq!(on["items"].as_array().unwrap().len(), 2);
    let off = owner
        .call("list_issues", json!({"repository": repo, "no_project": true}))
        .await
        .unwrap();
    let numbers: Vec<i64> = off["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["number"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, [3]);

    // Taking them off again, in bulk; a project nobody may see is not found.
    owner
        .call(
            "bulk_update_issues",
            json!({"issues": [{"repository": repo, "number": 1}], "remove_from_project": project}),
        )
        .await
        .unwrap();
    let left = owner
        .call("list_issues", json!({"project": project}))
        .await
        .unwrap();
    assert_eq!(left["items"].as_array().unwrap().len(), 1);
    let mine = owner
        .call("create_project", json!({"user": "owner", "title": "Private"}))
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let hidden = bob
        .call("list_issues", json!({"project": mine}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");
}
