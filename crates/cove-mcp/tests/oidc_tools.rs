//! The OpenID Connect key tools of the `admin` toolset (E04.4) through an MCP client: administrators list
//! and rotate the signing keys, others are refused, and no private key is ever in a result.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn administrators_list_and_rotate_the_signing_keys() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let url = server.url("/mcp?toolsets=admin");
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;

    let listed = root.call("list_oidc_signing_keys", json!({})).await.unwrap();
    let keys = listed["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["algorithm"], "ES256");
    assert_eq!(keys[0]["active"], true);
    let first = keys[0]["kid"].as_str().unwrap().to_owned();

    let rotated = root.call("rotate_oidc_signing_key", json!({})).await.unwrap();
    assert_eq!(rotated["active"], true);
    assert_ne!(rotated["kid"].as_str().unwrap(), first);
    let listed = root.call("list_oidc_signing_keys", json!({})).await.unwrap();
    let keys = listed["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0]["kid"], rotated["kid"]);
    assert_eq!(keys[1]["kid"], first.as_str());
    assert_eq!(keys[1]["active"], false);
    assert_eq!(keys[1]["published"], true);
    assert!(!listed.to_string().contains("private"));

    for tool in ["list_oidc_signing_keys", "rotate_oidc_signing_key"] {
        let error = alice.call(tool, json!({})).await.unwrap_err();
        assert_eq!(error["code"], "forbidden", "{tool}: {error}");
    }
    // The read scope lists but does not rotate (the tool is not even offered to it).
    let reader = connect(&url, Some(&create_token(ctx, "root", "read:admin").await)).await;
    reader.call("list_oidc_signing_keys", json!({})).await.unwrap();
    assert!(
        reader
            .try_call_raw("rotate_oidc_signing_key", json!({}))
            .await
            .is_err()
    );
    server.shutdown().await;
}
