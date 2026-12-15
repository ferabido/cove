//! Account e-mail through a running server and the SMTP sink (E13.5): address verification and password
//! reset on the web pages, including used and damaged links, the non-revealing request and the limits.

use cove_core::Actor;
use cove_core::users::{self, CreateUser, Password};
use cove_test::smtp::{Received, SinkOptions, SmtpSink};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn start(sink: &SmtpSink) -> TestServer {
    let port = sink.port();
    let server = TestServer::builder()
        .settings(move |s| {
            s.mail.enabled = true;
            s.mail.host = "localhost".into();
            s.mail.port = port;
            s.mail.security = cove_test::MailSecurity::None;
            s.mail.from = "Forge <noreply@forge.test>".into();
            s.jobs.poll_interval_ms = 50;
        })
        .start()
        .await;
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(server.services(), &Actor::System, admin)
        .await
        .unwrap();
    server
}

async fn add_user(server: &TestServer, name: &str) {
    let input = CreateUser {
        name: name.into(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(server.services(), &Actor::System, input)
        .await
        .unwrap();
}

async fn sign_in(client: &TestClient, login: &str, password: &str) -> u16 {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", password), ("redirect_to", "/")],
        )
        .await
        .status()
}

/// The path and query of the first `http://...` link in the text of a mail that contains `needle`.
fn link(mail: &Received, needle: &str) -> String {
    let text = mail.text();
    let start = text.find("http").unwrap();
    let url = text[start..]
        .lines()
        .find(|l| l.contains(needle))
        .or_else(|| text.lines().find(|l| l.contains(needle)))
        .unwrap()
        .trim()
        .to_owned();
    let rest = url.split_once("://").unwrap().1;
    rest[rest.find('/').unwrap()..].to_owned()
}

#[tokio::test]
async fn a_forgotten_password_is_reset_once_through_the_mailed_link() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let server = start(&sink).await;
    add_user(&server, "carol").await;
    let old_session = server.client();
    assert_eq!(sign_in(&old_session, "carol", PASSWORD).await, 303);
    old_session.get("/user/settings").await.assert_status(200);

    // The sign-in page offers the way, because the instance sends mail.
    let client = server.client();
    client.get_page("/user/login").await.assert_exists("#forgot-link");
    client
        .get_page("/forgot-password")
        .await
        .assert_exists("#forgot-password");

    let ask = |address: &'static str| {
        let client = server.client();
        async move {
            let token = client.csrf_token("/forgot-password").await;
            client
                .post_form_csrf("/forgot-password", &token, &[("email", address)])
                .await
        }
    };
    // Known and unknown addresses get the same answer.
    let known = ask("carol@example.com").await;
    let unknown = ask("nobody@example.com").await;
    known.assert_status(200);
    unknown.assert_status(200);
    known.page().assert_exists("#forgot-sent");
    assert_eq!(
        known.page().text("#forgot-sent"),
        unknown.page().text("#forgot-sent")
    );

    let mails = sink.wait_for(1).await;
    sink.assert_no_more_than(1, std::time::Duration::from_millis(500))
        .await;
    assert_eq!(mails[0].rcpt_to, vec!["carol@example.com"]);
    assert!(
        mails[0]
            .header("Subject")
            .unwrap()
            .contains("Reset your password")
    );
    // A reset mail is no list mail: no unsubscribe header, and no other address anywhere.
    assert!(mails[0].header("List-Unsubscribe").is_none());
    assert!(!mails[0].data.contains("root@example.com"));
    let path = link(&mails[0], "/reset-password?token=");

    // GET shows the form and uses nothing up.
    client.get_page(&path).await.assert_exists("#reset-password");
    client.get_page(&path).await.assert_exists("#reset-password");
    let token = client.csrf_token(&path).await;
    let value = path.split("token=").nth(1).unwrap().to_owned();
    // A mismatch asks again.
    let mismatch = client
        .post_form_csrf(
            "/reset-password",
            &token,
            &[
                ("token", &value),
                ("password", "another long passphrase"),
                ("password_confirm", "different"),
            ],
        )
        .await;
    mismatch.assert_status(422);
    // The new password.
    let done = client
        .post_form_csrf(
            "/reset-password",
            &token,
            &[
                ("token", &value),
                ("password", "another long passphrase"),
                ("password_confirm", "another long passphrase"),
            ],
        )
        .await;
    done.assert_status(200);
    done.page().assert_exists("#reset-done");
    // The old session ended, the old password is refused, the new works.
    old_session.get("/user/settings").await.assert_status(303);
    assert_eq!(sign_in(&server.client(), "carol", PASSWORD).await, 401);
    assert_eq!(
        sign_in(&server.client(), "carol", "another long passphrase").await,
        303
    );
    // The link is used up, and a damaged one never worked.
    client.get(&path).await.assert_status(404);
    let again = client
        .post_form_csrf(
            "/reset-password",
            &token,
            &[
                ("token", &value),
                ("password", "yet another passphrase"),
                ("password_confirm", "yet another passphrase"),
            ],
        )
        .await;
    again.assert_status(404);
    client.get(&format!("{path}x")).await.assert_status(404);
    // The notice of the change.
    let notices = sink.wait_for(2).await;
    assert!(
        notices[1]
            .header("Subject")
            .unwrap()
            .contains("password was changed")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn reset_requests_are_limited_per_address() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let server = start(&sink).await;
    add_user(&server, "carol").await;
    let client = server.client();
    let mut statuses = Vec::new();
    for _ in 0..5 {
        let token = client.csrf_token("/forgot-password").await;
        let response = client
            .post_form_csrf("/forgot-password", &token, &[("email", "carol@example.com")])
            .await;
        statuses.push(response.status());
    }
    assert_eq!(statuses, vec![200, 200, 200, 429, 429]);
    sink.wait_for(3).await;
    sink.assert_no_more_than(3, std::time::Duration::from_millis(500))
        .await;
    server.shutdown().await;
}

#[tokio::test]
async fn an_added_address_is_verified_through_its_link_and_then_becomes_primary() {
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let server = start(&sink).await;
    add_user(&server, "alice").await;
    let client = server.client();
    assert_eq!(sign_in(&client, "alice", PASSWORD).await, 303);

    let page = client.get_page("/user/settings/emails").await;
    page.assert_exists("#email-list");
    let token = client.csrf_token("/user/settings/emails").await;
    client
        .post_form_csrf(
            "/user/settings/emails",
            &token,
            &[("email", "alice@work.example")],
        )
        .await
        .assert_status(303);
    let mails = sink.wait_for(1).await;
    assert_eq!(mails[0].rcpt_to, vec!["alice@work.example"]);
    let path = link(&mails[0], "/verify-email?token=");

    // GET asks (a mail scanner changes nothing), POST confirms, a second POST finds nothing.
    let anon = server.client();
    anon.get_page(&path).await.assert_exists("#verify-email");
    anon.get_page(&path).await.assert_exists("#verify-email");
    let value = path.split("token=").nth(1).unwrap().to_owned();
    let csrf = anon.csrf_token(&path).await;
    let done = anon
        .post_form_csrf("/verify-email", &csrf, &[("token", &value)])
        .await;
    done.assert_status(200);
    done.page().assert_exists("#verify-done");
    anon.post_form_csrf("/verify-email", &csrf, &[("token", &value)])
        .await
        .assert_status(404);
    anon.get(&path).await.assert_status(404);

    // Now it can be made primary: find its id on the page.
    let html = client.get("/user/settings/emails").await.text();
    let id: i64 = html
        .split("data-email-id=\"")
        .nth(2)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let token = client.csrf_token("/user/settings/emails").await;
    client
        .post_form_csrf(&format!("/user/settings/emails/{id}/primary"), &token, &[])
        .await
        .assert_status(303);
    let page = client.get_page("/user/settings/emails").await;
    assert!(page.text("#email-list").contains("alice@work.example"));
    server.shutdown().await;
}
