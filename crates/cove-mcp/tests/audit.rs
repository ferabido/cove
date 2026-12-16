//! The audit trail of tool calls (E03.9) through the MCP layer: calls appear with actor, token, target and
//! outcome; secrets never do; only administrators query it.

mod support;

use std::time::{Duration, Instant};

use cove_mcp::tools::{admin, tokens};
use cove_mcp::{Budget, Effect, Registry, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use cove_test::TestServer;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use support::{connect, create_token, create_user, mcp_with, serve};

const SECRET_PASSWORD: &str = "correct-horse-battery-staple";
const SECRET_LABEL: &str = "declared-secret-label";
const SECRET_RESULT: &str = "cove_result-token-value-0123456789";

#[allow(dead_code)]
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SecretInput {
    /// Fine to record.
    note: String,
    /// A secret by its name.
    password: String,
    /// A secret by declaration.
    #[schemars(extend("x-secret" = true))]
    label: String,
    /// Makes the call fail.
    #[serde(default)]
    fail: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
struct SecretOutput {
    token: String,
}

impl ToolOutput for SecretOutput {}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .toolset(Toolset {
            name: "test",
            title: "Test",
            description: "Tools of the tests.",
        })
        // The real toolsets, not on by default: the clients ask for them in the URL.
        .toolset(cove_mcp::tools::USERS)
        .toolset(cove_mcp::tools::ADMIN);
    registry.add(
        ToolSpec {
            name: "make_secret",
            title: "Make a secret",
            description: "Takes secret arguments and returns a secret.",
            toolset: "test",
            effect: Effect::Write { idempotent: false },
            open_world: false,
            scopes: &[],
            budget: Budget::DEFAULT,
        },
        |call: ToolCall, input: SecretInput| async move {
            call.set_target("thing:7");
            if input.fail {
                return Err(ToolError::new("conflict", "No."));
            }
            Ok(SecretOutput {
                token: SECRET_RESULT.to_owned(),
            })
        },
    );
    admin::register(&mut registry);
    tokens::register(&mut registry);
    registry
}

/// Lists the trail until it holds at least `count` calls (recording runs after the answer).
async fn trail(client: &support::Client, count: usize, arguments: Value) -> Value {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let page = client
            .call("list_tool_calls", arguments.clone())
            .await
            .expect("list_tool_calls");
        if page["items"].as_array().unwrap().len() >= count {
            return page;
        }
        assert!(
            Instant::now() < until,
            "the trail never reached {count} calls: {page}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn calls_appear_in_the_trail_and_secrets_never_do() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    create_user(ctx, "alice", None, false).await;
    let root_token = create_token(ctx, "root", "all").await;
    let alice_token = create_token(ctx, "alice", "all").await;
    let mcp = mcp_with(ctx, registry(), Duration::from_secs(30));
    let (url, _task) = serve(&mcp).await;
    let url = format!("{url}?toolsets=test,users,admin");

    let alice = connect(&url, Some(&alice_token)).await;
    let arguments = json!({
        "note": "hello", "password": SECRET_PASSWORD, "label": SECRET_LABEL, "fail": false
    });
    let result = alice.call("make_secret", arguments.clone()).await.unwrap();
    assert_eq!(result["token"], SECRET_RESULT);
    let mut failing = arguments.clone();
    failing["fail"] = json!(true);
    alice.call("make_secret", failing).await.unwrap_err();
    // A tool that does not exist is recorded too.
    let _ = alice.try_call_raw("no_such_tool", json!({})).await;

    // Non-administrators cannot query the trail.
    let error = alice.call("list_tool_calls", json!({})).await.unwrap_err();
    assert_eq!(error["code"], "forbidden", "{error}");

    let root = connect(&url, Some(&root_token)).await;
    // A real command with a secret result: the token's value must not reach the trail.
    let created = root
        .call(
            "create_token",
            json!({ "name": "audited", "scopes": ["read:user"], "idempotency_key": "audit-test-key-1" }),
        )
        .await
        .expect("create_token");
    let created_secret = created["secret"].as_str().expect("the secret").to_owned();
    // Calls are recorded after their answer, so root's own queries of the trail may land anywhere among
    // the newest entries: leave them out.
    trail(&root, 1, json!({ "tool": "create_token" })).await;
    let page = trail(&root, 12, json!({})).await;
    let items: Vec<Value> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| !(i["tool"] == "list_tool_calls" && i["outcome"] == "ok"))
        .cloned()
        .collect();
    assert_eq!(items[0]["tool"], "create_token");
    let items = &items[1..];
    // Newest first: the refused query, the unknown tool, the failure, the success.
    let tools: Vec<&str> = items.iter().map(|i| i["tool"].as_str().unwrap()).collect();
    assert_eq!(
        tools[..4],
        ["list_tool_calls", "no_such_tool", "make_secret", "make_secret"]
    );
    let outcomes: Vec<&str> = items.iter().map(|i| i["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes[..4], ["forbidden", "unknown_tool", "conflict", "ok"]);
    let ok = &items[3];
    assert_eq!(ok["actor"], "token");
    assert!(ok["user_id"].is_i64() && ok["token_id"].is_i64());
    assert_eq!(ok["target"], "thing:7");
    assert!(ok["duration_ms"].is_u64());
    assert!(ok["at"].as_str().unwrap().ends_with('Z'));
    let recorded = ok["arguments"]["text"].as_str().unwrap();
    let recorded: Value = serde_json::from_str(recorded).unwrap();
    assert_eq!(recorded["note"], "hello");
    assert_eq!(recorded["password"], "[redacted]");
    assert_eq!(recorded["label"], "[redacted]");

    // Filters.
    let only_ok = trail(&root, 1, json!({ "tool": "make_secret", "outcome": "ok" })).await;
    assert_eq!(only_ok["items"].as_array().unwrap().len(), 1);
    let user_id = ok["user_id"].as_i64().unwrap();
    let by_user = trail(&root, 2, json!({ "user_id": user_id, "limit": 2 })).await;
    assert_eq!(by_user["items"].as_array().unwrap().len(), 2);
    assert!(by_user["next_cursor"].is_string());
    let bad = root
        .call("list_tool_calls", json!({ "since": "yesterday" }))
        .await
        .unwrap_err();
    assert_eq!(bad["code"], "invalid");

    // Neither a secret value nor the token value is anywhere: not in what the tool lists, not in the
    // stored rows.
    let everything = trail(&root, 5, json!({})).await.to_string();
    let stored = stored_rows(&server).await;
    for text in [&everything, &stored] {
        for secret in [
            SECRET_PASSWORD,
            SECRET_LABEL,
            SECRET_RESULT,
            &alice_token,
            &root_token,
            &created_secret,
            "audit-test-key-1",
        ] {
            assert!(!text.contains(secret), "a secret is in the trail: {text}");
        }
    }
    alice.close().await;
    root.close().await;
    server.shutdown().await;
}

/// Every column of every stored row, as text, read straight from the database file.
async fn stored_rows(server: &TestServer) -> String {
    use cove_core::audit::{self, ToolCallQuery};
    use cove_core::{Actor, PageRequest};
    let mut text = String::new();
    let mut page = PageRequest::first().with_limit(100);
    loop {
        let result =
            audit::list_tool_calls(server.services(), &Actor::System, ToolCallQuery::default(), page)
                .await
                .unwrap();
        text.push_str(&format!("{:?}", result.items));
        match result.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(100),
            None => return text,
        }
    }
}
