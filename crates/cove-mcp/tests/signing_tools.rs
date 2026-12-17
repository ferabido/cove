//! The signing tools (E20.4 to E20.7) through an MCP client: register keys, verify signatures, the
//! settings of the instance, the protection option.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

const PGP_KEY: &str = include_str!("../../cove-core/src/signing/testdata/ed25519.pub.asc");

#[tokio::test]
async fn signing_key_tools() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    create_user(ctx, "root", None, true).await;
    let url = server.url("/mcp?toolsets=all");
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;

    let key = alice
        .call("add_signing_key", json!({"key": PGP_KEY}))
        .await
        .unwrap();
    assert_eq!(key["kind"], "openpgp", "{key}");
    assert_eq!(key["key_type"], "ed25519");
    assert_eq!(key["title"]["untrusted"], true);
    assert_eq!(key["addresses"][0]["email"], "alice@example.com");
    let id = key["id"].as_i64().unwrap();
    let fingerprint = key["fingerprint"].as_str().unwrap().to_owned();

    // Another account cannot take the key, and a secret key is refused.
    assert!(
        bob.call("add_signing_key", json!({"key": PGP_KEY}))
            .await
            .is_err()
    );
    assert!(
        bob.call(
            "add_signing_key",
            json!({"key": "-----BEGIN PGP PRIVATE KEY BLOCK-----\n\nAAAA\n-----END PGP PRIVATE KEY BLOCK-----"})
        )
        .await
        .is_err()
    );
    let list = alice.call("list_signing_keys", json!({})).await.unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");

    // A wrong confirmation changes nothing.
    assert!(
        alice
            .call("delete_signing_key", json!({"key": id, "confirm": "nope"}))
            .await
            .is_err()
    );
    assert!(
        bob.call("delete_signing_key", json!({"key": id, "confirm": fingerprint}))
            .await
            .is_err()
    );

    // The settings are for administrators.
    assert!(alice.call("get_signing_settings", json!({})).await.is_err());
    let settings = root
        .call(
            "update_signing_settings",
            json!({"trust_model": "committer", "instance_rule": "always"}),
        )
        .await
        .unwrap();
    assert_eq!(settings["trust_model"], "committer", "{settings}");
    assert_eq!(settings["instance_rule"], "always");
    assert!(
        settings["instance_public_key"]
            .as_str()
            .unwrap()
            .starts_with("ssh-ed25519 ")
    );

    // Commits the instance creates are signed with its key and verify.
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let repo_id = repo["id"].as_i64().unwrap();
    alice
        .call(
            "commit_files",
            json!({"repository": repo_id, "branch": "main", "message": "Start",
                   "files": [{"action": "write", "path": "a.txt", "content": "x\n"}]}),
        )
        .await
        .unwrap();
    let commit = alice
        .call("get_commit", json!({"repository": repo_id, "rev": "main"}))
        .await
        .unwrap();
    assert_eq!(commit["signature"]["state"], "verified", "{commit}");
    assert_eq!(commit["signature"]["reason"], "instance_key");
    let id_of_commit = commit["id"].as_str().unwrap().to_owned();
    let checked = bob
        .call(
            "verify_signatures",
            json!({"repository": repo_id, "objects": [id_of_commit]}),
        )
        .await
        .unwrap();
    assert_eq!(checked["results"][0]["state"], "verified", "{checked}");

    alice
        .call("delete_signing_key", json!({"key": id, "confirm": fingerprint}))
        .await
        .unwrap();
    let list = alice.call("list_signing_keys", json!({})).await.unwrap();
    assert!(list["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn protection_rule_option_for_signed_commits() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    let url = server.url("/mcp?toolsets=all");
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;
    let repo = alice
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "private"}),
        )
        .await
        .unwrap();
    let rule = alice
        .call(
            "create_protection_rule",
            json!({"repository": repo["id"], "kind": "branch", "pattern": "main", "require_signed_commits": true}),
        )
        .await
        .unwrap();
    assert_eq!(rule["require_signed_commits"], true, "{rule}");
    let rule = alice
        .call(
            "update_protection_rule",
            json!({"repository": repo["id"], "rule": rule["id"], "require_signed_commits": false}),
        )
        .await
        .unwrap();
    assert_eq!(rule["require_signed_commits"], false);
}
