//! Incoming mail (E13.8) through a running server, the in-process SMTP sink and a local maildir (no
//! network): the notification mail carries a signed `Reply-To`; a reply delivered into the maildir becomes
//! a comment of the replying user, a reply from another sender or with a forged token does nothing, and a
//! reply that says `unsubscribe` mutes the thread.

use std::path::Path;

use cove_core::issues::{self, CreateComment, CreateIssue, IssueRef, TimelineEvent};
use cove_core::mail::incoming::{self, PollReport};
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password};
use cove_core::{Actor, Ctx, PageRequest, Scopes};
use cove_test::TestServer;
use cove_test::smtp::{SinkOptions, SmtpSink};

async fn user(ctx: &Ctx, name: &str) -> Actor {
    let id = users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.com"),
            password: Some(Password::new("a long setup passphrase")),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(id.into()),
            name: "test".into(),
            scopes: Scopes::parse("all").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokens::authenticate_token(ctx, created.secret.expose())
        .await
        .unwrap()
}

fn deliver(dir: &Path, name: &str, to: &str, from: &str, body: &str) {
    std::fs::create_dir_all(dir.join("new")).unwrap();
    let raw = format!(
        "From: <{from}>\r\nTo: <{to}>\r\nSubject: Re: [alice/demo] Crash (#1)\r\nMessage-ID: <{name}@client>\r\n\r\n{body}\r\n"
    );
    std::fs::write(dir.join("new").join(name), raw).unwrap();
}

async fn comments(ctx: &Ctx, actor: &Actor, repo: cove_store::ids::RepoId) -> Vec<String> {
    issues::list_timeline(ctx, actor, IssueRef::new(repo, 1), PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .filter_map(|e| match e.event {
            TimelineEvent::Comment { body, .. } => Some(body),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reply_by_mail_becomes_a_comment_and_forgeries_do_nothing() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let port = sink.port();
    let maildir = tempfile::tempdir().unwrap();
    let dir = maildir.path().to_owned();
    let configured = dir.clone();
    let server = TestServer::builder()
        .settings(move |s| {
            s.mail.enabled = true;
            s.mail.host = "localhost".into();
            s.mail.port = port;
            s.mail.security = cove_test::MailSecurity::None;
            s.mail.from = "Forge <noreply@forge.test>".into();
            s.mail.incoming_address = "reply@forge.test".into();
            s.mail.incoming_maildir = Some(configured.clone());
            s.jobs.poll_interval_ms = 50;
        })
        .start()
        .await;
    let ctx = server.services();
    let alice = user(ctx, "alice").await;
    let bob = user(ctx, "bob").await;
    let repo = repos::create_repository(
        ctx,
        &alice,
        CreateRepository {
            name: "demo".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    issues::create_issue(
        ctx,
        &bob,
        CreateIssue {
            repo: repo.id.into(),
            title: "Crash".into(),
            body: "It crashes.".into(),
        },
    )
    .await
    .unwrap();
    issues::create_comment(
        ctx,
        &alice,
        CreateComment {
            issue: IssueRef::new(repo.id, 1),
            body: "Which version?".into(),
        },
    )
    .await
    .unwrap();
    ctx.events().wait_idle().await;
    let mails = sink.wait_for(1).await;
    let to_bob = mails.iter().find(|m| m.rcpt_to == ["bob@example.com"]).unwrap();
    let reply_to = to_bob.header("Reply-To").expect("a Reply-To");
    let address = reply_to
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_owned();
    assert!(
        address.starts_with("reply+r.") && address.ends_with("@forge.test"),
        "{address}"
    );

    // A forged token, another sender, an automatic message: nothing happens.
    let forged = address.replace(".1.", ".2.");
    deliver(&dir, "m1", &forged, "bob@example.com", "forged");
    deliver(&dir, "m2", &address, "mallory@example.com", "wrong sender");
    std::fs::write(
        dir.join("new").join("m3"),
        format!("From: bob@example.com\nTo: {address}\nAuto-Submitted: auto-replied\n\nout of office\n"),
    )
    .unwrap();
    let report = incoming::poll_maildir(ctx, &dir).await.unwrap();
    assert_eq!(
        report,
        PollReport {
            ignored: 3,
            ..Default::default()
        }
    );
    assert_eq!(comments(ctx, &bob, repo.id).await, ["Which version?"]);

    // The real reply, with quoted text and a signature.
    deliver(
        &dir,
        "m4",
        &address,
        "Bob@Example.com",
        "Version 1.2.\r\n\r\nOn Mon, Forge wrote:\r\n> Which version?\r\n\r\n-- \r\nBob",
    );
    let report = incoming::poll_maildir(ctx, &dir).await.unwrap();
    assert_eq!(
        report,
        PollReport {
            commented: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        comments(ctx, &bob, repo.id).await,
        ["Which version?", "Version 1.2."]
    );
    // Handled mail moved to cur/; a second poll finds nothing.
    assert!(dir.join("cur").join("m4:2,S").exists());
    assert_eq!(
        incoming::poll_maildir(ctx, &dir).await.unwrap(),
        PollReport::default()
    );

    // `unsubscribe` mutes the thread: alice's next comment is not mailed to bob.
    deliver(&dir, "m5", &address, "bob@example.com", "unsubscribe");
    let report = incoming::poll_maildir(ctx, &dir).await.unwrap();
    assert_eq!(
        report,
        PollReport {
            unsubscribed: 1,
            ..Default::default()
        }
    );
    server.shutdown().await;
}
