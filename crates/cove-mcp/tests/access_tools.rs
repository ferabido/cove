//! The tools of E05.9 through an MCP client: collaborators, visibility and archiving, search.

mod support;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

async fn start() -> (TestServer, support::Client) {
    let server = TestServer::start().await;
    for name in ["owner", "bob", "carol"] {
        create_user(server.services(), name, None, false).await;
    }
    create_user(server.services(), "root", None, true).await;
    let token = create_token(server.services(), "owner", "all").await;
    let client = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    (server, client)
}

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

#[tokio::test]
async fn collaborator_tools() {
    let (server, owner) = start().await;
    let repo = owner
        .call("create_repository", json!({"name": "site"}))
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();

    let added = owner
        .call(
            "add_collaborator",
            json!({"repository": id, "user": "bob", "role": "read"}),
        )
        .await
        .unwrap();
    assert_eq!(added["user"], "bob");
    assert_eq!(added["role"], "read");

    let again = owner
        .call(
            "add_collaborator",
            json!({"repository": id, "user": "bob", "role": "write"}),
        )
        .await
        .unwrap_err();
    assert_eq!(again["code"], "conflict");
    assert_eq!(again["conflict"], "collaborator_exists");
    assert!(
        again["message"]
            .as_str()
            .unwrap()
            .contains("set_collaborator_role")
    );
    let own = owner
        .call(
            "add_collaborator",
            json!({"repository": id, "user": "owner", "role": "read"}),
        )
        .await
        .unwrap_err();
    assert_eq!(own["fields"][0]["code"], "is_owner");

    let changed = owner
        .call(
            "set_collaborator_role",
            json!({"repository": id, "user": "bob", "role": "write"}),
        )
        .await
        .unwrap();
    assert_eq!(changed["role"], "write");
    owner
        .call(
            "add_collaborator",
            json!({"repository": id, "user": "carol", "role": "read"}),
        )
        .await
        .unwrap();
    let list = owner
        .call("list_collaborators", json!({"repository": id, "limit": 1}))
        .await
        .unwrap();
    assert_eq!(list["items"][0]["user"], "bob");
    assert!(list["next_cursor"].is_string());
    let rest = owner
        .call(
            "list_collaborators",
            json!({"repository": id, "cursor": list["next_cursor"]}),
        )
        .await
        .unwrap();
    assert_eq!(rest["items"][0]["user"], "carol");

    let wrong = owner
        .call(
            "remove_collaborator",
            json!({"repository": id, "user": "carol", "confirm": "bob"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let removed = owner
        .call(
            "remove_collaborator",
            json!({"repository": id, "user": "carol", "confirm": "carol"}),
        )
        .await
        .unwrap();
    assert_eq!(removed["user"], "carol");
    let gone = owner
        .call(
            "remove_collaborator",
            json!({"repository": id, "user": "carol", "confirm": "carol"}),
        )
        .await
        .unwrap_err();
    assert_eq!(gone["conflict"], "not_collaborator");

    // A collaborator without admin may not list, but may leave.
    let bob = client_of(&server, "bob").await;
    let denied = bob
        .call("list_collaborators", json!({"repository": id}))
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    let wrong = bob
        .call(
            "leave_repository",
            json!({"repository": id, "confirm": "bob/site"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let left = bob
        .call(
            "leave_repository",
            json!({"repository": id, "confirm": "owner/site"}),
        )
        .await
        .unwrap();
    assert_eq!(left["full_name"], "owner/site");
    let hidden = bob
        .call("get_repository", json!({"repository": id}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");

    bob.close().await;
    owner.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn settings_tools() {
    let (server, owner) = start().await;
    let repo = owner
        .call("create_repository", json!({"name": "site"}))
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();

    // Rename: the result names the new canonical name, the old name still resolves.
    let renamed = owner
        .call("update_repository", json!({"repository": id, "name": "web"}))
        .await
        .unwrap();
    assert_eq!(renamed["full_name"], "owner/web");
    let old = owner
        .call(
            "get_repository",
            json!({"repository": {"owner": "owner", "name": "site"}}),
        )
        .await
        .unwrap();
    assert_eq!(old["full_name"], "owner/web");

    // Visibility: preview, then change with its confirm value.
    let preview = owner
        .call(
            "preview_visibility_change",
            json!({"repository": id, "visibility": "public"}),
        )
        .await
        .unwrap();
    assert_eq!(preview["changes"], true);
    assert_eq!(preview["gains_read"], json!(["anonymous", "signed_in_users"]));
    let confirm = preview["confirm"].as_str().unwrap().to_owned();
    let missing = owner
        .call(
            "change_repository_visibility",
            json!({"repository": id, "visibility": "public", "confirm": ""}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["fields"][0]["field"], "confirm");
    let wrong = owner
        .call(
            "change_repository_visibility",
            json!({"repository": id, "visibility": "public", "confirm": "yes"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["code"], "incorrect");
    let changed = owner
        .call(
            "change_repository_visibility",
            json!({"repository": id, "visibility": "public", "confirm": confirm}),
        )
        .await
        .unwrap();
    assert_eq!(changed["visibility"], "public");
    let same = owner
        .call(
            "preview_visibility_change",
            json!({"repository": id, "visibility": "public"}),
        )
        .await
        .unwrap();
    assert_eq!(same["changes"], false);
    assert!(same.get("confirm").is_none());

    // Archive.
    let archived = owner
        .call("archive_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(archived["archived"], true);
    let open = owner
        .call("unarchive_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(open["archived"], false);

    // Others cannot change settings.
    let bob = client_of(&server, "bob").await;
    let denied: Value = bob
        .call("archive_repository", json!({"repository": id}))
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    bob.close().await;
    owner.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn search_tools() {
    let (server, owner) = start().await;
    for name in ["alpha-site", "beta-site", "gamma"] {
        owner
            .call("create_repository", json!({"name": name}))
            .await
            .unwrap();
    }
    let found = owner
        .call("search_repositories", json!({"text": "SITE", "limit": 1}))
        .await
        .unwrap();
    assert_eq!(found["items"][0]["name"], "alpha-site");
    let next = owner
        .call(
            "search_repositories",
            json!({"text": "SITE", "limit": 1, "cursor": found["next_cursor"]}),
        )
        .await
        .unwrap();
    assert_eq!(next["items"][0]["name"], "beta-site");
    assert!(next.get("next_cursor").is_none());
    let desc = owner
        .call(
            "search_repositories",
            json!({"owner": "owner", "order": "desc", "sort": "name"}),
        )
        .await
        .unwrap();
    assert_eq!(desc["items"][0]["name"], "gamma");
    let bad = owner
        .call("search_repositories", json!({"text": "x".repeat(101)}))
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "text");

    let users = owner.call("search_users", json!({"text": "ar"})).await.unwrap();
    assert_eq!(users["items"][0]["name"], "carol");
    let bad = owner
        .call("search_users", json!({"cursor": "nonsense"}))
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "cursor");
    owner.close().await;
    server.shutdown().await;
}
