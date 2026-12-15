//! Notification e-mails through a running server and the in-process SMTP sink (E13.4): the mail of a new
//! comment arrives threaded, in the user's language, with the unsubscribe headers; the one-click request
//! mutes the thread without a session; mail goes to nobody who did not ask for it.

use cove_core::issues::{self, CreateComment, CreateIssue, IssueRef};
use cove_core::mail::{self, UpdateMailPreferences};
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password, UpdatePreferences, UserRef};
use cove_core::{Actor, Ctx, Scopes};
use cove_test::smtp::{SinkOptions, SmtpSink};
use cove_test::{TestClient, TestServer};

async fn user(ctx: &Ctx, name: &str) -> Actor {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new("a long setup passphrase")),
        ..Default::default()
    };
    let id = users::create_user(ctx, &Actor::System, input).await.unwrap().id;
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

async fn start(sink: &SmtpSink) -> TestServer {
    let server = start_unset(sink).await;
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new("a long setup passphrase")),
        ..Default::default()
    };
    users::bootstrap_admin(server.services(), &Actor::System, admin)
        .await
        .unwrap();
    server
}

async fn start_unset(sink: &SmtpSink) -> TestServer {
    let port = sink.port();
    TestServer::builder()
        .settings(move |s| {
            s.mail.enabled = true;
            s.mail.host = "localhost".into();
            s.mail.port = port;
            s.mail.security = cove_test::MailSecurity::None;
            s.mail.from = "Forge <noreply@forge.test>".into();
            s.jobs.poll_interval_ms = 50;
        })
        .start()
        .await
}

/// The path and query of a URL.
fn local(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.find('/').map(|i| rest[i..].to_owned()).unwrap()
}

#[tokio::test]
async fn a_comment_is_mailed_threaded_in_the_users_language_and_can_be_unsubscribed_with_one_click() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let server = start(&sink).await;
    let ctx = server.services();
    let alice = user(ctx, "alice").await;
    let bob = user(ctx, "bob").await;
    let carol = user(ctx, "carol").await;
    let bob_id = bob.user_id().unwrap();
    users::update_preferences(
        ctx,
        &bob,
        UpdatePreferences {
            user: UserRef::Id(bob_id),
            language: Some("de".into()),
            theme: None,
            german_address: None,
        },
    )
    .await
    .unwrap();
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
    let n = issues::create_issue(
        ctx,
        &bob,
        CreateIssue {
            repo: repo.id.into(),
            title: "Crash on start".into(),
            body: "It crashes.".into(),
        },
    )
    .await
    .unwrap()
    .number;
    for (who, text) in [(&alice, "First reply."), (&carol, "Second reply.")] {
        issues::create_comment(
            ctx,
            who,
            CreateComment {
                issue: IssueRef::new(repo.id, n),
                body: text.into(),
            },
        )
        .await
        .unwrap();
        // The follow-up of one event (who follows now) is settled before the next one comes.
        ctx.events().wait_idle().await;
    }
    // bob (author): two comments by others; alice (author of the first comment): carol's. Nothing for the
    // actors themselves. The opening mail goes to nobody (watching is off by default).
    let mails = sink.wait_for(3).await;
    sink.assert_no_more_than(3, std::time::Duration::from_millis(600))
        .await;
    let to_bob: Vec<_> = mails
        .iter()
        .filter(|m| m.rcpt_to == ["bob@example.com"])
        .collect();
    assert_eq!(to_bob.len(), 2);
    let first = to_bob[0];
    assert!(
        first
            .header("Subject")
            .unwrap()
            .starts_with("Re: [alice/demo] Crash on start (#1)")
    );
    assert_eq!(
        first.header("From").as_deref(),
        Some("Forge <noreply@forge.test>")
    );
    assert!(
        first.text().contains("hat Issue #1 kommentiert"),
        "{}",
        first.text()
    );
    assert!(first.html().unwrap().contains("<html lang=\"de\">"));
    let root = first.header("In-Reply-To").unwrap();
    assert!(root.starts_with("<cove-t") && root.ends_with('>'));
    assert_eq!(first.header("References").as_deref(), Some(root.as_str()));
    assert_ne!(first.header("Message-ID"), to_bob[1].header("Message-ID"));
    assert_eq!(to_bob[1].header("In-Reply-To"), first.header("In-Reply-To"));
    // alice reads English (the instance default).
    let to_alice: Vec<_> = mails
        .iter()
        .filter(|m| m.rcpt_to == ["alice@example.com"])
        .collect();
    assert_eq!(to_alice.len(), 1);
    assert!(to_alice[0].text().contains("commented on issue #1"));
    // No message names another user's address, in any header or body.
    for m in &mails {
        for other in ["alice@example.com", "bob@example.com", "carol@example.com"] {
            if m.rcpt_to != [other] {
                assert!(
                    !m.data.contains(other),
                    "{other} leaks into a mail to {:?}",
                    m.rcpt_to
                );
            }
        }
    }

    // The unsubscribe headers (RFC 8058).
    assert_eq!(
        first.header("List-Unsubscribe-Post").as_deref(),
        Some("List-Unsubscribe=One-Click")
    );
    let header = first.header("List-Unsubscribe").unwrap();
    let url = header.trim_start_matches('<').trim_end_matches('>').to_owned();
    assert!(url.contains("/unsubscribe?token="), "{url}");
    let path = local(&url);

    let client: TestClient = server.client();
    // A GET only asks (link scanners fetch URLs).
    let page = client.get_page(&path).await;
    page.assert_exists("#unsubscribe-question");
    assert!(page.text("#unsubscribe").contains("alice/demo #1"));
    // Still subscribed: another comment is mailed to bob.
    // The one-click POST has no session and no CSRF token.
    let response = client
        .send(
            client
                .reqwest()
                .post(client.url(&path))
                .form(&[("List-Unsubscribe", "One-Click")]),
        )
        .await;
    response.assert_status(200);
    response.page().assert_exists("#unsubscribe-done");
    let before = sink.messages().len();
    issues::create_comment(
        ctx,
        &alice,
        CreateComment {
            issue: IssueRef::new(repo.id, n),
            body: "Third reply.".into(),
        },
    )
    .await
    .unwrap();
    // carol (who commented) is still mailed, bob (who muted the thread) is not.
    let mails = sink.wait_for(before + 1).await;
    sink.assert_no_more_than(before + 1, std::time::Duration::from_millis(600))
        .await;
    assert_eq!(mails[before].rcpt_to, vec!["carol@example.com"]);
    // A damaged link says so and does nothing.
    let bad = client.get(&format!("{}x", path)).await;
    bad.assert_status(404);
    server.shutdown().await;
}

/// E08.11: the German mail is written in the recipient's form of address: their own choice, else the
/// instance's `ui.german_address`; English mail does not care.
#[tokio::test]
async fn german_mail_follows_the_recipients_form_of_address_then_the_instances() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let port = sink.port();
    let server = TestServer::builder()
        .settings(move |s| {
            s.mail.enabled = true;
            s.mail.host = "localhost".into();
            s.mail.port = port;
            s.mail.security = cove_test::MailSecurity::None;
            s.mail.from = "Forge <noreply@forge.test>".into();
            s.jobs.poll_interval_ms = 50;
            s.ui.german_address = "informal".into();
        })
        .start()
        .await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new("a long setup passphrase")),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    let alice = user(ctx, "alice").await;
    let bob = user(ctx, "bob").await;
    let carol = user(ctx, "carol").await;
    let dave = user(ctx, "dave").await;
    let prefs = |actor: &Actor, language: &str, form: Option<&str>| {
        let (ctx, actor) = (ctx.clone(), actor.clone());
        let (language, form) = (language.to_owned(), form.map(str::to_owned));
        async move {
            users::update_preferences(
                &ctx,
                &actor,
                UpdatePreferences {
                    user: UserRef::Id(actor.user_id().unwrap()),
                    language: Some(language),
                    theme: None,
                    german_address: form,
                },
            )
            .await
            .unwrap();
        }
    };
    prefs(&bob, "de", None).await;
    prefs(&carol, "de", Some("formal")).await;
    prefs(&dave, "en", Some("formal")).await;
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
    // bob, carol and dave each open an issue; alice comments on all three.
    let mut numbers = Vec::new();
    for who in [&bob, &carol, &dave] {
        let n = issues::create_issue(
            ctx,
            who,
            CreateIssue {
                repo: repo.id.into(),
                title: "Question".into(),
                body: "Text.".into(),
            },
        )
        .await
        .unwrap()
        .number;
        ctx.events().wait_idle().await;
        numbers.push(n);
    }
    for n in numbers {
        issues::create_comment(
            ctx,
            &alice,
            CreateComment {
                issue: IssueRef::new(repo.id, n),
                body: "Answer.".into(),
            },
        )
        .await
        .unwrap();
        ctx.events().wait_idle().await;
    }
    let mails = sink.wait_for(3).await;
    // The HTML part has the footer with the reason.
    let text_to = |address: &str| {
        mails
            .iter()
            .find(|m| m.rcpt_to == [address])
            .unwrap_or_else(|| panic!("no mail to {address}"))
            .html()
            .unwrap()
    };
    // bob chose no form: the instance's du. carol chose Sie. dave reads English.
    assert!(text_to("bob@example.com").contains("erhältst dies, weil du an dieser"));
    assert!(text_to("carol@example.com").contains("Sie erhalten dies, weil Sie"));
    assert!(text_to("dave@example.com").contains("You receive this because"));
    server.shutdown().await;
}

#[tokio::test]
async fn the_preferences_page_switches_the_classes() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let server = start(&sink).await;
    let ctx = server.services();
    let alice = user(ctx, "alice").await;
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[
                ("login", "alice"),
                ("password", "a long setup passphrase"),
                ("redirect_to", "/"),
            ],
        )
        .await
        .assert_status(303);
    let page = client.get_page("/user/settings/notifications").await;
    page.assert_exists("#mail-preferences");
    page.assert_exists("input[name=mentions][checked]");
    page.assert_exists("input[name=participating][checked]");
    page.assert_missing("input[name=watching][checked]");
    client
        .submit_form(
            "/user/settings/notifications",
            "/user/settings/notifications",
            &[("watching", "1"), ("mentions", "1")],
        )
        .await
        .assert_status(303);
    let prefs = mail::get_mail_preferences(ctx, &alice).await.unwrap();
    assert!(prefs.mentions && prefs.watching && !prefs.participating);
    let _ = UpdateMailPreferences::default();
    server.shutdown().await;
}
