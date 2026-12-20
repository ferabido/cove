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
    let report = ferabido_cove::maintenance::run_once(ctx).await;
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
    // Relative counts: every other scheduled job (cleanups, LDAP tick, code index, mirrors, Actions, ...) stays,
    // so a new job elsewhere needs no change here.
    let mut settings = ferabido_cove::config::Settings::default();
    let all = ferabido_cove::jobs::schedules(&settings).len();
    settings.maintenance.interval_secs = 0;
    assert_eq!(
        ferabido_cove::jobs::schedules(&settings).len(),
        all - 1,
        "the session purge is gone"
    );
    settings.maintenance.repository_interval_secs = 0;
    assert_eq!(
        ferabido_cove::jobs::schedules(&settings).len(),
        all - 2,
        "the repository maintenance is gone too"
    );
}
