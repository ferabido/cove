//! E03.14: the OAuth 2.1 authorization server through a real server of the harness, with an HTTP client
//! standing in for an OAuth client library and a browser (cookie jar) for the user: the code flow with PKCE,
//! the attacks of RFC 9700 (replay, redirect manipulation, CSRF on consent, stolen codes and refresh
//! tokens), client authentication, metadata, and a token from the flow working on `/mcp`.

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_core::oauth::{self, CreateApplication, CreatedApplication};
use cove_core::users::{self, CreateUser};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestResponse, TestServer};
use serde_json::Value;
use sha2::{Digest, Sha256};

const PASSWORD: &str = "Tr0ub4dor&3";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const REDIRECT: &str = "https://client.example/cb";

fn challenge() -> String {
    Base64UrlUnpadded::encode_string(&Sha256::digest(VERIFIER.as_bytes()))
}

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn app(ctx: &Ctx, owner: &str, name: &str, confidential: bool) -> CreatedApplication {
    oauth::create_application(
        ctx,
        &Actor::System,
        CreateApplication {
            owner: Some(oauth::ApplicationOwner::User(owner.into())),
            name: name.to_owned(),
            redirect_uris: vec![REDIRECT.to_owned()],
            confidential,
        },
    )
    .await
    .unwrap()
}

async fn browser(server: &TestServer, login: &str) -> TestClient {
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD)],
        )
        .await
        .assert_status(303);
    client
}

/// A client without cookies: an OAuth client program.
fn program(server: &TestServer) -> TestClient {
    TestClient::new(server.base_url())
}

fn authorize_path(client_id: &str, extra: &[(&str, &str)]) -> String {
    let mut fields = vec![
        ("client_id", client_id.to_owned()),
        ("redirect_uri", REDIRECT.to_owned()),
        ("response_type", "code".to_owned()),
        ("scope", "read:user write:issue".to_owned()),
        ("state", "st4te".to_owned()),
        ("code_challenge", challenge()),
        ("code_challenge_method", "S256".to_owned()),
    ];
    for (key, value) in extra {
        fields.retain(|(k, _)| k != key);
        fields.push((key, (*value).to_owned()));
    }
    fields.retain(|(_, v)| !v.is_empty());
    format!(
        "/login/oauth/authorize?{}",
        serde_urlencoded::to_string(&fields).unwrap()
    )
}

/// The parameters of a redirect `Location`.
fn query_of(location: &str) -> Vec<(String, String)> {
    let query = location.split_once('?').map_or("", |(_, q)| q);
    serde_urlencoded::from_str(query).unwrap()
}

fn param(location: &str, name: &str) -> Option<String> {
    query_of(location)
        .into_iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v)
}

/// authorize -> consent page -> approve; returns the redirect to the client.
async fn approve(browser: &TestClient, path: &str) -> String {
    let response = browser.get(path).await;
    response.assert_status(303);
    let consent = response.location().unwrap().to_owned();
    assert!(consent.starts_with("/user/consent?request="), "{consent}");
    let token = browser.csrf_token(&consent).await;
    let request = param(&consent, "request").unwrap();
    let done = browser
        .post_form_csrf(
            "/user/consent",
            &token,
            &[("request", &request), ("decision", "approve")],
        )
        .await;
    done.assert_status(303);
    done.location().unwrap().to_owned()
}

fn token_form<'a>(client_id: &'a str, code: &'a str, verifier: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code),
        ("redirect_uri", REDIRECT),
        ("code_verifier", verifier),
    ]
}

fn json(response: &TestResponse) -> Value {
    response.json()
}

async fn mcp_works(server: &TestServer, token: &str) -> bool {
    cove_test::McpClient::try_connect(&server.url("/mcp"), Some(token))
        .await
        .is_ok()
}

#[tokio::test]
async fn the_full_flow_gives_a_token_that_works_on_the_mcp_endpoint() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent <b>", false).await;
    let id = app.application.client_id.clone();
    let alice = browser(&server, "alice").await;

    // The consent page shows who asks, for what, and where the browser goes next.
    let response = alice.get(&authorize_path(&id, &[])).await;
    response.assert_status(303);
    let consent = response.location().unwrap().to_owned();
    let page = alice.get_page(&consent).await;
    page.assert_text("#consent-client strong", "Agent <b>")
        .assert_exists("#consent-scopes")
        .assert_count("#consent-scopes li", 2)
        .assert_text("#consent-redirect code", "client.example")
        .assert_exists("#consent-all-repositories")
        .assert_exists("button#approve");
    assert!(!page.source().contains("<b>"), "the name is escaped");

    let token = alice.csrf_token(&consent).await;
    let request = param(&consent, "request").unwrap();
    let done = alice
        .post_form_csrf(
            "/user/consent",
            &token,
            &[("request", &request), ("decision", "approve")],
        )
        .await;
    done.assert_status(303);
    let back = done.location().unwrap();
    assert!(back.starts_with("https://client.example/cb?"), "{back}");
    assert_eq!(param(back, "state").as_deref(), Some("st4te"));
    assert_eq!(
        param(back, "iss").as_deref(),
        Some(server.base_url().trim_end_matches('/'))
    );
    let code = param(back, "code").unwrap();

    let client = program(&server);
    let response = client
        .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
        .await;
    response.assert_status(200);
    assert_eq!(response.header("cache-control"), Some("no-store"));
    let body = json(&response);
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(body["expires_in"], 3600);
    assert_eq!(body["scope"], "write:issue read:user");
    let access = body["access_token"].as_str().unwrap().to_owned();
    assert!(body["refresh_token"].as_str().unwrap().starts_with("cove_rt_"));

    // The token is a normal access token: the MCP endpoint takes it, with its scopes.
    let mcp = cove_test::McpClient::connect(&server.url("/mcp"), Some(&access)).await;
    let who = mcp.call("whoami", serde_json::json!({})).await.unwrap();
    assert!(who.to_string().contains("alice"), "{who}");
    let names = mcp.tool_names().await;
    assert!(names.contains(&"whoami".to_owned()));
    assert!(!names.contains(&"list_tokens".to_owned()) || who.to_string().contains("read:user"));
    mcp.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn an_anonymous_visitor_signs_in_first_and_comes_back() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let path = authorize_path(&app.application.client_id, &[]);
    let client = server.client();
    let response = client.get(&path).await;
    response.assert_status(303);
    let location = response.location().unwrap();
    assert!(location.starts_with("/user/login?redirect_to="), "{location}");
    assert_eq!(param(location, "redirect_to").unwrap(), path);
    server.shutdown().await;
}

#[tokio::test]
async fn bad_requests_never_redirect_to_an_unregistered_address() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let id = app.application.client_id.clone();
    let alice = browser(&server, "alice").await;
    for path in [
        authorize_path("cove_app_nope", &[]),
        authorize_path(&id, &[("redirect_uri", "https://evil.example/cb")]),
        authorize_path(&id, &[("redirect_uri", "https://client.example/cb/..")]),
        authorize_path(
            &id,
            &[("redirect_uri", "https://client.example/cb?next=//evil.example")],
        ),
        // A parameter twice.
        format!("{}&state=again", authorize_path(&id, &[])),
        "/login/oauth/authorize".to_owned(),
    ] {
        let response = alice.get(&path).await;
        response.assert_status(400);
        assert_eq!(response.location(), None, "{path}");
        response.page().assert_exists("#authorize-error");
    }
    // Errors after the redirect address is known go there, with the state and the issuer.
    for (extra, error) in [
        (("code_challenge", ""), "invalid_request"),
        (("code_challenge_method", "plain"), "invalid_request"),
        (("response_type", "token"), "unsupported_response_type"),
        (("scope", "root"), "invalid_scope"),
        (("scope", ""), "invalid_scope"),
        (("resource", "https://other.example/mcp"), "invalid_target"),
    ] {
        let response = alice.get(&authorize_path(&id, &[extra])).await;
        response.assert_status(303);
        let location = response.location().unwrap();
        assert!(location.starts_with("https://client.example/cb?"), "{location}");
        assert_eq!(param(location, "error").as_deref(), Some(error), "{extra:?}");
        assert_eq!(param(location, "state").as_deref(), Some("st4te"));
        assert!(param(location, "iss").is_some());
        assert_eq!(param(location, "code"), None);
    }
    server.shutdown().await;
}

#[tokio::test]
async fn denying_redirects_with_access_denied() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let alice = browser(&server, "alice").await;
    let response = alice.get(&authorize_path(&app.application.client_id, &[])).await;
    let consent = response.location().unwrap().to_owned();
    let token = alice.csrf_token(&consent).await;
    let request = param(&consent, "request").unwrap();
    let done = alice
        .post_form_csrf(
            "/user/consent",
            &token,
            &[("request", &request), ("decision", "deny")],
        )
        .await;
    done.assert_status(303);
    let back = done.location().unwrap();
    assert_eq!(param(back, "error").as_deref(), Some("access_denied"));
    assert_eq!(param(back, "state").as_deref(), Some("st4te"));
    assert_eq!(param(back, "code"), None);
    server.shutdown().await;
}

#[tokio::test]
async fn consent_is_protected_against_csrf_and_belongs_to_one_user() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    user(server.services(), "mallory").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let alice = browser(&server, "alice").await;
    let response = alice.get(&authorize_path(&app.application.client_id, &[])).await;
    let consent = response.location().unwrap().to_owned();
    let request = param(&consent, "request").unwrap();

    // A forged cross-site post without the token, and one with a cross-site marker, are refused.
    alice
        .post_form("/user/consent", &[("request", &request), ("decision", "approve")])
        .await
        .assert_status(403);
    let token = alice.csrf_token(&consent).await;
    let forged = alice
        .send(
            alice
                .reqwest()
                .post(alice.url("/user/consent"))
                .header("sec-fetch-site", "cross-site")
                .form(&[
                    ("request", request.as_str()),
                    ("decision", "approve"),
                    ("_csrf", token.as_str()),
                ]),
        )
        .await;
    forged.assert_status(403);
    assert_eq!(forged.location(), None);

    // Another signed-in user, even with a valid token of their own, cannot decide Alice's request.
    let mallory = browser(&server, "mallory").await;
    let mtoken = mallory.csrf_token("/user/login").await;
    mallory
        .post_form_csrf(
            "/user/consent",
            &mtoken,
            &[("request", &request), ("decision", "approve")],
        )
        .await
        .assert_status(404);
    mallory.get(&consent).await.assert_status(404);

    // Alice's own, valid decision still works afterwards, once.
    let ok = alice
        .post_form_csrf(
            "/user/consent",
            &token,
            &[("request", &request), ("decision", "approve")],
        )
        .await;
    ok.assert_status(303);
    alice
        .post_form_csrf(
            "/user/consent",
            &token,
            &[("request", &request), ("decision", "approve")],
        )
        .await
        .assert_status(404);
    server.shutdown().await;
}

#[tokio::test]
async fn pkce_replay_and_stolen_codes_are_refused() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let id = app.application.client_id.clone();
    let alice = browser(&server, "alice").await;
    let client = program(&server);
    let get_code = || async {
        let back = approve(&alice, &authorize_path(&id, &[])).await;
        param(&back, "code").unwrap()
    };

    // Wrong verifier: refused, and the code is burnt.
    let code = get_code().await;
    let wrong = client
        .post_form(
            "/login/oauth/access_token",
            &token_form(&id, &code, &"x".repeat(43)),
        )
        .await;
    wrong.assert_status(400);
    assert_eq!(json(&wrong)["error"], "invalid_grant");
    client
        .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
        .await
        .assert_status(400);

    // Without a verifier.
    let code = get_code().await;
    let mut form = token_form(&id, &code, VERIFIER);
    form.retain(|(k, _)| *k != "code_verifier");
    let missing = client.post_form("/login/oauth/access_token", &form).await;
    assert_eq!(json(&missing)["error"], "invalid_request");

    // A redirect address that differs from the request's.
    let code = get_code().await;
    let mut form = token_form(&id, &code, VERIFIER);
    form.retain(|(k, _)| *k != "redirect_uri");
    form.push(("redirect_uri", "https://evil.example/cb"));
    assert_eq!(
        json(&client.post_form("/login/oauth/access_token", &form).await)["error"],
        "invalid_grant"
    );

    // Replay: the second use fails and revokes the token the first one made.
    let code = get_code().await;
    let first = client
        .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
        .await;
    first.assert_status(200);
    let access = json(&first)["access_token"].as_str().unwrap().to_owned();
    assert!(mcp_works(&server, &access).await);
    let replay = client
        .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
        .await;
    replay.assert_status(400);
    assert_eq!(json(&replay)["error"], "invalid_grant");
    assert!(
        !mcp_works(&server, &access).await,
        "the token of a replayed code is revoked"
    );

    // Other grant types and content types.
    let other = client
        .post_form(
            "/login/oauth/access_token",
            &[("grant_type", "password"), ("client_id", &id)],
        )
        .await;
    assert_eq!(json(&other)["error"], "unsupported_grant_type");
    let wrong_type = client
        .send(
            client
                .reqwest()
                .post(client.url("/login/oauth/access_token"))
                .json(&serde_json::json!({"grant_type": "authorization_code"})),
        )
        .await;
    wrong_type.assert_status(400);
    server.shutdown().await;
}

#[tokio::test]
async fn refresh_tokens_rotate_and_reuse_revokes_the_grant() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let id = app.application.client_id.clone();
    let alice = browser(&server, "alice").await;
    let client = program(&server);
    let back = approve(&alice, &authorize_path(&id, &[])).await;
    let code = param(&back, "code").unwrap();
    let first = json(
        &client
            .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
            .await,
    );
    let refresh = |token: &str, scope: Option<&str>| {
        let mut form = vec![
            ("grant_type".to_owned(), "refresh_token".to_owned()),
            ("client_id".to_owned(), id.clone()),
            ("refresh_token".to_owned(), token.to_owned()),
        ];
        if let Some(scope) = scope {
            form.push(("scope".to_owned(), scope.to_owned()));
        }
        let client = client.clone();
        async move {
            let fields: Vec<(&str, &str)> = form.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            client.post_form("/login/oauth/access_token", &fields).await
        }
    };
    let r1 = first["refresh_token"].as_str().unwrap().to_owned();
    // Widening is refused, narrowing works.
    assert_eq!(
        json(&refresh(&r1, Some("write:repository")).await)["error"],
        "invalid_scope"
    );
    let second = refresh(&r1, Some("read:user")).await;
    second.assert_status(200);
    let second = json(&second);
    assert_eq!(second["scope"], "read:user");
    let r2 = second["refresh_token"].as_str().unwrap().to_owned();
    assert_ne!(r1, r2);
    let access2 = second["access_token"].as_str().unwrap().to_owned();
    assert!(mcp_works(&server, &access2).await);
    // The used one again: the whole grant is revoked.
    let replay = refresh(&r1, None).await;
    replay.assert_status(400);
    assert_eq!(json(&replay)["error"], "invalid_grant");
    assert!(!mcp_works(&server, &access2).await);
    assert_eq!(json(&refresh(&r2, None).await)["error"], "invalid_grant");
    server.shutdown().await;
}

#[tokio::test]
async fn confidential_clients_authenticate_by_basic_or_post() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Server", true).await;
    let id = app.application.client_id.clone();
    let secret = app.secret.as_ref().unwrap().expose().to_owned();
    let alice = browser(&server, "alice").await;
    let client = program(&server);
    let get_code = || async { param(&approve(&alice, &authorize_path(&id, &[])).await, "code").unwrap() };

    // No credentials, wrong secret: 401.
    let code = get_code().await;
    let none = client
        .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
        .await;
    none.assert_status(401);
    assert_eq!(json(&none)["error"], "invalid_client");
    let mut wrong = token_form(&id, &code, VERIFIER);
    wrong.push(("client_secret", "cove_cs_wrong"));
    client
        .post_form("/login/oauth/access_token", &wrong)
        .await
        .assert_status(401);

    // client_secret_post.
    let mut post = token_form(&id, &code, VERIFIER);
    post.push(("client_secret", &secret));
    client
        .post_form("/login/oauth/access_token", &post)
        .await
        .assert_status(200);

    // client_secret_basic.
    let code = get_code().await;
    let mut form = token_form(&id, &code, VERIFIER);
    form.retain(|(k, _)| *k != "client_id");
    let basic = client
        .send(
            client
                .reqwest()
                .post(client.url("/login/oauth/access_token"))
                .basic_auth(&id, Some(&secret))
                .form(&form),
        )
        .await;
    basic.assert_status(200);
    // A wrong secret by Basic: 401 with a challenge.
    let code = get_code().await;
    let mut form = token_form(&id, &code, VERIFIER);
    form.retain(|(k, _)| *k != "client_id");
    let bad = client
        .send(
            client
                .reqwest()
                .post(client.url("/login/oauth/access_token"))
                .basic_auth(&id, Some("nope"))
                .form(&form),
        )
        .await;
    bad.assert_status(401);
    assert!(bad.header("www-authenticate").unwrap().starts_with("Basic"));
    // Both methods at once are refused.
    let mut both = token_form(&id, &code, VERIFIER);
    both.push(("client_secret", &secret));
    let both = client
        .send(
            client
                .reqwest()
                .post(client.url("/login/oauth/access_token"))
                .basic_auth(&id, Some(&secret))
                .form(&both),
        )
        .await;
    both.assert_status(400);
    server.shutdown().await;
}

#[tokio::test]
async fn a_repository_restricted_grant_is_shown_on_the_consent_page() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    cove_core::repos::create_repository(
        server.services(),
        &Actor::System,
        cove_core::repos::CreateRepository {
            owner: Some("alice".into()),
            name: "one".to_owned(),
            visibility: cove_core::repos::Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let app = app(server.services(), "alice", "Agent", false).await;
    let alice = browser(&server, "alice").await;
    let path = format!(
        "{}&repository=alice%2Fone",
        authorize_path(&app.application.client_id, &[])
    );
    let consent = alice.get(&path).await.location().unwrap().to_owned();
    let page = alice.get_page(&consent).await;
    page.assert_text("#consent-repositories li", "alice/one");
    // An unknown repository is an error at the client.
    let path = format!(
        "{}&repository=alice%2Fmissing",
        authorize_path(&app.application.client_id, &[])
    );
    let response = alice.get(&path).await;
    response.assert_status(303);
    assert_eq!(
        param(response.location().unwrap(), "error").as_deref(),
        Some("invalid_request")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn revocation_and_metadata() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let id = app.application.client_id.clone();
    let alice = browser(&server, "alice").await;
    let client = program(&server);
    let code = param(&approve(&alice, &authorize_path(&id, &[])).await, "code").unwrap();
    let issued = json(
        &client
            .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
            .await,
    );
    let access = issued["access_token"].as_str().unwrap().to_owned();
    assert!(mcp_works(&server, &access).await);

    client
        .post_form(
            "/login/oauth/revoke",
            &[("client_id", &id), ("token", "nonsense")],
        )
        .await
        .assert_status(200);
    assert!(mcp_works(&server, &access).await);
    client
        .post_form("/login/oauth/revoke", &[("client_id", &id), ("token", &access)])
        .await
        .assert_status(200);
    assert!(!mcp_works(&server, &access).await);
    client
        .post_form(
            "/login/oauth/revoke",
            &[("client_id", "cove_app_nope"), ("token", &access)],
        )
        .await
        .assert_status(401);

    let metadata = client.get("/.well-known/oauth-authorization-server").await;
    metadata.assert_status(200);
    assert_eq!(metadata.header("access-control-allow-origin"), Some("*"));
    let metadata = json(&metadata);
    let base = server.base_url();
    let base = base.trim_end_matches('/');
    assert_eq!(metadata["issuer"], base);
    assert_eq!(
        metadata["authorization_endpoint"],
        format!("{base}/login/oauth/authorize")
    );
    assert_eq!(
        metadata["token_endpoint"],
        format!("{base}/login/oauth/access_token")
    );
    assert_eq!(
        metadata["code_challenge_methods_supported"],
        serde_json::json!(["S256"])
    );
    client
        .get("/.well-known/oauth-authorization-server/other")
        .await
        .assert_status(404);
    // The token endpoint takes no GET and answers a preflight.
    client.get("/login/oauth/access_token").await.assert_status(405);
    let options = client
        .send(
            client
                .reqwest()
                .request(reqwest::Method::OPTIONS, client.url("/login/oauth/access_token")),
        )
        .await;
    options.assert_status(204);
    assert_eq!(options.header("access-control-allow-origin"), Some("*"));
    server.shutdown().await;
}

// ---- OpenID Connect (E04.4) ---------------------------------------------------------------------------

/// What a relying party does with an ID token: the key by `kid` from the published key set, the ES256
/// signature checked with ring, the claims returned.
fn verify_id_token(jwt: &str, jwks: &Value) -> Value {
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
    let decode = |text: &str| Base64UrlUnpadded::decode_vec(text).unwrap();
    let [header, payload, signature] = jwt.split('.').collect::<Vec<_>>()[..] else {
        panic!("not a compact JWS")
    };
    let header: Value = serde_json::from_slice(&decode(header)).unwrap();
    let key = jwks["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["kid"] == header["kid"])
        .expect("the key is published");
    let mut point = vec![4u8];
    point.extend(decode(key["x"].as_str().unwrap()));
    point.extend(decode(key["y"].as_str().unwrap()));
    let signed = jwt.rsplit_once('.').unwrap().0;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
        .verify(signed.as_bytes(), &decode(signature))
        .expect("the signature verifies");
    serde_json::from_slice(&decode(payload)).unwrap()
}

#[tokio::test]
async fn a_relying_party_signs_a_user_in_with_discovery_id_token_and_userinfo() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Jenkins", false).await;
    let id = app.application.client_id.clone();
    let alice = browser(&server, "alice").await;
    let client = program(&server);
    let base = server.base_url();
    let base = base.trim_end_matches('/');

    // Discovery, and the key set it points to.
    let discovery = client.get("/.well-known/openid-configuration").await;
    discovery.assert_status(200);
    assert_eq!(discovery.header("access-control-allow-origin"), Some("*"));
    let discovery = json(&discovery);
    assert_eq!(discovery["issuer"], base);
    assert_eq!(discovery["jwks_uri"], format!("{base}/login/oauth/keys"));
    assert_eq!(
        discovery["userinfo_endpoint"],
        format!("{base}/login/oauth/userinfo")
    );
    assert_eq!(
        discovery["id_token_signing_alg_values_supported"],
        serde_json::json!(["ES256"])
    );
    client
        .get("/.well-known/openid-configuration/other")
        .await
        .assert_status(404);

    // The consent page describes the identity scopes.
    let path = authorize_path(
        &id,
        &[("scope", "openid profile email"), ("nonce", "n-0S6_WzA2Mj")],
    );
    let response = alice.get(&path).await;
    response.assert_status(303);
    let consent = response.location().unwrap().to_owned();
    let page = alice.get_page(&consent).await;
    page.assert_count("#consent-scopes li", 3);
    assert!(
        page.source().contains("Read your email address"),
        "{}",
        page.source()
    );
    let german = alice
        .send(
            alice
                .reqwest()
                .get(alice.url(&consent))
                .header("accept-language", "de"),
        )
        .await;
    assert!(german.text().contains("Ihre E-Mail-Adresse lesen"));

    let token = alice.csrf_token(&consent).await;
    let request = param(&consent, "request").unwrap();
    let done = alice
        .post_form_csrf(
            "/user/consent",
            &token,
            &[("request", &request), ("decision", "approve")],
        )
        .await;
    let code = param(done.location().unwrap(), "code").unwrap();
    let response = client
        .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
        .await;
    response.assert_status(200);
    let body = json(&response);
    assert_eq!(body["scope"], "openid profile email");
    let jwks = client.get("/login/oauth/keys").await;
    jwks.assert_status(200);
    let jwks = json(&jwks);
    let claims = verify_id_token(body["id_token"].as_str().unwrap(), &jwks);
    assert_eq!(claims["iss"], base);
    assert_eq!(claims["aud"], id.as_str());
    assert_eq!(claims["nonce"], "n-0S6_WzA2Mj");
    assert_eq!(claims["email"], "alice@example.com");
    assert_eq!(claims["preferred_username"], "alice");
    assert!(claims.get("groups").is_none());
    // `auth_time` is when the user signed in (the session), not when the code was made.
    assert!(claims["auth_time"].as_i64().unwrap() <= claims["iat"].as_i64().unwrap());

    // Userinfo with the access token; without or with a wrong one it asks for a token.
    let access = body["access_token"].as_str().unwrap();
    let info = client
        .send(
            client
                .reqwest()
                .get(client.url("/login/oauth/userinfo"))
                .bearer_auth(access),
        )
        .await;
    info.assert_status(200);
    let info = json(&info);
    assert_eq!(info["sub"], claims["sub"]);
    assert_eq!(info["email"], "alice@example.com");
    client.get("/login/oauth/userinfo").await.assert_status(401);
    let wrong = client
        .send(
            client
                .reqwest()
                .get(client.url("/login/oauth/userinfo"))
                .bearer_auth("nope"),
        )
        .await;
    wrong.assert_status(401);
    assert!(
        wrong
            .header("www-authenticate")
            .unwrap()
            .contains("invalid_token")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn userinfo_without_openid_in_the_grant_is_forbidden() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let app = app(server.services(), "alice", "Agent", false).await;
    let id = app.application.client_id.clone();
    let alice = browser(&server, "alice").await;
    let client = program(&server);
    let code = param(&approve(&alice, &authorize_path(&id, &[])).await, "code").unwrap();
    let body = json(
        &client
            .post_form("/login/oauth/access_token", &token_form(&id, &code, VERIFIER))
            .await,
    );
    assert!(body.get("id_token").is_none());
    let info = client
        .send(
            client
                .reqwest()
                .get(client.url("/login/oauth/userinfo"))
                .bearer_auth(body["access_token"].as_str().unwrap()),
        )
        .await;
    info.assert_status(403);
    assert!(
        info.header("www-authenticate")
            .unwrap()
            .contains("insufficient_scope")
    );
    server.shutdown().await;
}
