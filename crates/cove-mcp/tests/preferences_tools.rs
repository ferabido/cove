//! The display preferences through an MCP client (E04.7, E08.11): `get_preferences` and
//! `update_preferences`, with the form of address in German.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn language_theme_and_the_form_of_german_are_read_and_changed() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    let url = server.url("/mcp?toolsets=users");
    let alice = connect(&url, Some(&create_token(ctx, "alice", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;

    let defaults = alice.call("get_preferences", json!({})).await.unwrap();
    assert_eq!(
        defaults,
        json!({"language": "", "theme": "system", "german_address": ""})
    );

    let changed = alice
        .call(
            "update_preferences",
            json!({"language": "de", "german_address": "informal"}),
        )
        .await
        .unwrap();
    assert_eq!(
        changed,
        json!({"language": "de", "theme": "system", "german_address": "informal"})
    );
    // Omitted fields stay; an empty form goes back to the instance's default.
    let theme = alice
        .call("update_preferences", json!({"theme": "dark"}))
        .await
        .unwrap();
    assert_eq!(theme["german_address"], "informal");
    assert_eq!(theme["theme"], "dark");
    let cleared = alice
        .call("update_preferences", json!({"german_address": ""}))
        .await
        .unwrap();
    assert_eq!(cleared["german_address"], "");
    assert_eq!(cleared["language"], "de");

    // Only the forms the German catalogues have.
    let bad = alice
        .call("update_preferences", json!({"german_address": "du"}))
        .await
        .unwrap_err();
    assert_eq!(bad["code"], "invalid");

    // Others' preferences are for administrators.
    let denied = bob
        .call("get_preferences", json!({"user": "alice"}))
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    let seen = root
        .call("get_preferences", json!({"user": "alice"}))
        .await
        .unwrap();
    assert_eq!(seen["language"], "de");
}
