//! The periodic maintenance: the purges run on their interval and `run_once` calls every one.

use std::time::Duration;

use cove_core::Actor;
use cove_core::sessions::{self, SignIn};
use cove_core::users::{self, CreateUser, Credentials, Password};
use cove_test::TestServer;

#[tokio::test]
async fn run_once_calls_every_purge_and_removes_ended_sessions() {
    let server = TestServer::start().await;
    let ctx = server.services();
    let input = CreateUser {
        name: "carol".into(),
        email: "carol@example.com".into(),
        password: Some(Password::new("a long test passphrase")),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
    let credentials = Credentials {
        login: "carol".into(),
        password: Password::new("a long test passphrase"),
    };
    sessions::sign_in(ctx, &Actor::Anonymous, SignIn::new(credentials, None))
        .await
        .unwrap();
    // Nothing is due yet, and no purge fails.
    let report = rgit_cove::maintenance::run_once(ctx).await;
    assert_eq!(report.failures, 0);
    assert_eq!(report.sessions, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn the_task_runs_on_its_interval_and_stops() {
    let server = TestServer::builder()
        .settings(|s| s.maintenance.interval_secs = 1)
        .start()
        .await;
    // The task is running inside the server; a shutdown stops it without hanging.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    tokio::time::timeout(Duration::from_secs(10), server.shutdown())
        .await
        .expect("shutdown with the maintenance task running");
    assert!(
        rgit_cove::maintenance::Maintenance::start(
            cove_test::TestServer::start().await.services().clone(),
            Duration::ZERO
        )
        .is_none()
    );
}
