//! E04.16 through a real server and the in-process SMTP sink: sign-in by `AUTH`, refused logins, the domain list,
//! registration and the user name from the local part (with collisions), the transport security modes, the
//! connection test and Git over HTTP.

use cove_core::Actor;
use cove_core::auth_sources::{self, CreateAuthSource, SmtpConfig, SmtpSecurity, SourceConfig};
use cove_core::git_auth::{self, GitCredentials};
use cove_core::users::{self, CreateUser, Password, RegistrationPolicy, UpdateRegistrationSettings, UserRef};
use cove_test::smtp::{SinkOptions, SmtpSink};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";
const LOGIN: &str = "ann@example.org";
const SECRET: &str = "mailbox-secret";

struct World {
    server: TestServer,
    sink: SmtpSink,
    source: i64,
}

async fn world_with(options: SinkOptions, change: impl FnOnce(&mut SmtpConfig)) -> World {
    let server = TestServer::start().await;
    let ctx = server.services();
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    users::update_registration_settings(
        ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Open),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    let sink = SmtpSink::start(SinkOptions {
        auth: Some((LOGIN.to_owned(), SECRET.to_owned())),
        ..options
    })
    .await;
    let mut config = SmtpConfig::new("127.0.0.1", vec!["example.org".to_owned()]);
    config.port = sink.port();
    config.security = SmtpSecurity::None;
    change(&mut config);
    let source = auth_sources::create_auth_source(
        ctx,
        &Actor::System,
        CreateAuthSource {
            name: "Mailbox".into(),
            config: SourceConfig::Smtp(config),
            enabled: true,
        },
    )
    .await
    .unwrap();
    World {
        server,
        sink,
        source: source.id,
    }
}

async fn world() -> World {
    world_with(SinkOptions::default(), |_| {}).await
}

async fn signed_in(client: &TestClient) -> bool {
    client.get("/user/settings/linked").await.status() == 200
}

impl World {
    async fn sign_in(&self, login: &str, password: &str) -> bool {
        let client = self.server.client();
        let token = client.csrf_token("/user/login").await;
        let response = client
            .post_form_csrf("/user/login", &token, &[("login", login), ("password", password)])
            .await;
        response.status() == 303 && signed_in(&client).await
    }

    async fn user(&self, name: &str) -> Option<cove_core::users::User> {
        users::get_user(self.server.services(), &Actor::System, UserRef::Name(name.into()))
            .await
            .ok()
    }
}

#[tokio::test]
async fn an_accepted_login_signs_in_and_registers_the_account() {
    let w = world().await;
    assert!(w.sign_in(LOGIN, SECRET).await);
    let ann = w
        .user("ann")
        .await
        .expect("the account is named after the local part");
    assert_eq!(ann.private.as_ref().unwrap().email, LOGIN);
    // The second sign-in finds the linked account.
    assert!(w.sign_in("ANN@Example.org", SECRET).await);
    let source = auth_sources::get_auth_source(w.server.services(), &Actor::System, w.source)
        .await
        .unwrap();
    assert_eq!(source.linked_accounts, 1);
}

#[tokio::test]
async fn refused_logins_and_other_domains_do_not_sign_in() {
    let w = world().await;
    assert!(!w.sign_in(LOGIN, "wrong").await);
    assert!(!w.sign_in("bob@example.org", SECRET).await);
    assert!(!w.sign_in(LOGIN, "").await);
    assert!(w.user("ann").await.is_none());
    let refused = w.sink.logins_refused();
    assert!(
        refused >= 2,
        "the server refused the wrong password and the unknown user"
    );
    // A domain outside the list never reaches the server.
    let before = w.sink.connections();
    assert!(!w.sign_in("ann@elsewhere.net", SECRET).await);
    assert!(!w.sign_in("ann", SECRET).await);
    assert_eq!(w.sink.connections(), before);
}

#[tokio::test]
async fn a_taken_user_name_gets_a_number_and_a_taken_address_is_refused() {
    let w = world().await;
    users::create_user(
        w.server.services(),
        &Actor::System,
        CreateUser {
            name: "ann".into(),
            email: "other-ann@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(w.sign_in(LOGIN, SECRET).await);
    let second = w
        .user("ann-2")
        .await
        .expect("the collision is resolved with a number");
    assert_eq!(second.private.as_ref().unwrap().email, LOGIN);

    // An existing account with the same address is never linked automatically.
    let w = world().await;
    users::create_user(
        w.server.services(),
        &Actor::System,
        CreateUser {
            name: "someone".into(),
            email: LOGIN.into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!w.sign_in(LOGIN, SECRET).await);
}

#[tokio::test]
async fn registration_follows_the_source_switch() {
    let w = world_with(SinkOptions::default(), |c| c.policy.auto_register = false).await;
    assert!(!w.sign_in(LOGIN, SECRET).await);
    assert!(w.user("ann").await.is_none());
}

#[tokio::test]
async fn starttls_and_tls_secure_the_connection() {
    // The sink's certificate is self-signed: these tests skip the verification.
    let w = world_with(
        SinkOptions {
            starttls: true,
            auth_only_over_tls: true,
            ..Default::default()
        },
        |c| {
            c.security = SmtpSecurity::StartTls;
            c.skip_verify = true;
        },
    )
    .await;
    assert!(w.sign_in(LOGIN, SECRET).await);

    let w = world_with(
        SinkOptions {
            implicit_tls: true,
            ..Default::default()
        },
        |c| {
            c.security = SmtpSecurity::Tls;
            c.skip_verify = true;
        },
    )
    .await;
    assert!(w.sign_in(LOGIN, SECRET).await);

    // With verification on, the self-signed certificate is not trusted: nobody signs in.
    let w = world_with(
        SinkOptions {
            implicit_tls: true,
            ..Default::default()
        },
        |c| c.security = SmtpSecurity::Tls,
    )
    .await;
    assert!(!w.sign_in(LOGIN, SECRET).await);

    // STARTTLS required but not offered: refused, the password is not sent in clear text.
    let w = world_with(SinkOptions::default(), |c| c.security = SmtpSecurity::StartTls).await;
    assert!(!w.sign_in(LOGIN, SECRET).await);
}

#[tokio::test]
async fn the_connection_test_reports_the_server() {
    let w = world().await;
    let outcome = auth_sources::test_auth_source(w.server.services(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(outcome.ok, "{}", outcome.message);
    drop(w.sink);
    let outcome = auth_sources::test_auth_source(w.server.services(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(!outcome.ok);
}

#[tokio::test]
async fn git_over_http_accepts_the_mailbox_password() {
    let w = world().await;
    let basic = |login: &str, secret: &str| GitCredentials::Basic {
        login: login.to_owned(),
        secret: Password::new(secret),
    };
    let ctx = w.server.services();
    assert!(
        git_auth::authenticate(ctx, &basic(LOGIN, SECRET), None)
            .await
            .is_ok()
    );
    assert!(
        git_auth::authenticate(ctx, &basic(LOGIN, "wrong"), None)
            .await
            .is_err()
    );
    assert!(
        git_auth::authenticate(ctx, &basic("root", PASSWORD), None)
            .await
            .is_ok()
    );
}
