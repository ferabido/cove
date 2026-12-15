//! The authentication source tools through an MCP client (E04.15): add, test connection, disable, order,
//! delete with confirmation, the local password switch, and the linked accounts of a user.

mod support;

use cove_test::TestServer;
use cove_test::oidc_provider::{Algorithm, TestOidcProvider};
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

const SECRET: &str = "cove-test-secret";

fn new_source(provider: &TestOidcProvider, name: &str) -> Value {
    json!({"name": name, "oidc": {
        "provider": "generic", "issuer_url": provider.issuer(),
        "client_id": provider.client_id(), "client_secret": provider.client_secret()}})
}

#[tokio::test]
async fn an_administrator_adds_tests_disables_and_deletes_a_source() {
    let server = TestServer::start().await;
    let provider = TestOidcProvider::start(Algorithm::Es256).await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let root = connect(
        &server.url("/mcp?toolsets=admin"),
        Some(&create_token(ctx, "root", "all").await),
    )
    .await;

    let created = root
        .call("create_auth_source", new_source(&provider, "Company"))
        .await
        .unwrap();
    let id = created["id"].as_i64().unwrap();
    assert_eq!(created["enabled"], true);
    assert_eq!(created["settings"]["client_secret_set"], true);
    assert!(!created.to_string().contains(SECRET), "no secret in the result");
    assert!(
        created["callback_url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/user/oauth2/{id}/callback"))
    );

    let tested = root.call("test_auth_source", json!({"id": id})).await.unwrap();
    assert_eq!(tested["ok"], true, "{tested}");
    let listed = root.call("list_auth_sources", json!({})).await.unwrap();
    assert_eq!(listed["sources"][0]["last_test"]["ok"], true);
    assert!(!listed.to_string().contains(SECRET));

    let second = root
        .call("create_auth_source", new_source(&provider, "Other"))
        .await
        .unwrap();
    let second_id = second["id"].as_i64().unwrap();
    let ordered = root
        .call("reorder_auth_sources", json!({"ids": [second_id, id]}))
        .await
        .unwrap();
    assert_eq!(ordered["sources"][0]["id"], second_id);

    let disabled = root
        .call("update_auth_source", json!({"id": id, "enabled": false}))
        .await
        .unwrap();
    assert_eq!(disabled["enabled"], false);
    let name_taken = root
        .call("create_auth_source", new_source(&provider, "company"))
        .await
        .unwrap_err();
    assert_eq!(name_taken["code"], "conflict");
    assert_eq!(name_taken["conflict"], "name_taken");

    let wrong = root
        .call("delete_auth_source", json!({"id": id, "confirm": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(wrong["code"], "invalid");
    root.call("delete_auth_source", json!({"id": id, "confirm": "Company"}))
        .await
        .unwrap();
    let left = root.call("list_auth_sources", json!({})).await.unwrap();
    assert_eq!(left["sources"].as_array().unwrap().len(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn a_source_that_does_not_work_is_a_result_not_an_error() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let root = connect(
        &server.url("/mcp?toolsets=admin"),
        Some(&create_token(ctx, "root", "all").await),
    )
    .await;
    // Nothing listens at the issuer.
    let created = root
        .call(
            "create_auth_source",
            json!({"name": "Dead", "oidc": {"provider": "generic", "issuer_url": "http://127.0.0.1:1",
                "client_id": "x", "client_secret": "y"}}),
        )
        .await
        .unwrap();
    let tested = root
        .call("test_auth_source", json!({"id": created["id"]}))
        .await
        .unwrap();
    assert_eq!(tested["ok"], false);
    server.shutdown().await;
}

#[tokio::test]
async fn invalid_settings_name_the_field() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let root = connect(
        &server.url("/mcp?toolsets=admin"),
        Some(&create_token(ctx, "root", "all").await),
    )
    .await;
    let error = root
        .call(
            "create_auth_source",
            json!({"name": "X", "oidc": {"provider": "generic", "client_id": "c"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], "invalid", "{error}");
    server.shutdown().await;
}

#[tokio::test]
async fn the_local_password_switch_needs_an_enabled_source_and_others_cannot_use_the_tools() {
    let server = TestServer::start().await;
    let provider = TestOidcProvider::start(Algorithm::Es256).await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let url = server.url("/mcp?toolsets=admin");
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;

    let refused = root
        .call("set_local_password_policy", json!({"disabled": true}))
        .await
        .unwrap_err();
    assert_eq!(refused["conflict"], "last_sign_in_method");
    root.call("create_auth_source", new_source(&provider, "Company"))
        .await
        .unwrap();
    let on = root
        .call("set_local_password_policy", json!({"disabled": true}))
        .await
        .unwrap();
    assert_eq!(on["disabled"], true);

    for (tool, args) in [
        ("list_auth_sources", json!({})),
        ("create_auth_source", new_source(&provider, "Mine")),
        ("set_local_password_policy", json!({"disabled": false})),
    ] {
        let error = alice.call(tool, args).await.unwrap_err();
        assert!(
            error["code"] == "forbidden" || error["code"] == "unknown_tool",
            "{tool}: {error}"
        );
    }
    server.shutdown().await;
}

#[tokio::test]
async fn linked_accounts_are_listed_for_their_owner() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    let alice = connect(
        &server.url("/mcp?toolsets=users"),
        Some(&create_token(ctx, "alice", "all").await),
    )
    .await;
    let listed = alice.call("list_linked_accounts", json!({})).await.unwrap();
    assert_eq!(listed["accounts"].as_array().unwrap().len(), 0);
    let missing = alice
        .call("unlink_linked_account", json!({"id": 4711}))
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");
    server.shutdown().await;
}
