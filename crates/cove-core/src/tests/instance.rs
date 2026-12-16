//! The instance settings (E05.3): defaults, who reads and changes them, validation, persistence.

use std::sync::Arc;

use super::TestCtx;
use crate::instance::{self, InstanceSettings, REPOSITORY_TRASH_DAYS_MAX, UpdateInstanceSettings};
use crate::{Actor, Ctx, Error, FieldError, Scopes, TokenActor, TokenId, UserActor, UserId, codes};

fn token(is_admin: bool, scopes: &str) -> Actor {
    Actor::Token(TokenActor::new(
        UserId::new(1),
        is_admin,
        TokenId::new(9),
        Scopes::parse(scopes).unwrap(),
        None,
        false,
    ))
}

fn admin() -> Actor {
    Actor::User(UserActor::new(UserId::new(1), true))
}

#[tokio::test]
async fn defaults_until_changed() {
    let t = TestCtx::new().await;
    let settings = instance::get_instance_settings(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert_eq!(settings, InstanceSettings::default());
    assert!(!settings.require_sign_in);
    assert_eq!(settings.repository_trash_days, 7);
}

#[tokio::test]
async fn administrators_and_system_read_and_change_them() {
    let t = TestCtx::new().await;
    let change = UpdateInstanceSettings {
        require_sign_in: Some(true),
        ..Default::default()
    };
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (
            Actor::User(UserActor::new(UserId::new(2), false)),
            Error::Forbidden,
        ),
        (token(false, "all"), Error::Forbidden),
        (token(true, "read:admin"), Error::Forbidden),
    ] {
        let result = instance::update_instance_settings(&t.ctx, &actor, change.clone()).await;
        assert_eq!(result, Err(error), "{actor:?}");
    }
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (token(true, "write:repository"), Error::Forbidden),
    ] {
        let result = instance::get_instance_settings(&t.ctx, &actor).await;
        assert_eq!(result, Err(error), "{actor:?}");
    }
    instance::get_instance_settings(&t.ctx, &token(true, "read:admin"))
        .await
        .unwrap();

    let changed = instance::update_instance_settings(&t.ctx, &admin(), change)
        .await
        .unwrap();
    assert!(changed.require_sign_in);
    assert_eq!(changed.repository_trash_days, 7, "fields left out stay");
    let days = UpdateInstanceSettings {
        repository_trash_days: Some(30),
        ..Default::default()
    };
    let changed = instance::update_instance_settings(&t.ctx, &token(true, "write:admin"), days)
        .await
        .unwrap();
    assert_eq!(
        (changed.require_sign_in, changed.repository_trash_days),
        (true, 30)
    );
}

#[tokio::test]
async fn the_trash_period_has_a_maximum() {
    let t = TestCtx::new().await;
    let input = UpdateInstanceSettings {
        repository_trash_days: Some(REPOSITORY_TRASH_DAYS_MAX + 1),
        require_sign_in: Some(true),
        ..Default::default()
    };
    let result = instance::update_instance_settings(&t.ctx, &Actor::System, input).await;
    assert_eq!(
        result,
        Err(Error::Invalid {
            fields: vec![FieldError::new("repository_trash_days", codes::OUT_OF_RANGE)]
        })
    );
    // Nothing was changed.
    let settings = instance::get_instance_settings(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert_eq!(settings, InstanceSettings::default());
}

#[tokio::test]
async fn settings_are_stored_in_the_database() {
    let t = TestCtx::new().await;
    let input = UpdateInstanceSettings {
        require_sign_in: Some(true),
        repository_trash_days: Some(0),
        ..Default::default()
    };
    instance::update_instance_settings(&t.ctx, &Actor::System, input)
        .await
        .unwrap();
    // A new context on the same store (a restart) reads them.
    let again = Ctx::builder(t.store.clone())
        .clock(Arc::clone(&t.clock) as Arc<dyn crate::Clock>)
        .build()
        .await
        .unwrap();
    let settings = instance::get_instance_settings(&again, &Actor::System)
        .await
        .unwrap();
    assert!(settings.require_sign_in);
    assert_eq!(settings.repository_trash_days, 0);
}

#[tokio::test]
async fn the_default_toolsets_are_a_setting_with_checked_names() {
    let t = TestCtx::new().await;
    let settings = instance::get_instance_settings(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert_eq!(
        settings.mcp_default_toolsets,
        ["instance", "repositories", "code", "pulls"]
    );
    assert_eq!(
        instance::mcp_default_toolsets(&t.ctx),
        settings.mcp_default_toolsets
    );

    // Names are checked, ordered like the toolsets and kept once; nothing changes on an error.
    let bad = UpdateInstanceSettings {
        mcp_default_toolsets: Some(vec!["issues".into(), "nope".into()]),
        ..Default::default()
    };
    assert_eq!(
        instance::update_instance_settings(&t.ctx, &Actor::System, bad).await,
        Err(Error::Invalid {
            fields: vec![FieldError::new("mcp_default_toolsets", codes::INVALID)]
        })
    );
    assert_eq!(
        instance::mcp_default_toolsets(&t.ctx),
        ["instance", "repositories", "code", "pulls"]
    );
    let good = UpdateInstanceSettings {
        mcp_default_toolsets: Some(vec!["pulls".into(), "issues".into(), "pulls".into()]),
        ..Default::default()
    };
    let changed = instance::update_instance_settings(&t.ctx, &Actor::System, good)
        .await
        .unwrap();
    assert_eq!(changed.mcp_default_toolsets, ["issues", "pulls"]);
    assert_eq!(instance::mcp_default_toolsets(&t.ctx), ["issues", "pulls"]);

    // Only administrators change it, and an empty list is allowed.
    let empty = UpdateInstanceSettings {
        mcp_default_toolsets: Some(Vec::new()),
        ..Default::default()
    };
    assert_eq!(
        instance::update_instance_settings(&t.ctx, &token(false, "all"), empty.clone()).await,
        Err(Error::Forbidden)
    );
    instance::update_instance_settings(&t.ctx, &admin(), empty)
        .await
        .unwrap();
    assert!(instance::mcp_default_toolsets(&t.ctx).is_empty());
}
