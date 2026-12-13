//! The security log tools (E20.2) through an MCP client: your own log, an organization's for its owners,
//! the instance's for administrators.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn each_audience_reads_its_own_view() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    let url = server.url("/mcp?toolsets=users,organizations,admin");
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;

    // Alice's token creation (by create_token above) and an organization of hers are in the log.
    alice
        .call(
            "create_organization",
            json!({ "name": "acme", "idempotency_key": "sec-log-org-1" }),
        )
        .await
        .unwrap();

    let own = alice.call("list_security_log", json!({})).await.unwrap();
    let kinds: Vec<&str> = own["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"token.created"), "{kinds:?}");
    assert!(kinds.contains(&"organization.created"), "{kinds:?}");
    let item = &own["items"][0];
    assert_eq!(item["outcome"], "ok");
    assert!(item["at"].as_str().unwrap().ends_with('Z'));
    assert!(item["details"]["text"].is_string());
    // The filters.
    let only = alice
        .call(
            "list_security_log",
            json!({ "kind": "token.created", "outcome": "ok" }),
        )
        .await
        .unwrap();
    assert!(
        only["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["kind"] == "token.created")
    );
    let bad = alice
        .call("list_security_log", json!({ "since": "yesterday" }))
        .await
        .unwrap_err();
    assert_eq!(bad["code"], "invalid");
    // Bob does not see Alice's organization.
    let bobs = bob.call("list_security_log", json!({})).await.unwrap();
    assert!(!bobs.to_string().contains("organization.created"));

    // The organization's log: for its owner, not for Bob.
    let org = alice
        .call(
            "list_organization_security_log",
            json!({ "organization": "acme" }),
        )
        .await
        .unwrap();
    assert!(
        org["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["organization_id"].is_i64())
    );
    assert!(org.to_string().contains("organization.created"));
    let refused = bob
        .call(
            "list_organization_security_log",
            json!({ "organization": "acme" }),
        )
        .await
        .unwrap_err();
    assert!(
        ["forbidden", "not_found"].contains(&refused["code"].as_str().unwrap()),
        "{refused}"
    );

    // The instance log: administrators only.
    let all = root.call("list_instance_security_log", json!({})).await.unwrap();
    assert!(all.to_string().contains("organization.created"));
    assert_eq!(
        alice
            .call("list_instance_security_log", json!({}))
            .await
            .unwrap_err()["code"],
        "forbidden"
    );
    // No secret value in any of it.
    for text in [own.to_string(), all.to_string()] {
        assert!(!text.contains("cove_"), "a token value in the log: {text}");
    }
    for client in [root, alice, bob] {
        client.close().await;
    }
    server.shutdown().await;
}
