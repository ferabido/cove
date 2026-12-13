//! E04.8 and E04.9: the second step of the sign-in on the pages (a pending sign-in has no session, the
//! OAuth authorization endpoint needs the second factor too), the instance policy, and the JSON endpoints
//! of the passkey sign-in.

use cove_core::instance::{self, UpdateInstanceSettings};
use cove_core::oauth::{self, CreateApplication};
use cove_core::twofa;
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestResponse, TestServer};
use ring::hmac;
use serde_json::json;

const PASSWORD: &str = "Tr0ub4dor&3";
const SESSION: &str = "__Host-cove_session";
const PENDING: &str = "__Host-cove_2fa";
const REDIRECT: &str = "https://client.example/cb";

fn set_cookie<'a>(response: &'a TestResponse, name: &str) -> Option<&'a str> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
}

async fn user(ctx: &Ctx, name: &str) -> (cove_core::users::User, Actor) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    let user = users::create_user(ctx, &Actor::System, input).await.unwrap();
    let actor = users::user_actor(ctx, &Actor::System, UserRef::Id(user.id))
        .await
        .unwrap();
    (user, actor)
}

fn base32_decode(text: &str) -> Vec<u8> {
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => panic!("not base32"),
        };
        bits = (bits << 5) | u32::from(value);
        count += 5;
        if count >= 8 {
            out.push((bits >> (count - 8)) as u8);
            count -= 8;
        }
    }
    out
}

/// The code of `secret` for the step `offset` steps from now.
fn code(secret: &[u8], offset: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let counter = ((now / 30) + offset) as u64;
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let tag = hmac::sign(&key, &counter.to_be_bytes());
    let d = tag.as_ref();
    let o = usize::from(d[19] & 15);
    let n = u32::from_be_bytes([d[o] & 0x7f, d[o + 1], d[o + 2], d[o + 3]]) % 1_000_000;
    format!("{n:06}")
}

/// Enrols TOTP for the user and returns the secret and the recovery codes. The confirming code is of the
/// previous step, so the one of the current step is still unused.
async fn enrol(ctx: &Ctx, actor: &Actor) -> (Vec<u8>, Vec<String>) {
    let enrolment = twofa::begin_totp(ctx, actor).await.unwrap();
    let secret = base32_decode(&enrolment.secret);
    let recovery = twofa::confirm_totp(ctx, actor, &code(&secret, -1)).await.unwrap();
    (secret, recovery.expose().to_vec())
}

async fn password_step(client: &TestClient, login: &str, redirect_to: &str) -> TestResponse {
    let token = client.csrf_token("/user/login").await;
    client
        .post_form_csrf(
            "/user/login",
            &token,
            &[
                ("login", login),
                ("password", PASSWORD),
                ("redirect_to", redirect_to),
            ],
        )
        .await
}

async fn authorize_path(ctx: &Ctx) -> String {
    let app = oauth::create_application(
        ctx,
        &Actor::System,
        CreateApplication {
            owner: Some(oauth::ApplicationOwner::User("alice".into())),
            name: "Tool".to_owned(),
            redirect_uris: vec![REDIRECT.to_owned()],
            confidential: false,
        },
    )
    .await
    .unwrap();
    let fields = [
        ("client_id", app.application.client_id.as_str()),
        ("redirect_uri", REDIRECT),
        ("response_type", "code"),
        ("scope", "read:user"),
        ("state", "s"),
        ("code_challenge", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        ("code_challenge_method", "S256"),
    ];
    format!(
        "/login/oauth/authorize?{}",
        serde_urlencoded::to_string(fields).unwrap()
    )
}

#[tokio::test]
async fn the_session_starts_only_after_the_code() {
    let server = TestServer::start().await;
    let ctx = server.services();
    let (_, actor) = user(ctx, "alice").await;
    let (secret, _) = enrol(ctx, &actor).await;
    let authorize = authorize_path(ctx).await;
    let client = server.client();

    // The password alone leads to the second step, with a pending cookie and no session.
    let first = password_step(&client, "alice", "/start").await;
    first.assert_status(303);
    assert_eq!(
        first.location(),
        Some("/user/login/second-factor?redirect_to=%2Fstart")
    );
    assert!(set_cookie(&first, SESSION).is_none());
    let pending = set_cookie(&first, PENDING).expect("a pending cookie");
    assert!(pending.contains("HttpOnly") && pending.contains("Secure") && pending.contains("Max-Age=300"));

    // OAuth authorization needs the session, so it needs the second factor too.
    let blocked = client.get(&authorize).await;
    blocked.assert_status(303);
    assert!(
        blocked.location().unwrap().starts_with("/user/login?"),
        "{:?}",
        blocked.location()
    );

    // The form.
    let page = client
        .get_page("/user/login/second-factor?redirect_to=%2Fstart")
        .await;
    page.assert_exists("form#second-factor[method=post] input[name=code][autocomplete=one-time-code]")
        .assert_exists("input[name=redirect_to][value='/start']");

    // A wrong code: the form again with an error.
    let wrong = client
        .submit_form(
            "/user/login/second-factor",
            "/user/login/second-factor",
            &[("code", "000000"), ("redirect_to", "/start")],
        )
        .await;
    wrong.assert_status(401);
    wrong.page().assert_exists("#second-factor-error");
    assert!(set_cookie(&wrong, SESSION).is_none());

    // The right one: the session cookie, the way back, and the pending cookie is gone.
    let right = client
        .submit_form(
            "/user/login/second-factor",
            "/user/login/second-factor",
            &[("code", &code(&secret, 0)), ("redirect_to", "/start")],
        )
        .await;
    right.assert_status(303);
    assert_eq!(right.location(), Some("/start"));
    assert!(set_cookie(&right, SESSION).is_some());
    assert!(set_cookie(&right, PENDING).unwrap().contains("Max-Age=0"));

    // Now authorization reaches the consent page.
    let consent = client.get(&authorize).await;
    consent.assert_status(303);
    assert!(
        consent.location().unwrap().starts_with("/user/consent?request="),
        "{:?}",
        consent.location()
    );

    // A used code does not sign in again.
    let again = server.client();
    password_step(&again, "alice", "/").await.assert_status(303);
    let replay = again
        .submit_form(
            "/user/login/second-factor",
            "/user/login/second-factor",
            &[("code", &code(&secret, 0)), ("redirect_to", "/")],
        )
        .await;
    replay.assert_status(401);
}

#[tokio::test]
async fn a_recovery_code_signs_in_once() {
    let server = TestServer::start().await;
    let ctx = server.services();
    let (_, actor) = user(ctx, "alice").await;
    let (_, recovery) = enrol(ctx, &actor).await;
    for (round, expected) in [(0, 303), (1, 401)] {
        let client = server.client();
        password_step(&client, "alice", "/").await.assert_status(303);
        let answer = client
            .submit_form(
                "/user/login/second-factor",
                "/user/login/second-factor",
                &[("code", &recovery[0]), ("redirect_to", "/")],
            )
            .await;
        answer.assert_status(expected);
        assert_eq!(set_cookie(&answer, SESSION).is_some(), round == 0);
    }
}

#[tokio::test]
async fn a_missing_or_ended_pending_sign_in_leads_back_to_the_sign_in() {
    let server = TestServer::start().await;
    let ctx = server.services();
    let (_, actor) = user(ctx, "alice").await;
    enrol(ctx, &actor).await;
    let client = server.client();
    let page = client.get("/user/login/second-factor").await;
    page.assert_status(303);
    assert_eq!(page.location(), Some("/user/login"));
    let post = client
        .submit_form("/user/login", "/user/login/second-factor", &[("code", "123456")])
        .await;
    post.assert_status(401);
    post.page().assert_exists("#sign-in-error");
}

#[tokio::test]
async fn users_without_a_second_factor_enrol_when_the_instance_requires_it() {
    let server = TestServer::start().await;
    let ctx = server.services();
    user(ctx, "alice").await;
    let client = server.client();
    password_step(&client, "alice", "/").await.assert_status(303);
    client.get("/user/consent?request=x").await.assert_status(404);

    instance::update_instance_settings(
        ctx,
        &Actor::System,
        UpdateInstanceSettings {
            require_two_factor: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Pages lead to the security settings; unsafe requests are refused; sign-out still works.
    let page = client.get("/user/consent?request=x").await;
    page.assert_status(303);
    assert_eq!(page.location(), Some("/user/settings/security?required=1"));
    let token = client.csrf_token("/user/login").await;
    client
        .post_form_csrf("/user/consent", &token, &[("request", "x"), ("decision", "deny")])
        .await
        .assert_status(403);
    client
        .post_form_csrf("/user/logout", &token, &[])
        .await
        .assert_status(303);
}

#[tokio::test]
async fn the_passkey_endpoints_hand_out_challenges_and_refuse_nonsense() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let client = server.client();
    let token = client.csrf_token("/user/login").await;
    let post = |path: &'static str, body: serde_json::Value| {
        let client = &client;
        let token = token.clone();
        async move {
            client
                .send(
                    client
                        .reqwest()
                        .post(client.url(path))
                        .header("x-csrf-token", token)
                        .json(&body),
                )
                .await
        }
    };

    let options = post("/user/login/passkey/options", json!({})).await;
    options.assert_status(200);
    let body: serde_json::Value = options.json();
    assert_eq!(body["options"]["rpId"], "127.0.0.1");
    assert_eq!(body["options"]["userVerification"], "required");
    assert_eq!(body["options"]["allowCredentials"].as_array().unwrap().len(), 0);
    assert_eq!(body["options"]["challenge"].as_str().unwrap().len(), 43);

    let refused = post(
        "/user/login/passkey",
        json!({"token": body["token"], "response": {"id": "AAAA", "response": {}}}),
    )
    .await;
    refused.assert_status(401);
    // Without the CSRF header the request is refused before it gets here.
    let no_csrf = client
        .send(
            client
                .reqwest()
                .post(client.url("/user/login/passkey/options"))
                .json(&json!({})),
        )
        .await;
    no_csrf.assert_status(403);
    // The second-factor endpoints need a pending sign-in.
    post("/user/login/second-factor/webauthn/options", json!({}))
        .await
        .assert_status(401);
}
