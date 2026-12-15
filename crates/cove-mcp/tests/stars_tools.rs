//! The star tools of E13.6 through an MCP client.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str, scopes: &str) -> support::Client {
    let token = create_token(server.services(), user, scopes).await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

async fn start() -> TestServer {
    let server = TestServer::start().await;
    for name in ["owner", "bob", "carol"] {
        create_user(server.services(), name, None, false).await;
    }
    server
}

#[tokio::test]
async fn star_and_unstar_are_idempotent_and_counted() {
    let server = start().await;
    let owner = client_of(&server, "owner", "all").await;
    let bob = client_of(&server, "bob", "all").await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    assert_eq!(repo["stars"], 0);

    let starred = bob
        .call("star_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(starred["stars"], 1);
    assert_eq!(starred["starred"], true);
    let again = bob
        .call(
            "star_repository",
            json!({"repository": {"owner": "owner", "name": "site"}}),
        )
        .await
        .unwrap();
    assert_eq!(again["stars"], 1);
    let seen = bob
        .call("get_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(seen["stars"], 1);

    let gone = bob
        .call("unstar_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(
        (gone["stars"].as_u64(), gone["starred"].as_bool()),
        (Some(0), Some(false))
    );
    let gone_again = bob
        .call("unstar_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(gone_again["stars"], 0);
    let missing = bob
        .call("star_repository", json!({"repository": 9999}))
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");
}

#[tokio::test]
async fn stargazers_and_starred_lists_page_and_hide_private_repositories() {
    let server = start().await;
    let owner = client_of(&server, "owner", "all").await;
    let bob = client_of(&server, "bob", "all").await;
    let carol = client_of(&server, "carol", "all").await;
    let public = owner
        .call(
            "create_repository",
            json!({"name": "open", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let private = owner
        .call(
            "create_repository",
            json!({"name": "secret", "visibility": "private"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    for client in [&bob, &carol] {
        client
            .call("star_repository", json!({"repository": public}))
            .await
            .unwrap();
    }
    owner
        .call("star_repository", json!({"repository": private}))
        .await
        .unwrap();
    owner
        .call("star_repository", json!({"repository": public}))
        .await
        .unwrap();

    let first = bob
        .call("list_stargazers", json!({"repository": public, "limit": 2}))
        .await
        .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert!(first["next_cursor"].is_string());
    let rest = bob
        .call(
            "list_stargazers",
            json!({"repository": public, "cursor": first["next_cursor"], "limit": 2}),
        )
        .await
        .unwrap();
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert!(rest.get("next_cursor").is_none());
    let mut names: Vec<_> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(rest["items"].as_array().unwrap())
        .map(|i| i["user"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["bob", "carol", "owner"]);

    // The private repository's stargazers are not found for outsiders, and its star is not listed.
    let hidden = bob
        .call("list_stargazers", json!({"repository": private}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");
    let theirs = bob
        .call("list_starred_repositories", json!({"user": "owner"}))
        .await
        .unwrap();
    let listed: Vec<_> = theirs["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["repository"]["full_name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, ["owner/open"]);
    assert_eq!(theirs["items"][0]["repository"]["stars"], 3);
    let own = owner
        .call("list_starred_repositories", json!({"user": "owner"}))
        .await
        .unwrap();
    assert_eq!(own["items"].as_array().unwrap().len(), 2);
    let nobody = bob
        .call("list_starred_repositories", json!({"user": "nobody"}))
        .await
        .unwrap_err();
    assert_eq!(nobody["code"], "not_found");

    // Search by stars: the most starred first.
    let sorted = bob
        .call("search_repositories", json!({"sort": "stars"}))
        .await
        .unwrap();
    assert_eq!(sorted["items"][0]["name"], "open");
}

#[tokio::test]
async fn star_tools_follow_the_scopes_of_the_token() {
    let server = start().await;
    let owner = client_of(&server, "owner", "all").await;
    let id = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    // Without write:user the tool does not exist for the connection.
    let reader = client_of(&server, "bob", "read:repository").await;
    let tools = reader.list_tools().await;
    let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
    assert!(!names.iter().any(|t| t == "star_repository"));
    assert!(names.iter().any(|t| t == "list_stargazers"));
    let both = client_of(&server, "bob", "write:user,read:repository").await;
    let ok = both
        .call("star_repository", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(ok["stars"], 1);
}
