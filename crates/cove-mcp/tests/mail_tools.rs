//! The mail tools through an MCP client (E13.3): `send_test_mail` for administrators.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn administrators_queue_a_test_mail_and_others_cannot() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("mails");
    let server = TestServer::builder()
        .settings({
            let out = out.clone();
            move |s| {
                s.mail.enabled = true;
                s.mail.transport = cove_test::MailTransport::Log;
                s.mail.log_dir = Some(out);
                s.jobs.poll_interval_ms = 50;
            }
        })
        .start()
        .await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let url = server.url("/mcp?toolsets=admin");
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;

    let bad = root
        .call("send_test_mail", json!({"to": "nobody"}))
        .await
        .unwrap_err();
    assert_eq!(bad["code"], "invalid");
    let done = root
        .call("send_test_mail", json!({"to": "root@example.org"}))
        .await
        .unwrap();
    assert_eq!(done["to"], "root@example.org");
    for _ in 0..100 {
        if std::fs::read_dir(&out).is_ok_and(|mut d| d.next().is_some()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        std::fs::read_dir(&out).unwrap().next().is_some(),
        "the message was delivered"
    );

    // Other users do not even see the tool.
    let error = alice
        .call("send_test_mail", json!({"to": "alice@example.org"}))
        .await
        .unwrap_err();
    assert!(
        error["code"] == "forbidden" || error["code"] == "unknown_tool",
        "{error}"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn the_tool_reports_that_mail_is_off() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let root = connect(
        &server.url("/mcp?toolsets=admin"),
        Some(&create_token(ctx, "root", "all").await),
    )
    .await;
    let error = root
        .call("send_test_mail", json!({"to": "root@example.org"}))
        .await
        .unwrap_err();
    assert_eq!(error["code"], "conflict");
    assert_eq!(error["conflict"], "mail_disabled");
    server.shutdown().await;
}

#[tokio::test]
async fn users_read_and_change_their_notification_mail_preferences() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    let url = server.url("/mcp?toolsets=notifications");
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;
    let before = alice.call("get_mail_preferences", json!({})).await.unwrap();
    assert_eq!(
        before,
        json!({"mentions": true, "participating": true, "watching": false})
    );
    let after = alice
        .call(
            "update_mail_preferences",
            json!({"watching": true, "participating": false}),
        )
        .await
        .unwrap();
    assert_eq!(
        after,
        json!({"mentions": true, "participating": false, "watching": true})
    );
    assert_eq!(
        alice.call("get_mail_preferences", json!({})).await.unwrap(),
        after
    );
    let nothing = alice
        .call("update_mail_preferences", json!({}))
        .await
        .unwrap_err();
    assert_eq!(nothing["code"], "invalid");
    server.shutdown().await;
}

#[tokio::test]
async fn users_manage_their_e_mail_addresses() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    let url = server.url("/mcp?toolsets=users");
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;
    let list = alice.call("list_email_addresses", json!({})).await.unwrap();
    assert_eq!(list["addresses"].as_array().unwrap().len(), 1);
    assert_eq!(list["addresses"][0]["primary"], true);
    let primary = list["addresses"][0]["id"].as_i64().unwrap();

    let added = alice
        .call("add_email_address", json!({"email": "alice@work.example"}))
        .await
        .unwrap();
    assert_eq!(added["verified"], false);
    assert_eq!(added["primary"], false);
    let id = added["id"].as_i64().unwrap();
    // Taken, invalid, not verified, the primary one.
    let taken = alice
        .call("add_email_address", json!({"email": "bob@example.org"}))
        .await
        .unwrap_err();
    assert_eq!(taken["conflict"], "email_taken");
    let unverified = alice
        .call("set_primary_email_address", json!({"email": id}))
        .await
        .unwrap_err();
    assert_eq!(unverified["conflict"], "unverified_email");
    let on_primary = alice
        .call("remove_email_address", json!({"email": primary}))
        .await
        .unwrap_err();
    assert_eq!(on_primary["conflict"], "primary_email");
    // Mail is off on this instance: no link can be sent.
    let resend = alice
        .call("resend_email_verification", json!({"email": id}))
        .await
        .unwrap_err();
    assert_eq!(resend["conflict"], "mail_disabled");
    alice
        .call(
            "set_email_address_visibility",
            json!({"email": id, "public": true}),
        )
        .await
        .unwrap();
    let list = alice.call("list_email_addresses", json!({})).await.unwrap();
    assert_eq!(list["addresses"][1]["public"], true);
    alice
        .call("remove_email_address", json!({"email": id}))
        .await
        .unwrap();
    let list = alice.call("list_email_addresses", json!({})).await.unwrap();
    assert_eq!(list["addresses"].as_array().unwrap().len(), 1);
    server.shutdown().await;
}
