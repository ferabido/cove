//! The mail pipeline of a running server (E13.3): a service queues `mail.send`, the worker renders and
//! delivers through the mailer to the in-process SMTP sink, retries temporary failures and parks permanent
//! ones as dead jobs.

use std::time::Duration;

use cove_core::jobs::{self, JobQuery, JobState};
use cove_core::{Actor, PageRequest, codes, mail};
use cove_test::TestServer;
use cove_test::smtp::{SinkOptions, SmtpSink};

async fn server_with(
    sink: &SmtpSink,
    change: impl FnOnce(&mut ferabido_cove::config::Settings),
) -> TestServer {
    let port = sink.port();
    TestServer::builder()
        .settings(move |s| {
            s.mail.enabled = true;
            s.mail.host = "localhost".into();
            s.mail.port = port;
            s.mail.security = ferabido_cove::config::MailSecurity::None;
            s.mail.from = "Forge <noreply@forge.test>".into();
            s.jobs.poll_interval_ms = 50;
            s.jobs.backoff_base_secs = 1;
            s.jobs.backoff_max_secs = 1;
            change(s);
        })
        .start()
        .await
}

async fn jobs_in(server: &TestServer, state: Option<JobState>) -> Vec<jobs::JobInfo> {
    jobs::list_jobs(
        server.services(),
        &Actor::System,
        JobQuery { state, name: None },
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap()
    .items
}

async fn wait_until<F: std::future::Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    for _ in 0..400 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn a_test_mail_is_queued_rendered_and_delivered() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let server = server_with(&sink, |_| {}).await;
    mail::send_test_mail(server.services(), &Actor::System, " root@example.org ")
        .await
        .unwrap();
    let mails = sink.wait_for(1).await;
    let mail = &mails[0];
    assert_eq!(mail.rcpt_to, vec!["root@example.org"]);
    assert_eq!(mail.mail_from, "noreply@forge.test");
    assert!(mail.header("Subject").unwrap().contains("Test message"));
    assert_eq!(mail.header("Auto-Submitted").as_deref(), Some("auto-generated"));
    assert!(mail.text().contains("sending e-mail works"));
    assert!(mail.html().unwrap().contains("<html lang=\"en\">"));
    // The job is gone once it is delivered.
    wait_until("the job to disappear", || async {
        jobs_in(&server, None).await.is_empty()
    })
    .await;
    server.shutdown().await;
}

#[tokio::test]
async fn a_temporary_failure_is_retried_until_the_server_recovers() {
    let sink = SmtpSink::start(SinkOptions {
        data_reply: Some((451, "4.3.0 try again later".into())),
        ..SinkOptions::default()
    })
    .await;
    let server = server_with(&sink, |_| {}).await;
    mail::send_test_mail(server.services(), &Actor::System, "root@example.org")
        .await
        .unwrap();
    wait_until("a failed attempt", || async {
        jobs_in(&server, Some(JobState::Pending))
            .await
            .first()
            .is_some_and(|job| job.attempts >= 1 && job.last_error.is_some())
    })
    .await;
    assert!(sink.messages().is_empty());
    sink.set_data_reply(None);
    let mails = sink.wait_for(1).await;
    assert_eq!(mails[0].rcpt_to, vec!["root@example.org"]);
    server.shutdown().await;
}

#[tokio::test]
async fn a_refused_login_is_permanent_and_never_shows_the_password() {
    let sink = SmtpSink::start(SinkOptions {
        auth: Some(("mailer".into(), "right-password".into())),
        ..SinkOptions::default()
    })
    .await;
    let server = server_with(&sink, |s| {
        s.mail.user = Some("mailer".into());
        s.mail.password = Some("wrong-password".into());
    })
    .await;
    mail::send_test_mail(server.services(), &Actor::System, "root@example.org")
        .await
        .unwrap();
    wait_until("a dead job", || async {
        !jobs_in(&server, Some(JobState::Dead)).await.is_empty()
    })
    .await;
    let dead = &jobs_in(&server, Some(JobState::Dead)).await[0];
    assert_eq!(dead.attempts, 1, "a permanent error is not retried");
    let error = dead.last_error.clone().unwrap();
    assert!(!error.contains("wrong-password") && !dead.payload.contains("wrong-password"));
    assert!(sink.messages().is_empty());
    assert_eq!(sink.logins_refused(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn the_password_file_wins_and_a_good_login_delivers() {
    let sink = SmtpSink::start(SinkOptions {
        auth: Some(("mailer".into(), "from-the-file".into())),
        ..SinkOptions::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mail-password");
    std::fs::write(&file, "from-the-file\n").unwrap();
    let server = server_with(&sink, |s| {
        s.mail.user = Some("mailer".into());
        s.mail.password = Some("ignored".into());
        s.mail.password_file = Some(file.clone());
    })
    .await;
    mail::send_test_mail(server.services(), &Actor::System, "root@example.org")
        .await
        .unwrap();
    assert_eq!(
        sink.wait_for(1).await[0].authenticated_as.as_deref(),
        Some("mailer")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn without_mail_enabled_nothing_is_queued() {
    let server = TestServer::start().await;
    let error = mail::send_test_mail(server.services(), &Actor::System, "root@example.org")
        .await
        .unwrap_err();
    assert!(matches!(error, cove_core::Error::Conflict { code } if code == codes::MAIL_DISABLED));
    assert!(jobs_in(&server, None).await.is_empty());
    let error = mail::send_test_mail(server.services(), &Actor::System, "not an address")
        .await
        .unwrap_err();
    assert!(matches!(error, cove_core::Error::Invalid { .. }));
    server.shutdown().await;
}

#[tokio::test]
async fn the_log_transport_writes_the_message_to_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("mails");
    let server = TestServer::builder()
        .settings({
            let out = out.clone();
            move |s| {
                s.mail.enabled = true;
                s.mail.transport = ferabido_cove::config::MailTransport::Log;
                s.mail.log_dir = Some(out);
                s.jobs.poll_interval_ms = 50;
            }
        })
        .start()
        .await;
    mail::send_test_mail(server.services(), &Actor::System, "root@example.org")
        .await
        .unwrap();
    wait_until("the mail file", || {
        let out = out.clone();
        async move { std::fs::read_dir(&out).is_ok_and(|mut d| d.next().is_some()) }
    })
    .await;
    let file = std::fs::read_dir(&out).unwrap().next().unwrap().unwrap().path();
    let text = std::fs::read_to_string(file).unwrap();
    assert!(text.contains("To: root@example.org") && text.contains("Test message"));
    server.shutdown().await;
}
