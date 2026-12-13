//! The audit trail of tool calls (E03.9): recording, listing, filters, pagination, retention.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::TestCtx;
use crate::audit::{self, ToolCallQuery, ToolCallRecord};
use crate::instance::{self, UpdateInstanceSettings};
use crate::{Actor, ActorRef, Error, PageRequest, Scopes, TokenActor, TokenId, UserActor, UserId};

fn admin() -> Actor {
    Actor::User(UserActor::new(UserId::new(1), true))
}

fn record(actor: ActorRef, tool: &str, outcome: &str, arguments: Value) -> ToolCallRecord {
    let Value::Object(arguments) = arguments else {
        panic!("an object");
    };
    ToolCallRecord {
        actor,
        tool: tool.to_owned(),
        target: None,
        outcome: outcome.to_owned(),
        duration: Duration::from_millis(12),
        arguments,
        secret_fields: Vec::new(),
    }
}

fn user(id: i64) -> ActorRef {
    ActorRef::User {
        user: UserId::new(id),
    }
}

#[tokio::test]
async fn only_the_system_records_and_only_administrators_read() {
    let t = TestCtx::new().await;
    let rec = || record(user(2), "get_user", "ok", json!({}));
    for actor in [Actor::Anonymous, admin()] {
        assert_eq!(
            audit::record_tool_call(&t.ctx, &actor, rec()).await,
            Err(Error::Forbidden)
        );
    }
    audit::record_tool_call(&t.ctx, &Actor::System, rec())
        .await
        .unwrap();

    let token = |admin, scopes: &str| {
        Actor::Token(TokenActor::new(
            UserId::new(1),
            admin,
            TokenId::new(9),
            Scopes::parse(scopes).unwrap(),
            None,
            false,
        ))
    };
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (
            Actor::User(UserActor::new(UserId::new(2), false)),
            Error::Forbidden,
        ),
        (token(false, "all"), Error::Forbidden),
        (token(true, "read:user"), Error::Forbidden),
    ] {
        let result =
            audit::list_tool_calls(&t.ctx, &actor, ToolCallQuery::default(), PageRequest::first()).await;
        assert_eq!(result.map(|_| ()), Err(error), "{actor:?}");
    }
    for actor in [admin(), Actor::System, token(true, "read:admin")] {
        let page = audit::list_tool_calls(&t.ctx, &actor, ToolCallQuery::default(), PageRequest::first())
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1, "{actor:?}");
    }
}

#[tokio::test]
async fn entries_keep_actor_target_outcome_and_redacted_arguments() {
    let t = TestCtx::new().await;
    let mut call = record(
        ActorRef::Token {
            user: UserId::new(3),
            token: TokenId::new(7),
        },
        "create_user",
        "conflict",
        json!({ "name": "bob", "password": "hunter2" }),
    );
    call.target = Some("user:bob".into());
    audit::record_tool_call(&t.ctx, &Actor::System, call)
        .await
        .unwrap();

    let page = audit::list_tool_calls(&t.ctx, &admin(), ToolCallQuery::default(), PageRequest::first())
        .await
        .unwrap();
    let entry = &page.items[0];
    assert_eq!(
        entry.actor,
        ActorRef::Token {
            user: UserId::new(3),
            token: TokenId::new(7)
        }
    );
    assert_eq!(
        (entry.tool.as_str(), entry.outcome.as_str()),
        ("create_user", "conflict")
    );
    assert_eq!(entry.target.as_deref(), Some("user:bob"));
    assert_eq!(entry.duration_ms, 12);
    assert_eq!(entry.at, super::T0);
    assert_eq!(entry.arguments["name"], "bob");
    assert_eq!(entry.arguments["password"], audit::REDACTED);
    let raw: String = sqlx_raw_arguments(&t).await;
    assert!(!raw.contains("hunter2"), "{raw}");
}

async fn sqlx_raw_arguments(t: &TestCtx) -> String {
    let page = audit::list_tool_calls(&t.ctx, &admin(), ToolCallQuery::default(), PageRequest::first())
        .await
        .unwrap();
    serde_json::to_string(&Value::Object(page.items[0].arguments.clone())).unwrap()
}

#[tokio::test]
async fn filters_and_cursor_pagination_run_newest_first() {
    let t = TestCtx::new().await;
    for i in 0..7 {
        t.clock.advance(Duration::from_secs(60));
        let (actor, tool, outcome) = if i % 2 == 0 {
            (user(2), "list_users", "ok")
        } else {
            (user(3), "get_user", "not_found")
        };
        let mut arguments = Map::new();
        arguments.insert("n".into(), json!(i));
        let mut call = record(actor, tool, outcome, Value::Object(arguments));
        call.duration = Duration::from_millis(i);
        audit::record_tool_call(&t.ctx, &Actor::System, call)
            .await
            .unwrap();
    }
    let list = |query: ToolCallQuery, page: PageRequest| {
        let ctx = t.ctx.clone();
        async move { audit::list_tool_calls(&ctx, &admin(), query, page).await.unwrap() }
    };

    let mut seen = Vec::new();
    let mut page = list(ToolCallQuery::default(), PageRequest::first().with_limit(3)).await;
    loop {
        seen.extend(page.items.iter().map(|e| e.arguments["n"].as_i64().unwrap()));
        match page.next_cursor {
            Some(cursor) => {
                page = list(ToolCallQuery::default(), PageRequest::after(cursor).with_limit(3)).await
            }
            None => break,
        }
    }
    assert_eq!(seen, vec![6, 5, 4, 3, 2, 1, 0]);

    let by_user = list(
        ToolCallQuery {
            user: Some(UserId::new(3)),
            ..ToolCallQuery::default()
        },
        PageRequest::first(),
    )
    .await;
    assert_eq!(by_user.items.len(), 3);
    let by_tool = list(
        ToolCallQuery {
            tool: Some("list_users".into()),
            ..ToolCallQuery::default()
        },
        PageRequest::first(),
    )
    .await;
    assert_eq!(by_tool.items.len(), 4);
    let by_outcome = list(
        ToolCallQuery {
            outcome: Some("not_found".into()),
            ..ToolCallQuery::default()
        },
        PageRequest::first(),
    )
    .await;
    assert_eq!(by_outcome.items.len(), 3);
    // Minutes 1..=7 after T0; [3, 6) holds the calls 2, 3, 4 (minutes 3, 4, 5).
    let by_time = list(
        ToolCallQuery {
            since: Some(super::T0.checked_add(Duration::from_secs(180)).unwrap()),
            until: Some(super::T0.checked_add(Duration::from_secs(360)).unwrap()),
            ..ToolCallQuery::default()
        },
        PageRequest::first(),
    )
    .await;
    assert_eq!(by_time.items.len(), 3);

    let backwards = audit::list_tool_calls(
        &t.ctx,
        &admin(),
        ToolCallQuery {
            since: Some(super::T0.checked_add(Duration::from_secs(360)).unwrap()),
            until: Some(super::T0),
            ..ToolCallQuery::default()
        },
        PageRequest::first(),
    )
    .await;
    assert!(matches!(backwards, Err(Error::Invalid { .. })));
}

#[tokio::test]
async fn purging_removes_what_is_older_than_the_retention() {
    let t = TestCtx::new().await;
    let settings = instance::get_instance_settings(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert_eq!(settings.audit_retention_days, 90);

    audit::record_tool_call(&t.ctx, &Actor::System, record(user(2), "old", "ok", json!({})))
        .await
        .unwrap();
    t.clock.advance(Duration::from_secs(60 * 24 * 3600));
    audit::record_tool_call(&t.ctx, &Actor::System, record(user(2), "middle", "ok", json!({})))
        .await
        .unwrap();
    t.clock.advance(Duration::from_secs(40 * 24 * 3600));
    audit::record_tool_call(&t.ctx, &Actor::System, record(user(2), "new", "ok", json!({})))
        .await
        .unwrap();

    assert_eq!(
        audit::purge_tool_calls(&t.ctx, &admin()).await,
        Err(Error::Forbidden)
    );
    // `old` is 100 days old, `middle` 40: only the first goes with 90 days.
    assert_eq!(audit::purge_tool_calls(&t.ctx, &Actor::System).await, Ok(1));
    let tools = |t: &TestCtx| {
        let ctx = t.ctx.clone();
        async move {
            audit::list_tool_calls(&ctx, &admin(), ToolCallQuery::default(), PageRequest::first())
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|e| e.tool)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(tools(&t).await, ["new", "middle"]);

    instance::update_instance_settings(
        &t.ctx,
        &Actor::System,
        UpdateInstanceSettings {
            audit_retention_days: Some(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(audit::purge_tool_calls(&t.ctx, &Actor::System).await, Ok(1));
    assert_eq!(tools(&t).await, ["new"]);

    instance::update_instance_settings(
        &t.ctx,
        &Actor::System,
        UpdateInstanceSettings {
            audit_retention_days: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    t.clock.advance(Duration::from_secs(1000 * 24 * 3600));
    assert_eq!(audit::purge_tool_calls(&t.ctx, &Actor::System).await, Ok(0));
    let too_long = instance::update_instance_settings(
        &t.ctx,
        &Actor::System,
        UpdateInstanceSettings {
            audit_retention_days: Some(instance::AUDIT_RETENTION_DAYS_MAX + 1),
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(too_long, Err(Error::Invalid { .. })));
}
