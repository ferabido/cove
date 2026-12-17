//! Two contexts on one database (two processes) with a relay between them: a change made through one is
//! seen by the other without a restart (E14.17).

use std::time::Duration;

use super::TestCtx;
use crate::invalidation::LocalHub;
use crate::setup::{self, SetupInput, SetupToken};
use crate::users::{self, CreateUser, Password};
use crate::{Actor, Ctx, instance};

async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..200 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not reached: {what}");
}

async fn peer(t: &TestCtx, hub: &LocalHub) -> Ctx {
    Ctx::builder(t.store.clone())
        .fallback_base_url("http://localhost:1")
        .invalidation_relay(hub.peer())
        .build()
        .await
        .unwrap()
}

#[tokio::test]
async fn settings_changed_in_one_process_reach_the_other() {
    let t = TestCtx::new().await;
    let hub = LocalHub::new();
    let (a, b) = (peer(&t, &hub).await, peer(&t, &hub).await);
    assert!(!b.instance().require_sign_in);

    instance::update_instance_settings(
        &a,
        &Actor::System,
        instance::UpdateInstanceSettings {
            require_sign_in: Some(true),
            repository_trash_days: Some(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    eventually("the other process sees the settings", || {
        let seen = b.instance();
        seen.require_sign_in && seen.repository_trash_days == 30
    })
    .await;

    // The registration policy is part of the settings too.
    users::update_registration_settings(
        &b,
        &Actor::System,
        users::UpdateRegistrationSettings {
            policy: Some(users::RegistrationPolicy::Open),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    eventually("the policy reaches the first process", || {
        a.instance().registration == users::RegistrationPolicy::Open
    })
    .await;
    // The change of B did not undo the one of A.
    assert!(a.instance().require_sign_in);
}

#[tokio::test]
async fn the_setup_of_one_process_names_the_instance_in_the_other() {
    let t = TestCtx::new().await;
    let hub = LocalHub::new();
    let (a, b) = (peer(&t, &hub).await, peer(&t, &hub).await);
    let token = SetupToken::generate().unwrap();
    setup::complete_setup(
        &a,
        &token,
        SetupInput {
            token: token.expose().to_owned(),
            admin: CreateUser {
                name: "root".into(),
                email: "root@example.com".into(),
                password: Some(Password::new("a long setup passphrase")),
                ..Default::default()
            },
            instance_name: Some("Shared forge".into()),
            base_url: Some("https://git.example.org".into()),
        },
    )
    .await
    .unwrap();
    eventually("the name and the URL reach the other process", || {
        b.instance_name() == "Shared forge" && b.base_url() == "https://git.example.org"
    })
    .await;
}

#[tokio::test]
async fn a_url_from_the_configuration_is_not_replaced_by_the_stored_one() {
    let t = TestCtx::new().await;
    let hub = LocalHub::new();
    let a = peer(&t, &hub).await;
    let pinned = Ctx::builder(t.store.clone())
        .base_url("http://configured:1")
        .invalidation_relay(hub.peer())
        .build()
        .await
        .unwrap();
    let token = SetupToken::generate().unwrap();
    setup::complete_setup(
        &a,
        &token,
        SetupInput {
            token: token.expose().to_owned(),
            admin: CreateUser {
                name: "root".into(),
                email: "root@example.com".into(),
                password: Some(Password::new("a long setup passphrase")),
                ..Default::default()
            },
            instance_name: Some("Named".into()),
            base_url: Some("https://git.example.org".into()),
        },
    )
    .await
    .unwrap();
    eventually("the name arrives", || pinned.instance_name() == "Named").await;
    assert_eq!(pinned.base_url(), "http://configured:1");
}

#[tokio::test]
async fn without_a_relay_nothing_is_published_and_nothing_breaks() {
    let t = TestCtx::new().await;
    instance::update_instance_settings(
        &t.ctx,
        &Actor::System,
        instance::UpdateInstanceSettings {
            require_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(t.ctx.instance().require_sign_in);
}
