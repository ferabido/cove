//! E04.8 and E04.9 through a real server: the security settings (authenticator app with its QR code,
//! recovery codes, credentials), the second step of the sign-in on the styled pages, in both languages.

use cove_core::twofa;
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestResponse, TestServer};
use ring::hmac;

const PASSWORD: &str = "a long setup passphrase";

async fn instance() -> TestServer {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    let input = CreateUser {
        name: "alice".into(),
        email: "alice@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
    server
}

async fn signed_in(server: &TestServer, login: &str) -> TestClient {
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    client
}

fn base32_decode(text: &str) -> Vec<u8> {
    let (mut bits, mut count, mut out) = (0u32, 0, Vec::new());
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

fn code(secret: &[u8], offset: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let counter = (now / 30 + offset) as u64;
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret),
        &counter.to_be_bytes(),
    );
    let d = tag.as_ref();
    let o = usize::from(d[19] & 15);
    let n = u32::from_be_bytes([d[o] & 0x7f, d[o + 1], d[o + 2], d[o + 3]]) % 1_000_000;
    format!("{n:06}")
}

async fn post(client: &TestClient, page: &str, path: &str, fields: &[(&str, &str)]) -> TestResponse {
    client.submit_form(page, path, fields).await
}

/// Starts the enrolment on the page and returns the secret it shows.
async fn begin(client: &TestClient) -> Vec<u8> {
    let started = post(
        client,
        "/user/settings/security",
        "/user/settings/security/totp/begin",
        &[],
    )
    .await;
    started.assert_status(303);
    assert_eq!(started.location(), Some("/user/settings/security/totp"));
    let page = client.get_page("/user/settings/security/totp").await;
    page.assert_exists("#totp-qr svg")
        .assert_exists("form#totp-confirm-form input[name=code]");
    base32_decode(&page.text("#totp-secret"))
}

#[tokio::test]
async fn the_page_needs_a_session_and_offers_both_factors() {
    let server = instance().await;
    let anonymous = server.client();
    let redirect = anonymous.get("/user/settings/security").await;
    redirect.assert_status(303);
    assert!(redirect.location().unwrap().starts_with("/user/login"));

    let alice = signed_in(&server, "alice").await;
    let page = alice.get_page("/user/settings/security").await;
    page.assert_text("h1", "Settings")
        .assert_exists("nav.settings-nav a[href='/user/settings/security'][aria-current=page]")
        .assert_exists("#two-factor-status[data-enabled=false]")
        .assert_exists("form#totp-begin-form")
        .assert_exists("#credentials-empty")
        .assert_exists("#add-passkey[data-webauthn=create][hidden]")
        .assert_exists("#add-security-key[data-kind=security_key]")
        .assert_missing("#recovery")
        .assert_missing("#two-factor-required");
    // Scripts only from the modules (no inline handlers).
    page.assert_missing("script:not([src]):not([type=importmap])");
    assert!(!page.source().contains("onclick="));

    let required = alice.get_page("/user/settings/security?required=1").await;
    required.assert_exists("#two-factor-required");
}

#[tokio::test]
async fn the_authenticator_app_is_set_up_with_a_qr_code_and_recovery_codes() {
    let server = instance().await;
    let alice = signed_in(&server, "alice").await;
    let secret = begin(&alice).await;
    assert_eq!(secret.len(), 20);
    let qr = alice.get_page("/user/settings/security/totp").await;
    assert!(qr.html("#totp-qr svg")[0].contains("<rect") || qr.html("#totp-qr svg")[0].contains("<path"));

    // A wrong code: the form again with an error, nothing is on yet.
    let wrong = post(
        &alice,
        "/user/settings/security/totp",
        "/user/settings/security/totp/confirm",
        &[("code", "000000")],
    )
    .await;
    wrong.assert_status(422);
    wrong.page().assert_exists("#totp-code-error");

    // The right one shows the recovery codes once.
    let done = post(
        &alice,
        "/user/settings/security/totp",
        "/user/settings/security/totp/confirm",
        &[("code", &code(&secret, 0))],
    )
    .await;
    done.assert_status(200);
    assert_eq!(done.header("cache-control"), Some("no-store"));
    let page = done.page();
    page.assert_count("#recovery-codes li", 10);
    let codes = page.texts("#recovery-codes li code");
    assert!(codes.iter().all(|c| c.len() == 11 && c.as_bytes()[5] == b'-'));

    let page = alice.get_page("/user/settings/security?saved=1").await;
    page.assert_exists("#two-factor-status[data-enabled=true]")
        .assert_exists("form#totp-disable-form")
        .assert_exists("#recovery-left")
        .assert_missing("form#totp-begin-form");
    assert!(page.text("#recovery-left").contains("10 recovery codes"));

    // New recovery codes need the password.
    let bad = post(
        &alice,
        "/user/settings/security",
        "/user/settings/security/recovery",
        &[("password", "nope")],
    )
    .await;
    bad.assert_status(422);
    bad.page().assert_exists("#recovery-password-error");
    let fresh = post(
        &alice,
        "/user/settings/security",
        "/user/settings/security/recovery",
        &[("password", PASSWORD)],
    )
    .await;
    fresh.assert_status(200);
    assert_ne!(fresh.page().texts("#recovery-codes li code"), codes);

    // Turning it off needs the password and a code.
    let bad = post(
        &alice,
        "/user/settings/security",
        "/user/settings/security/totp/disable",
        &[("password", PASSWORD), ("code", "123456")],
    )
    .await;
    bad.assert_status(422);
    bad.page().assert_exists("#disable-code-error");
    let off = post(
        &alice,
        "/user/settings/security",
        "/user/settings/security/totp/disable",
        &[("password", PASSWORD), ("code", &codes[0])],
    )
    .await;
    off.assert_status(422); // the first codes were replaced by the new ones
    let new_codes = fresh.page().texts("#recovery-codes li code");
    let off = post(
        &alice,
        "/user/settings/security",
        "/user/settings/security/totp/disable",
        &[("password", PASSWORD), ("code", &new_codes[0])],
    )
    .await;
    off.assert_status(303);
    alice
        .get_page("/user/settings/security")
        .await
        .assert_exists("#two-factor-status[data-enabled=false]");
}

#[tokio::test]
async fn the_second_step_page_is_styled_and_translated() {
    let server = instance().await;
    let ctx: &Ctx = server.services();
    let alice_id = users::get_user(ctx, &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap()
        .id;
    let actor = users::user_actor(ctx, &Actor::System, UserRef::Id(alice_id))
        .await
        .unwrap();
    let enrolment = twofa::begin_totp(ctx, &actor).await.unwrap();
    twofa::confirm_totp(ctx, &actor, &code(&base32_decode(&enrolment.secret), -1))
        .await
        .unwrap();

    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "alice"), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    let page = client.get_page("/user/login/second-factor").await;
    page.assert_text("h1", "Two-factor authentication")
        .assert_exists("form#second-factor input[name=code]")
        .assert_exists("meta[name=viewport]");
    page.assert_missing("script:not([src]):not([type=importmap])");
    // No security key registered: no button for it.
    page.assert_missing("#second-factor-webauthn");

    let german = client
        .send(
            client
                .reqwest()
                .get(client.url("/user/login/second-factor"))
                .header("accept-language", "de"),
        )
        .await;
    german.page().assert_text("h1", "Zwei-Faktor-Authentifizierung");
}

#[tokio::test]
async fn the_sign_in_page_offers_a_passkey_button() {
    let server = instance().await;
    let page = server.client().get_page("/user/login").await;
    page.assert_exists(
        "#passkey-sign-in[data-webauthn=get][data-options-url='/user/login/passkey/options'][hidden]",
    );
    assert_eq!(
        page.attr("#passkey-sign-in", "data-finish-url").as_deref(),
        Some("/user/login/passkey")
    );
}

#[tokio::test]
async fn the_registration_endpoints_need_a_session_and_a_kind() {
    let server = instance().await;
    let anonymous = server.client();
    let token = anonymous.csrf_token("/user/login").await;
    let refused = anonymous
        .send(
            anonymous
                .reqwest()
                .post(anonymous.url("/user/settings/security/credentials/options"))
                .header("x-csrf-token", &token)
                .json(&serde_json::json!({"kind": "passkey"})),
        )
        .await;
    refused.assert_status(401);

    let alice = signed_in(&server, "alice").await;
    let token = alice.csrf_token("/user/settings/security").await;
    let options = alice
        .send(
            alice
                .reqwest()
                .post(alice.url("/user/settings/security/credentials/options"))
                .header("x-csrf-token", &token)
                .json(&serde_json::json!({"kind": "passkey"})),
        )
        .await;
    options.assert_status(200);
    let body: serde_json::Value = options.json();
    assert_eq!(body["options"]["rp"]["id"], "127.0.0.1");
    assert_eq!(body["options"]["user"]["name"], "alice");
    assert_eq!(body["options"]["attestation"], "none");
    let bad_kind = alice
        .send(
            alice
                .reqwest()
                .post(alice.url("/user/settings/security/credentials/options"))
                .header("x-csrf-token", &token)
                .json(&serde_json::json!({"kind": "floppy"})),
        )
        .await;
    bad_kind.assert_status(400);
    // A made-up answer is refused.
    let finish = alice
        .send(
            alice
                .reqwest()
                .post(alice.url("/user/settings/security/credentials"))
                .header("x-csrf-token", &token)
                .json(
                    &serde_json::json!({"token": body["token"], "name": "Key", "response": {"id": "AAAA"}}),
                ),
        )
        .await;
    finish.assert_status(422);
}

#[tokio::test]
async fn the_security_page_is_translated() {
    let server = instance().await;
    let alice = signed_in(&server, "alice").await;
    let response = alice
        .send(
            alice
                .reqwest()
                .get(alice.url("/user/settings/security"))
                .header("accept-language", "de"),
        )
        .await;
    response.assert_status(200);
    response
        .page()
        .assert_text("#totp h2", "Authenticator-App")
        .assert_text("#credentials h2", "Passkeys und Sicherheitsschlüssel");
}
