//! The deploy key tools (E05.7) through an MCP client: add (read-only by default, read-write on request),
//! list, get, delete with confirmation, who may, and the conflicts with user keys.

mod support;

use cove_test::{SshClient, TestServer};
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn deploy_key_tools() {
    let Some(ssh) = SshClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    for name in ["owner", "bob"] {
        create_user(ctx, name, None, false).await;
    }
    let url = server.url("/mcp?toolsets=all");
    let owner = connect(&url, Some(&create_token(ctx, "owner", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;
    let reader = connect(&url, Some(&create_token(ctx, "owner", "read:repository").await)).await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "private"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    let other = owner
        .call(
            "create_repository",
            json!({"name": "other", "visibility": "private"}),
        )
        .await
        .unwrap();
    let other_id = other["id"].as_i64().unwrap();

    let ci = ssh.keygen("ci", "ed25519");
    let mirror = ssh.keygen("mirror", "ecdsa");
    let personal = ssh.keygen("personal", "ed25519");

    // Read-only by default; the comment is the title (delimited as user content).
    let read = owner
        .call("add_deploy_key", json!({"repository": id, "key": ci.public}))
        .await
        .unwrap();
    assert_eq!(read["read_only"], true, "{read}");
    assert_eq!(read["fingerprint"], ci.fingerprint);
    assert_eq!(read["repository_id"], id);
    assert_eq!(read["title"]["untrusted"], true);
    assert_eq!(read["title"]["text"], "ci");
    assert_eq!(read["key_type"], "ssh-ed25519");
    assert!(read.get("last_used_at").is_none());
    // The repository by name, an ECDSA key, read-write, a title.
    let write = owner
        .call(
            "add_deploy_key",
            json!({
                "repository": {"owner": "owner", "name": "site"},
                "key": mirror.public,
                "title": "mirror",
                "write": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(write["read_only"], false, "{write}");
    assert_eq!(write["key_type"], "ecdsa-sha2-nistp256");
    assert_eq!(write["title"]["text"], "mirror");

    // A key is a user key or a deploy key, once; also over the other tool.
    let error = owner
        .call(
            "add_deploy_key",
            json!({"repository": other_id, "key": ci.public}),
        )
        .await
        .unwrap_err();
    assert_eq!(error["conflict"], "key_taken", "{error}");
    let error = owner
        .call("add_ssh_key", json!({"key": ci.public}))
        .await
        .unwrap_err();
    assert_eq!(error["conflict"], "key_taken", "{error}");
    owner
        .call("add_ssh_key", json!({"key": personal.public}))
        .await
        .unwrap();
    let error = owner
        .call(
            "add_deploy_key",
            json!({"repository": id, "key": personal.public}),
        )
        .await
        .unwrap_err();
    assert_eq!(error["conflict"], "key_taken", "{error}");
    let error = owner
        .call("add_deploy_key", json!({"repository": id, "key": "not a key"}))
        .await
        .unwrap_err();
    assert_eq!(error["fields"][0]["field"], "key", "{error}");

    // Listing in pages and fetching one; the user key shows in neither.
    let first = owner
        .call("list_deploy_keys", json!({"repository": id, "limit": 1}))
        .await
        .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["fingerprint"], ci.fingerprint);
    let second = owner
        .call(
            "list_deploy_keys",
            json!({"repository": id, "limit": 1, "cursor": first["next_cursor"]}),
        )
        .await
        .unwrap();
    assert_eq!(second["items"][0]["fingerprint"], mirror.fingerprint);
    assert!(second["next_cursor"].is_null() || second.get("next_cursor").is_none());
    let got = owner
        .call("get_deploy_key", json!({"repository": id, "key": write["id"]}))
        .await
        .unwrap();
    assert_eq!(got["public_key"], write["public_key"]);
    assert_eq!(
        owner
            .call("list_deploy_keys", json!({"repository": other_id}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // A key is only found through its own repository.
    let error = owner
        .call(
            "get_deploy_key",
            json!({"repository": other_id, "key": write["id"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], "not_found", "{error}");

    // Others: a user who does not know the private repository, and a token that only reads.
    for call in [
        ("list_deploy_keys", json!({"repository": id})),
        ("get_deploy_key", json!({"repository": id, "key": read["id"]})),
        (
            "add_deploy_key",
            json!({"repository": id, "key": personal.public}),
        ),
        (
            "delete_deploy_key",
            json!({"repository": id, "key": read["id"], "confirm": ci.fingerprint}),
        ),
    ] {
        let error = bob.call(call.0, call.1).await.unwrap_err();
        assert_eq!(error["code"], "not_found", "{} {error}", call.0);
    }
    assert_eq!(
        reader
            .call("list_deploy_keys", json!({"repository": id}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let extra = ssh.keygen("extra", "ed25519");
    assert!(
        reader
            .try_call_raw("add_deploy_key", json!({"repository": id, "key": extra.public}))
            .await
            .is_err()
    );

    // Deleting needs the fingerprint of the key.
    let error = owner
        .call(
            "delete_deploy_key",
            json!({"repository": id, "key": read["id"], "confirm": "nope"}),
        )
        .await
        .unwrap_err();
    assert_eq!(error["fields"][0]["field"], "confirm", "{error}");
    let error = owner
        .call(
            "delete_deploy_key",
            json!({"repository": other_id, "key": read["id"], "confirm": ci.fingerprint}),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], "not_found", "{error}");
    let deleted = owner
        .call(
            "delete_deploy_key",
            json!({"repository": id, "key": read["id"], "confirm": ci.fingerprint}),
        )
        .await
        .unwrap();
    assert_eq!(deleted["id"], read["id"]);
    assert_eq!(
        owner
            .call("list_deploy_keys", json!({"repository": id}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // It can be added again.
    owner
        .call("add_deploy_key", json!({"repository": id, "key": ci.public}))
        .await
        .unwrap();

    for client in [owner, bob, reader] {
        client.close().await;
    }
    server.shutdown().await;
}
