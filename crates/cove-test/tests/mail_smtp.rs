//! The mailer against the in-process SMTP sink (E13.3): STARTTLS and implicit TLS, authentication, and
//! which failures are worth a retry.

use std::time::Duration;

use cove_mail::{Mailer, MailerConfig, Message, Secret, Security, SendError, SmtpSettings, Transport};
use cove_test::smtp::{SinkOptions, SmtpSink};

fn mailer(port: u16, security: Security, credentials: Option<(&str, &str)>, accept_invalid: bool) -> Mailer {
    let mut smtp = SmtpSettings::new("localhost");
    smtp.port = port;
    smtp.security = security;
    smtp.timeout = Duration::from_secs(5);
    smtp.accept_invalid_certs = accept_invalid;
    smtp.credentials = credentials.map(|(u, p)| (u.to_owned(), Secret::new(p)));
    Mailer::new(&MailerConfig {
        from: "Forge <noreply@forge.test>".into(),
        transport: Transport::Smtp(smtp),
    })
    .unwrap()
}

fn message() -> Message {
    let mut m = Message::new("ann@example.org", "Hello \u{e4}\u{f6}", "Plain \u{fc}body");
    m.html = Some("<p>Html body</p>".into());
    m.message_id = Some("<one@forge.test>".into());
    m
}

#[tokio::test]
async fn a_plain_connection_delivers_with_envelope_and_headers() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    mailer(sink.port(), Security::None, None, false)
        .send(&message())
        .await
        .unwrap();
    let mail = &sink.wait_for(1).await[0];
    assert_eq!(mail.mail_from, "noreply@forge.test");
    assert_eq!(mail.rcpt_to, vec!["ann@example.org"]);
    assert!(!mail.tls);
    assert_eq!(mail.header("Message-ID").as_deref(), Some("<one@forge.test>"));
    assert_eq!(mail.header("To").as_deref(), Some("ann@example.org"));
    assert_eq!(mail.text().trim(), "Plain \u{fc}body");
    assert_eq!(mail.html().unwrap().trim(), "<p>Html body</p>");
}

#[tokio::test]
async fn starttls_upgrades_the_connection() {
    let sink = SmtpSink::start(SinkOptions {
        starttls: true,
        ..SinkOptions::default()
    })
    .await;
    mailer(sink.port(), Security::StartTls, None, true)
        .send(&message())
        .await
        .unwrap();
    assert!(sink.wait_for(1).await[0].tls);
}

#[tokio::test]
async fn implicit_tls_works_from_the_first_byte() {
    let sink = SmtpSink::start(SinkOptions {
        implicit_tls: true,
        ..SinkOptions::default()
    })
    .await;
    mailer(sink.port(), Security::Tls, None, true)
        .send(&message())
        .await
        .unwrap();
    assert!(sink.wait_for(1).await[0].tls);
}

#[tokio::test]
async fn an_untrusted_certificate_is_refused_and_worth_a_retry() {
    let sink = SmtpSink::start(SinkOptions {
        starttls: true,
        ..SinkOptions::default()
    })
    .await;
    let error = mailer(sink.port(), Security::StartTls, None, false)
        .send(&message())
        .await
        .unwrap_err();
    assert!(matches!(error, SendError::Temporary(_)), "{error:?}");
    assert!(sink.messages().is_empty());
}

#[tokio::test]
async fn a_server_that_does_not_offer_starttls_is_refused_and_nothing_goes_in_clear() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let error = mailer(sink.port(), Security::StartTls, Some(("u", "p")), true)
        .send(&message())
        .await
        .unwrap_err();
    assert!(matches!(error, SendError::Temporary(_)), "{error:?}");
    assert!(sink.messages().is_empty());
}

#[tokio::test]
async fn authentication_works_with_the_right_password_and_is_permanent_when_wrong() {
    let sink = SmtpSink::start(SinkOptions {
        starttls: true,
        auth: Some(("mailer".into(), "s3cret".into())),
        auth_only_over_tls: true,
        ..SinkOptions::default()
    })
    .await;
    mailer(sink.port(), Security::StartTls, Some(("mailer", "s3cret")), true)
        .send(&message())
        .await
        .unwrap();
    assert_eq!(
        sink.wait_for(1).await[0].authenticated_as.as_deref(),
        Some("mailer")
    );

    let error = mailer(sink.port(), Security::StartTls, Some(("mailer", "wrong")), true)
        .send(&message())
        .await
        .unwrap_err();
    assert!(matches!(error, SendError::Permanent(_)), "{error:?}");
    assert!(!error.to_string().contains("wrong"), "{error}");
    assert_eq!(sink.logins_refused(), 1);
    assert_eq!(sink.messages().len(), 1);
}

#[tokio::test]
async fn a_server_that_wants_a_login_and_gets_none_refuses_for_good() {
    let sink = SmtpSink::start(SinkOptions {
        auth: Some(("mailer".into(), "s3cret".into())),
        ..SinkOptions::default()
    })
    .await;
    let error = mailer(sink.port(), Security::None, None, false)
        .send(&message())
        .await
        .unwrap_err();
    assert!(matches!(error, SendError::Permanent(_)), "{error:?}");
}

#[tokio::test]
async fn temporary_and_permanent_answers_are_told_apart() {
    let temporary = SmtpSink::start(SinkOptions {
        data_reply: Some((451, "4.3.0 try again later".into())),
        ..SinkOptions::default()
    })
    .await;
    let error = mailer(temporary.port(), Security::None, None, false)
        .send(&message())
        .await
        .unwrap_err();
    assert!(matches!(error, SendError::Temporary(_)), "{error:?}");

    let permanent = SmtpSink::start(SinkOptions {
        rcpt_reply: Some((550, "5.1.1 no such user".into())),
        ..SinkOptions::default()
    })
    .await;
    let error = mailer(permanent.port(), Security::None, None, false)
        .send(&message())
        .await
        .unwrap_err();
    assert!(matches!(error, SendError::Permanent(_)), "{error:?}");
}

#[tokio::test]
async fn an_unreachable_server_is_worth_a_retry() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let error = mailer(port, Security::None, None, false)
        .send(&message())
        .await
        .unwrap_err();
    assert!(matches!(error, SendError::Temporary(_)), "{error:?}");
}
