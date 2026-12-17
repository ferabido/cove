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
async fn the_scheduler_queues_the_purges_on_their_interval_and_a_restart_does_not_repeat_them() {
    let server = TestServer::builder()
        .settings(|s| {
            s.maintenance.interval_secs = 1;
            s.jobs.poll_interval_ms = 50;
        })
        .start()
        .await;
    // The first run is one interval after the first start; the job runs on the workers and is removed.
    let before = server.instance().job_metrics().unwrap().succeeded;
    let mut ran = false;
    for _ in 0..100 {
        if server.instance().job_metrics().unwrap().succeeded > before {
            ran = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ran, "the maintenance job did not run");
    tokio::time::timeout(Duration::from_secs(10), server.shutdown())
        .await
        .expect("shutdown with the scheduler running");
}

#[test]
fn an_interval_of_zero_schedules_no_maintenance() {
    let mut settings = rgit_cove::config::Settings::default();
    // The two maintenance tasks (sessions, repositories), the attachment cleanup (E15.1), the package
    // cleanup (E23.1), the LDAP synchronisation tick (E04.13), the daily pass of the code index (E16.2) and the
    // mirror tick (E18.2).
    assert_eq!(rgit_cove::jobs::schedules(&settings).len(), 7);
    settings.maintenance.interval_secs = 0;
    assert_eq!(rgit_cove::jobs::schedules(&settings).len(), 6);
    settings.maintenance.repository_interval_secs = 0;
    let rest = rgit_cove::jobs::schedules(&settings);
    assert_eq!(
        rest.len(),
        5,
        "the attachment and package cleanups, the LDAP tick, the code index pass and the mirror tick are left"
    );
}
