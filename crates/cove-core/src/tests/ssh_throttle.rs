//! The SSH sign-in throttle (E06.9): a refused key offer is no failure, a connection that tried a key and
//! never signed in is one (a client that carries many keys must not use up its allowance by offering
//! them), and the failures are in the security log.

use super::repos::{Fixture, user};
use super::ssh_keys::{ED25519, ED25519_FP};
use crate::repos::Visibility;
use crate::ssh_keys::{self, AddDeployKey};
use crate::{Actor, PageRequest};

#[tokio::test]
async fn refused_offers_do_not_use_up_the_throttle_but_failed_connections_do() {
    use crate::git_ssh;
    let f = Fixture::new().await;
    let ip = Some("192.0.2.9".parse().unwrap());
    let other = Some("192.0.2.10".parse().unwrap());

    // An agent offers a hundred unknown keys: nothing is counted, the next login works.
    let repo = f.create(f.alice, "r", Visibility::Private).await;
    ssh_keys::add_deploy_key(
        f.ctx(),
        &user(f.alice, false),
        AddDeployKey {
            repo: repo.id.into(),
            title: None,
            key: ED25519.to_owned(),
            write: false,
        },
    )
    .await
    .unwrap();
    for n in 0..100 {
        assert!(
            git_ssh::login(f.ctx(), &format!("SHA256:unknown{n}"), false, ip)
                .await
                .is_none()
        );
    }
    assert!(git_ssh::login(f.ctx(), ED25519_FP, true, ip).await.is_some());
    // Connections that signed in, or only connected, count for nothing either.
    for _ in 0..50 {
        git_ssh::connection_ended(f.ctx(), ip, true, true).await;
        git_ssh::connection_ended(f.ctx(), ip, false, false).await;
    }
    assert!(git_ssh::login(f.ctx(), ED25519_FP, false, ip).await.is_some());

    // Connections that tried and never signed in are failures: after the free ones the address is blocked.
    for _ in 0..crate::sessions::throttle::ACCOUNT_FREE + 1 {
        git_ssh::connection_ended(f.ctx(), ip, true, false).await;
    }
    assert!(git_ssh::login(f.ctx(), ED25519_FP, false, ip).await.is_none());
    assert!(git_ssh::login(f.ctx(), ED25519_FP, true, ip).await.is_none());
    // Another address is not affected; the failures are in the security log, one per connection.
    assert!(git_ssh::login(f.ctx(), ED25519_FP, false, other).await.is_some());
    let log = crate::security_log::list_instance_security_log(
        f.ctx(),
        &Actor::System,
        Default::default(),
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    let failed = log
        .items
        .iter()
        .filter(|e| {
            e.kind == "auth.sign_in" && e.details.get("reason").is_some_and(|r| r == "no_key_accepted")
        })
        .count();
    assert_eq!(failed, 6);
}
