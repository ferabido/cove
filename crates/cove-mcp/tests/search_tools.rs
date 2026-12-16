//! The global `search` tool of E16.1 through an MCP client: qualifiers and permission filtering.

mod support;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str, scopes: &str) -> support::Client {
    let token = create_token(server.services(), user, scopes).await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

fn names(result: &Value) -> Vec<String> {
    let mut names: Vec<String> = result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn qualifiers_narrow_the_hits_and_private_repositories_stay_hidden() {
    let server = TestServer::start().await;
    for name in ["owner", "bob", "carol"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner = client_of(&server, "owner", "all").await;
    let bob = client_of(&server, "bob", "all").await;
    let public = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let private = owner
        .call(
            "create_repository",
            json!({"name": "vault", "visibility": "private"}),
        )
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    for (repo, title) in [
        (public, "Crash on start"),
        (public, "Slow start"),
        (private, "Crash in vault"),
    ] {
        owner
            .call("create_issue", json!({"repository": repo, "title": title}))
            .await
            .unwrap();
    }
    bob.call(
        "create_issue",
        json!({"repository": public, "title": "Crash again"}),
    )
    .await
    .unwrap();

    // Without a kind: the first hits of every kind.
    let all = owner.call("search", json!({"query": "crash"})).await.unwrap();
    assert_eq!(names(&all), ["owner/site#1", "owner/site#3", "owner/vault#1"]);
    assert_eq!(all["items"][0]["title"]["untrusted"], true);

    // Qualifiers.
    let one = owner
        .call("search", json!({"query": "crash author:bob", "kind": "issues"}))
        .await
        .unwrap();
    assert_eq!(names(&one), ["owner/site#3"]);
    let repo = owner
        .call(
            "search",
            json!({"query": "start repo:owner/site is:open", "kind": "issues"}),
        )
        .await
        .unwrap();
    assert_eq!(names(&repo), ["owner/site#1", "owner/site#2"]);
    let pulls = owner
        .call("search", json!({"query": "crash is:pr", "kind": "issues"}))
        .await
        .unwrap();
    assert!(names(&pulls).is_empty());

    // Bob has no access to the private repository: no hits, however he asks.
    for query in ["crash", "vault", "crash repo:owner/vault"] {
        let found = bob.call("search", json!({"query": query})).await.unwrap();
        assert!(
            names(&found).iter().all(|name| !name.contains("vault")),
            "{query}: {found}"
        );
    }
    let hidden = bob
        .call(
            "search",
            json!({"query": "repo:owner/vault", "kind": "repositories"}),
        )
        .await
        .unwrap();
    assert!(names(&hidden).is_empty());
    let visible = owner
        .call(
            "search",
            json!({"query": "repo:owner/vault", "kind": "repositories"}),
        )
        .await
        .unwrap();
    assert_eq!(names(&visible), ["owner/vault"]);

    // Paging with a kind; limit 1.
    let first = owner
        .call("search", json!({"query": "crash", "kind": "issues", "limit": 1}))
        .await
        .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let second = owner
        .call(
            "search",
            json!({"query": "crash", "kind": "issues", "limit": 5, "cursor": cursor}),
        )
        .await
        .unwrap();
    assert_eq!(second["items"].as_array().unwrap().len(), 2);

    // A blank query is refused.
    let blank = owner.call("search", json!({"query": "  "})).await.unwrap_err();
    assert_eq!(blank["code"], "invalid");
    assert_eq!(blank["fields"][0]["field"], "query");
}

#[tokio::test]
async fn a_token_without_the_scope_of_a_kind_still_gets_the_others() {
    let server = TestServer::start().await;
    create_user(server.services(), "owner", None, false).await;
    let owner = client_of(&server, "owner", "all").await;
    owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let reader = client_of(&server, "owner", "read:repository").await;
    let found = reader.call("search", json!({"query": "site"})).await.unwrap();
    assert_eq!(names(&found), ["owner/site"]);
}
