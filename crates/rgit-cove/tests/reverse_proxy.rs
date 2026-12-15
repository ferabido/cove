//! E04.14: reverse-proxy authentication through a real server of the harness. The test client connects from
//! 127.0.0.1, so a proxy list with that address trusts it and one without does not. Address and CIDR
//! matching (also IPv6) is tested at the unit level in `rgit_cove::reverse_proxy` and `rgit_cove::proxy`.

use cove_core::users::{self, CreateUser, RegistrationPolicy, UpdateRegistrationSettings};
use cove_core::{Actor, Ctx};
use cove_test::{TestResponse, TestServer};
use rgit_cove::config::{LoadInput, Settings};

/// A page only signed-in users see (anonymous visitors are redirected to the sign-in page).
const PRIVATE_PAGE: &str = "/user/settings/security";

async fn server(proxies: &[&str], auto_create: bool) -> TestServer {
    let proxies: Vec<String> = proxies.iter().map(|p| (*p).to_owned()).collect();
    let server = TestServer::builder()
        .settings(move |s| {
            let r = &mut s.auth.reverse_proxy;
            r.enabled = true;
            r.trusted_proxies = proxies;
            r.auto_create = auto_create;
            r.email_header = "X-Forwarded-Email".into();
            r.full_name_header = "X-Forwarded-Name".into();
        })
        .start()
        .await;
    // The web UI sends everybody to the setup page until an administrator exists.
    let admin = CreateUser {
        name: "root".to_owned(),
        email: "root@example.com".to_owned(),
        is_admin: true,
        ..Default::default()
    };
    users::create_user(server.instance().ctx(), &Actor::System, admin)
        .await
        .unwrap();
    server
}

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn open_registration(ctx: &Ctx, domains: &[&str]) {
    users::update_registration_settings(
        ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Open),
            email_domains: Some(domains.iter().map(|d| (*d).to_owned()).collect()),
        },
    )
    .await
    .unwrap();
}

async fn get_as(server: &TestServer, path: &str, headers: &[(&str, &str)]) -> TestResponse {
    let client = server.client();
    let mut request = client.reqwest().get(client.url(path));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    client.send(request).await
}

fn sets_session(response: &TestResponse) -> bool {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .any(|v| v.to_str().is_ok_and(|v| v.contains("cove_session=")))
}

/// `name=value` of the session cookie a response sets.
fn session_cookie(response: &TestResponse) -> String {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.contains("cove_session="))
        .and_then(|v| v.split(';').next())
        .expect("a session cookie")
        .to_owned()
}

#[tokio::test]
async fn the_header_from_an_untrusted_address_is_ignored() {
    let server = server(&["10.0.0.0/8", "fd00::/8"], true).await;
    user(server.instance().ctx(), "alice").await;
    let r = get_as(&server, PRIVATE_PAGE, &[("x-forwarded-user", "alice")]).await;
    assert!(
        r.status() == 303 || r.status() == 302 || r.status() == 307,
        "{}",
        r.status()
    );
    assert!(r.location().unwrap().starts_with("/user/login"));
    assert!(!sets_session(&r));
    // Forwarded addresses do not make the peer a proxy either.
    let r = get_as(
        &server,
        PRIVATE_PAGE,
        &[("x-forwarded-user", "alice"), ("x-forwarded-for", "10.1.1.1")],
    )
    .await;
    assert!(r.location().unwrap().starts_with("/user/login"));
    server.shutdown().await;
}

#[tokio::test]
async fn the_header_from_a_trusted_address_signs_in_and_the_session_carries_on() {
    let server = server(&["127.0.0.1"], false).await;
    user(server.instance().ctx(), "alice").await;
    // Without the header: anonymous.
    let r = get_as(&server, PRIVATE_PAGE, &[]).await;
    assert!(r.location().unwrap().starts_with("/user/login"));
    // With it: the page, and a session cookie that works on its own afterwards.
    let r = get_as(&server, PRIVATE_PAGE, &[("x-forwarded-user", "Alice")]).await;
    r.assert_status(200);
    assert!(sets_session(&r));
    // (The client's cookie jar does not return `Secure` cookies over plain HTTP: send it by hand.)
    let cookie = session_cookie(&r);
    let again = get_as(&server, PRIVATE_PAGE, &[("cookie", &cookie)]).await;
    again.assert_status(200);
    // Same user again: no new session.
    let same = get_as(
        &server,
        PRIVATE_PAGE,
        &[("x-forwarded-user", "alice"), ("cookie", &cookie)],
    )
    .await;
    same.assert_status(200);
    assert!(!sets_session(&same));
    // Another proxied user replaces the session.
    user(server.instance().ctx(), "bob").await;
    let other = get_as(
        &server,
        PRIVATE_PAGE,
        &[("x-forwarded-user", "bob"), ("cookie", &cookie)],
    )
    .await;
    other.assert_status(200);
    assert!(sets_session(&other));
    let stale = get_as(&server, PRIVATE_PAGE, &[("cookie", &cookie)]).await;
    assert!(
        stale.location().unwrap().starts_with("/user/login"),
        "alice's session ended"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn an_unknown_user_is_created_only_when_the_policy_allows() {
    let server = server(&["127.0.0.1"], true).await;
    let ctx = server.instance().ctx().clone();
    let headers = [
        ("x-forwarded-user", "bob"),
        ("x-forwarded-email", "bob@corp.example"),
    ];
    // Registration is closed by default.
    let r = get_as(&server, PRIVATE_PAGE, &headers).await;
    assert!(r.location().unwrap().starts_with("/user/login"));
    assert!(users::get_user(&ctx, &Actor::System, "bob".into()).await.is_err());
    // Open, but the domain is not on the allow-list.
    open_registration(&ctx, &["other.example"]).await;
    let r = get_as(&server, PRIVATE_PAGE, &headers).await;
    assert!(r.location().unwrap().starts_with("/user/login"));
    // Allowed.
    open_registration(&ctx, &["corp.example"]).await;
    let r = get_as(&server, PRIVATE_PAGE, &headers).await;
    r.assert_status(200);
    let bob = users::get_user(&ctx, &Actor::System, "bob".into()).await.unwrap();
    assert_eq!(bob.private.unwrap().email, "bob@corp.example");
    server.shutdown().await;
}

#[tokio::test]
async fn a_disabled_user_is_refused() {
    let server = server(&["127.0.0.1"], true).await;
    let ctx = server.instance().ctx().clone();
    user(&ctx, "carol").await;
    users::disable_user(&ctx, &Actor::System, "carol".into())
        .await
        .unwrap();
    let r = get_as(&server, PRIVATE_PAGE, &[("x-forwarded-user", "carol")]).await;
    r.assert_status(403);
    assert!(!sets_session(&r));
    server.shutdown().await;
}

#[tokio::test]
async fn git_and_mcp_do_not_read_the_header() {
    let server = server(&["127.0.0.1"], false).await;
    user(server.instance().ctx(), "alice").await;
    let client = server.client();
    let mcp = client
        .send(
            client
                .reqwest()
                .post(client.url("/mcp"))
                .header("x-forwarded-user", "alice")
                .body("{}"),
        )
        .await;
    assert_ne!(mcp.status(), 200);
    let git = get_as(
        &server,
        "/alice/none.git/info/refs?service=git-receive-pack",
        &[("x-forwarded-user", "alice")],
    )
    .await;
    assert!(matches!(git.status(), 401 | 404), "{}", git.status());
    assert!(!sets_session(&mcp) && !sets_session(&git));
    server.shutdown().await;
}

#[test]
fn the_settings_come_from_the_environment_and_are_checked() {
    let load = |env: &[(&str, &str)]| {
        Settings::load(&LoadInput {
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            ..LoadInput::default()
        })
    };
    let ok = load(&[
        ("COVE_AUTH_REVERSE_PROXY_ENABLED", "true"),
        ("COVE_AUTH_REVERSE_PROXY_TRUSTED_PROXIES", "10.0.0.0/8, fd00::/8"),
        ("COVE_AUTH_REVERSE_PROXY_USER_HEADER", "X-Remote-User"),
    ])
    .unwrap();
    assert!(ok.settings.auth.reverse_proxy.enabled);
    assert_eq!(
        ok.settings.auth.reverse_proxy.trusted_proxies,
        ["10.0.0.0/8", "fd00::/8"]
    );
    assert!(!Settings::default().auth.reverse_proxy.enabled, "off by default");
    // Enabled without a proxy, or with a bad entry: refused at load.
    let error = load(&[("COVE_AUTH_REVERSE_PROXY_ENABLED", "true")])
        .unwrap_err()
        .to_string();
    assert!(error.contains("auth.reverse_proxy.trusted_proxies"), "{error}");
    let error = load(&[
        ("COVE_AUTH_REVERSE_PROXY_ENABLED", "true"),
        ("COVE_AUTH_REVERSE_PROXY_TRUSTED_PROXIES", "nonsense"),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("nonsense"), "{error}");
}
