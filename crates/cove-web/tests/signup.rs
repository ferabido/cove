//! E04.6 through a real server: the registration page under each policy, and the fallback that answers
//! 404 (not a CSRF 403) to requests for paths that are not pages.

use cove_core::users::{
    self, CreateUser, Password, RegistrationPolicy, UpdateRegistrationSettings, UserRef, UserState,
};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestResponse, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn instance() -> TestServer {
    let server = TestServer::start().await;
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

async fn policy(ctx: &Ctx, policy: RegistrationPolicy, domains: &[&str]) {
    users::update_registration_settings(
        ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(policy),
            email_domains: Some(domains.iter().map(|d| (*d).to_owned()).collect()),
        },
    )
    .await
    .unwrap();
}

async fn submit(client: &TestClient, fields: Vec<(&str, &str)>) -> TestResponse {
    let token = client.csrf_token("/user/sign_up").await;
    client.post_form_csrf("/user/sign_up", &token, &fields).await
}

fn form<'a>(name: &'a str, email: &'a str, password: &'a str, confirm: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("name", name),
        ("email", email),
        ("display_name", ""),
        ("password", password),
        ("password_confirm", confirm),
    ]
}

#[tokio::test]
async fn a_closed_instance_has_no_registration_page() {
    let server = instance().await;
    let client = server.client();
    client.get("/user/sign_up").await.assert_status(404);
    client
        .get_page("/user/login")
        .await
        .assert_missing("#sign-up-link");
    let token = client.csrf_token("/user/login").await;
    client
        .post_form_csrf(
            "/user/sign_up",
            &token,
            &form("eve", "eve@example.com", PASSWORD, PASSWORD),
        )
        .await
        .assert_status(404);
    assert!(
        users::get_user(server.services(), &Actor::System, "eve".into())
            .await
            .is_err()
    );
    server.shutdown().await;
}

#[tokio::test]
async fn an_open_instance_registers_and_signs_in_within_its_allow_list() {
    let server = instance().await;
    policy(server.services(), RegistrationPolicy::Open, &["example.com"]).await;
    let client = server.client();
    client
        .get_page("/user/login")
        .await
        .assert_exists("#sign-up-link a[href='/user/sign_up']");
    let page = client.get_page("/user/sign_up").await;
    page.assert_exists("form#sign-up input[name=password][type=password]")
        .assert_missing("#sign-up-approval");

    let post = |fields: Vec<(&'static str, &'static str)>| submit(&client, fields);
    // Mismatch, wrong domain and a taken name are field errors; the password never comes back.
    let mismatch = post(form("gina", "gina@example.com", PASSWORD, "something else")).await;
    mismatch.assert_status(422);
    mismatch.page().assert_exists("#password_confirm-error");
    assert!(!mismatch.text().contains(PASSWORD));
    let domain = post(form("gina", "gina@gmail.com", PASSWORD, PASSWORD)).await;
    domain.assert_status(422);
    domain.page().assert_exists("#email-error");
    assert_eq!(
        domain.page().attr("input[name=name]", "value").as_deref(),
        Some("gina")
    );
    let taken = post(form("root", "other@example.com", PASSWORD, PASSWORD)).await;
    taken.assert_status(422);
    taken.page().assert_exists("#name-error");
    assert!(
        users::get_user(server.services(), &Actor::System, "gina".into())
            .await
            .is_err()
    );

    let done = post(form("gina", "gina@example.com", PASSWORD, PASSWORD)).await;
    done.assert_status(303);
    assert_eq!(done.location(), Some("/"));
    client.get_page("/").await.assert_exists("#sign-out");
    // Signed in, the page leads back to the dashboard.
    let again = client.get("/user/sign_up").await;
    again.assert_status(303);
    server.shutdown().await;
}

#[tokio::test]
async fn the_approval_policy_keeps_the_account_out_until_it_is_approved() {
    let server = instance().await;
    policy(server.services(), RegistrationPolicy::Approval, &[]).await;
    let client = server.client();
    client
        .get_page("/user/sign_up")
        .await
        .assert_exists("#sign-up-approval");
    let token = client.csrf_token("/user/sign_up").await;
    let done = client
        .post_form_csrf(
            "/user/sign_up",
            &token,
            &form("hank", "hank@example.com", PASSWORD, PASSWORD),
        )
        .await;
    done.assert_status(200);
    done.page().assert_exists("#sign-up-pending");
    client.get("/user/settings").await.assert_status(303);
    let state = users::get_user(server.services(), &Actor::System, "hank".into())
        .await
        .unwrap()
        .private
        .unwrap()
        .state;
    assert_eq!(state, UserState::Disabled);

    // Signing in is refused until an administrator approves.
    let refused = client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "hank"), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await;
    assert_ne!(refused.status(), 303);
    users::approve_user(server.services(), &Actor::System, UserRef::Name("hank".into()))
        .await
        .unwrap();
    let ok = client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "hank"), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await;
    ok.assert_status(303);
    server.shutdown().await;
}
