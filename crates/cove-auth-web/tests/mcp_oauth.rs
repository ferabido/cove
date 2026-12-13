//! E03.15: MCP authorization through a real server of the harness. The flow an MCP client with OAuth
//! support runs, step by step as the MCP authorization specification (revision 2025-11-25) has it:
//! challenge with the protected resource metadata, authorization server metadata, registration (dynamic
//! registration and client ID metadata documents), authorization with a resource indicator, a token bound
//! to `/mcp`, the refusal of a token for another resource, and the scope step-up after `403`. The
//! server-side request forgery cases of the metadata documents run against the server's real fetcher.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_core::oauth::{ClientMetadataFetcher, FetchFailure, FetchedDocument};
use cove_core::users::{self, CreateUser};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestResponse, TestServer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

const PASSWORD: &str = "Tr0ub4dor&3";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const LOOPBACK: &str = "http://127.0.0.1:8123/callback";
const DOCUMENT: &str = "https://client.example/oauth/client.json";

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

fn param(location: &str, name: &str) -> Option<String> {
    let query = location.split_once('?').map_or("", |(_, q)| q);
    serde_urlencoded::from_str::<Vec<(String, String)>>(query)
        .unwrap()
        .into_iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v)
}

fn authorize_path(client_id: &str, redirect: &str, scope: &str, resource: Option<&str>) -> String {
    let mut fields = vec![
        ("client_id", client_id.to_owned()),
        ("redirect_uri", redirect.to_owned()),
        ("response_type", "code".to_owned()),
        ("scope", scope.to_owned()),
        ("state", "st4te".to_owned()),
        ("code_challenge", challenge()),
        ("code_challenge_method", "S256".to_owned()),
    ];
    if let Some(resource) = resource {
        fields.push(("resource", resource.to_owned()));
    }
    format!(
        "/login/oauth/authorize?{}",
        serde_urlencoded::to_string(&fields).unwrap()
    )
}

/// authorize -> consent -> approve; the code of the redirect.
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
    param(done.location().unwrap(), "code").expect("a code")
}

async fn exchange(
    server: &TestServer,
    client_id: &str,
    redirect: &str,
    code: &str,
    resource: Option<&str>,
) -> Value {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code),
        ("redirect_uri", redirect),
        ("code_verifier", VERIFIER),
    ];
    if let Some(resource) = resource {
        form.push(("resource", resource));
    }
    let response = TestClient::new(server.base_url())
        .post_form("/login/oauth/access_token", &form)
        .await;
    response.assert_status(200);
    response.json()
}

async fn access_token(
    server: &TestServer,
    browser: &TestClient,
    client_id: &str,
    redirect: &str,
    scope: &str,
    resource: &str,
) -> String {
    let code = approve(
        browser,
        &authorize_path(client_id, redirect, scope, Some(resource)),
    )
    .await;
    exchange(server, client_id, redirect, &code, Some(resource)).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn register(server: &TestServer, body: Value) -> TestResponse {
    TestClient::new(server.base_url())
        .post_json("/login/oauth/register", &body)
        .await
}

fn mcp_url(server: &TestServer) -> String {
    server.url("/mcp")
}

fn mcp_resource(server: &TestServer) -> String {
    format!("{}/mcp", server.base_url().trim_end_matches('/'))
}

/// A raw JSON-RPC POST to the MCP endpoint.
async fn raw(url: &str, token: &str, session: Option<&str>, body: &Value) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {token}"))
        .json(body);
    if let Some(session) = session {
        request = request
            .header("mcp-session-id", session)
            .header("mcp-protocol-version", "2025-11-25");
    }
    request.send().await.unwrap()
}

async fn open_session(url: &str, token: &str) -> String {
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "raw", "version": "1"}}});
    let response = raw(url, token, None, &initialize).await;
    assert_eq!(response.status(), 200);
    let id = response.headers()["mcp-session-id"].to_str().unwrap().to_owned();
    let _ = response.text().await;
    let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    assert_eq!(raw(url, token, Some(&id), &initialized).await.status(), 202);
    id
}

// ---- Discovery ---------------------------------------------------------------------------------------

#[tokio::test]
async fn the_challenge_leads_to_the_metadata_of_the_resource_and_of_the_authorization_server() {
    let server = TestServer::start().await;
    let base = server.base_url().trim_end_matches('/').to_owned();
    let http = TestClient::new(server.base_url());
    // 1. No credentials where the instance requires signing in: 401 with the pointer (RFC 9728).
    cove_core::instance::update_instance_settings(
        server.services(),
        &Actor::System,
        cove_core::instance::UpdateInstanceSettings {
            require_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let response = reqwest::Client::new()
        .post(mcp_url(&server))
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        challenge,
        format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"")
    );

    // 2. The protected resource metadata, at the named URL and at the path-suffixed one.
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let response = http.get(path).await;
        response.assert_status(200);
        let resource: Value = response.json();
        assert_eq!(resource["resource"], format!("{base}/mcp"));
        assert_eq!(resource["authorization_servers"], json!([base]));
        assert_eq!(resource["bearer_methods_supported"], json!(["header"]));
    }

    // 3. The authorization server metadata (RFC 8414) of the server named there.
    let response = http.get("/.well-known/oauth-authorization-server").await;
    response.assert_status(200);
    let metadata: Value = response.json();
    assert_eq!(metadata["issuer"], base);
    assert_eq!(
        metadata["registration_endpoint"],
        format!("{base}/login/oauth/register")
    );
    assert_eq!(metadata["client_id_metadata_document_supported"], true);
    // The OpenID Connect discovery document carries the same registration fields.
    let oidc: Value = http.get("/.well-known/openid-configuration").await.json();
    assert_eq!(oidc["registration_endpoint"], metadata["registration_endpoint"]);
    assert_eq!(oidc["client_id_metadata_document_supported"], true);
    assert_eq!(metadata["code_challenge_methods_supported"], json!(["S256"]));
    assert!(
        metadata["token_endpoint_auth_methods_supported"]
            .as_array()
            .unwrap()
            .contains(&json!("none"))
    );
    server.shutdown().await;
}

// ---- Dynamic client registration ---------------------------------------------------------------------

#[tokio::test]
async fn a_client_registers_itself_and_the_registration_can_be_switched_off() {
    let server = TestServer::start().await;
    let response = register(
        &server,
        json!({
            "client_name": "MCP Inspector",
            "redirect_uris": [LOOPBACK],
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
        }),
    )
    .await;
    response.assert_status(201);
    assert_eq!(response.header("cache-control"), Some("no-store"));
    let client: Value = response.json();
    assert!(client["client_id"].as_str().unwrap().starts_with("cove_app_"));
    assert!(
        client.get("client_secret").is_none(),
        "a public client has no secret"
    );
    assert_eq!(client["redirect_uris"], json!([LOOPBACK]));
    assert_eq!(client["token_endpoint_auth_method"], "none");
    assert!(client["client_id_issued_at"].as_i64().unwrap() > 0);

    for (body, error) in [
        (
            json!({"redirect_uris": ["http://client.example/cb"]}),
            "invalid_redirect_uri",
        ),
        (
            json!({"redirect_uris": ["javascript:alert(1)"]}),
            "invalid_redirect_uri",
        ),
        (json!({"redirect_uris": []}), "invalid_redirect_uri"),
        (json!({}), "invalid_redirect_uri"),
        (
            json!({"redirect_uris": [LOOPBACK], "token_endpoint_auth_method": "client_secret_post"}),
            "invalid_client_metadata",
        ),
        (
            json!({"redirect_uris": [LOOPBACK], "grant_types": ["password"]}),
            "invalid_client_metadata",
        ),
        (json!({"redirect_uris": LOOPBACK}), "invalid_client_metadata"),
        (
            json!({"redirect_uris": [LOOPBACK], "client_name": 7}),
            "invalid_client_metadata",
        ),
        (json!([1]), "invalid_client_metadata"),
    ] {
        let response = register(&server, body.clone()).await;
        response.assert_status(400);
        assert_eq!(response.json::<Value>()["error"], error, "{body}");
    }
    // Not JSON.
    TestClient::new(server.base_url())
        .post_form("/login/oauth/register", &[("redirect_uris", LOOPBACK)])
        .await
        .assert_status(400);
    // The preflight of a browser client.
    let preflight = TestClient::new(server.base_url())
        .send(reqwest::Client::new().request(reqwest::Method::OPTIONS, server.url("/login/oauth/register")))
        .await;
    preflight.assert_status(204);
    assert_eq!(preflight.header("access-control-allow-origin"), Some("*"));

    // Switched off: refused, and the metadata does not offer it.
    cove_core::instance::update_instance_settings(
        server.services(),
        &Actor::System,
        cove_core::instance::UpdateInstanceSettings {
            oauth_dynamic_registration: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let refused = register(&server, json!({"redirect_uris": [LOOPBACK]})).await;
    refused.assert_status(403);
    assert_eq!(refused.json::<Value>()["error"], "access_denied");
    let metadata: Value = TestClient::new(server.base_url())
        .get("/.well-known/oauth-authorization-server")
        .await
        .json();
    assert!(metadata.get("registration_endpoint").is_none());
    server.shutdown().await;
}

#[tokio::test]
async fn registration_is_rate_limited_per_address() {
    let server = TestServer::start().await;
    for _ in 0..10 {
        register(&server, json!({"redirect_uris": [LOOPBACK]}))
            .await
            .assert_status(201);
    }
    let limited = register(&server, json!({"redirect_uris": [LOOPBACK]})).await;
    limited.assert_status(429);
    assert_eq!(limited.json::<Value>()["error"], "temporarily_unavailable");
    server.shutdown().await;
}

// ---- The whole flow, resource indicators, step-up ----------------------------------------------------

#[tokio::test]
async fn a_registered_client_connects_to_mcp_and_a_token_for_another_resource_is_refused() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let alice = browser(&server, "alice").await;
    let client_id = register(
        &server,
        json!({"client_name": "Agent", "redirect_uris": [LOOPBACK]}),
    )
    .await
    .json::<Value>()["client_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let base = server.base_url().trim_end_matches('/').to_owned();

    // The consent page shows the client, what it asks for and where it goes.
    let response = alice
        .get(&authorize_path(
            &client_id,
            LOOPBACK,
            "read:user",
            Some(&mcp_resource(&server)),
        ))
        .await;
    let consent = response.location().unwrap().to_owned();
    alice
        .get_page(&consent)
        .await
        .assert_text("#consent-client strong", "Agent")
        .assert_text("#consent-redirect code", "127.0.0.1:8123");

    // A token bound to /mcp connects.
    let bound = access_token(
        &server,
        &alice,
        &client_id,
        LOOPBACK,
        "read:user",
        &mcp_resource(&server),
    )
    .await;
    let mcp = cove_test::McpClient::connect(&mcp_url(&server), Some(&bound)).await;
    let who = mcp.call("whoami", json!({})).await.unwrap();
    assert!(who.to_string().contains("alice"), "{who}");
    mcp.close().await;

    // A token issued for the instance itself (another resource) is refused at /mcp: 401 invalid_token.
    let elsewhere = access_token(&server, &alice, &client_id, LOOPBACK, "read:user", &base).await;
    let response = raw(
        &mcp_url(&server),
        &elsewhere,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
    )
    .await;
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    assert!(challenge.contains("error=\"invalid_token\""), "{challenge}");
    assert!(challenge.contains("resource_metadata="), "{challenge}");
    // And the other way round at the services every other interface uses.
    assert!(
        cove_core::tokens::authenticate_token(server.services(), &elsewhere)
            .await
            .is_ok()
    );
    assert!(
        cove_core::tokens::authenticate_token(server.services(), &bound)
            .await
            .is_err()
    );

    // A resource of another server cannot even be asked for.
    let response = alice
        .get(&authorize_path(
            &client_id,
            LOOPBACK,
            "read:user",
            Some("https://other.example/mcp"),
        ))
        .await;
    response.assert_status(303);
    let back = response.location().unwrap();
    assert_eq!(param(back, "error").as_deref(), Some("invalid_target"));
    server.shutdown().await;
}

#[tokio::test]
async fn a_call_beyond_the_scope_answers_403_and_the_step_up_authorizes_more() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let alice = browser(&server, "alice").await;
    let client_id = register(
        &server,
        json!({"client_name": "Agent", "redirect_uris": [LOOPBACK]}),
    )
    .await
    .json::<Value>()["client_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let resource = mcp_resource(&server);
    let url = format!("{}?toolsets=repositories", mcp_url(&server));
    let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
        "name": "create_repository", "arguments": {"name": "demo"}}});

    let narrow = access_token(&server, &alice, &client_id, LOOPBACK, "read:user", &resource).await;
    let session = open_session(&url, &narrow).await;
    let response = raw(&url, &narrow, Some(&session), &call).await;
    assert_eq!(response.status(), 403);
    let challenge = response.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        challenge.starts_with("Bearer error=\"insufficient_scope\""),
        "{challenge}"
    );
    let scope = challenge
        .split("scope=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap();
    let mut asked: Vec<&str> = scope.split(' ').collect();
    asked.sort_unstable();
    assert_eq!(asked, ["read:user", "write:repository"], "{challenge}");
    assert!(
        challenge.contains(&format!(
            "resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
            server.base_url().trim_end_matches('/')
        )),
        "{challenge}"
    );
    // Reading still works with the narrow token, on the same session.
    let ping = json!({"jsonrpc": "2.0", "id": 8, "method": "ping"});
    assert_eq!(raw(&url, &narrow, Some(&session), &ping).await.status(), 200);

    // The client asks the user again, now for the scopes of the challenge.
    let scope = "read:user write:repository";
    let wide = access_token(&server, &alice, &client_id, LOOPBACK, scope, &resource).await;
    let session = open_session(&url, &wide).await;
    let response = raw(&url, &wide, Some(&session), &call).await;
    assert_eq!(response.status(), 200);
    let text = response.text().await.unwrap();
    assert!(text.contains("demo"), "{text}");
    assert!(!text.contains("\"isError\":true"), "{text}");
    server.shutdown().await;
}

// ---- Client ID metadata documents ------------------------------------------------------------------

#[derive(Default)]
struct Web {
    documents: HashMap<String, String>,
    fetches: AtomicUsize,
}

impl ClientMetadataFetcher for Web {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedDocument, FetchFailure>> + Send + 'a>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        let found = self.documents.get(url).cloned();
        Box::pin(async move {
            found
                .map(|body| FetchedDocument {
                    body: body.into_bytes(),
                    max_age: None,
                })
                .ok_or(FetchFailure("not found"))
        })
    }
}

#[tokio::test]
async fn a_client_with_a_metadata_document_connects_without_registering() {
    let web = Arc::new(Web {
        documents: HashMap::from([(
            DOCUMENT.to_owned(),
            json!({
                "client_id": DOCUMENT,
                "client_name": "Hosted Agent",
                "redirect_uris": ["https://client.example/callback"],
                "token_endpoint_auth_method": "none",
            })
            .to_string(),
        )]),
        ..Default::default()
    });
    let server = TestServer::builder()
        .client_metadata_fetcher(web.clone())
        .start()
        .await;
    user(server.services(), "alice").await;
    let alice = browser(&server, "alice").await;
    let redirect = "https://client.example/callback";

    let response = alice
        .get(&authorize_path(
            DOCUMENT,
            redirect,
            "read:user",
            Some(&mcp_resource(&server)),
        ))
        .await;
    response.assert_status(303);
    let consent = response.location().unwrap().to_owned();
    alice
        .get_page(&consent)
        .await
        .assert_text("#consent-client strong", "Hosted Agent (client.example)")
        .assert_text("#consent-redirect code", "client.example");
    let token = access_token(
        &server,
        &alice,
        DOCUMENT,
        redirect,
        "read:user",
        &mcp_resource(&server),
    )
    .await;
    assert_eq!(
        web.fetches.load(Ordering::SeqCst),
        1,
        "the second request used the cache"
    );
    let mcp = cove_test::McpClient::connect(&mcp_url(&server), Some(&token)).await;
    assert!(
        mcp.call("whoami", json!({}))
            .await
            .unwrap()
            .to_string()
            .contains("alice")
    );
    mcp.close().await;

    // The redirect URI must be one of the document's, whatever else is claimed.
    let response = alice
        .get(&authorize_path(
            DOCUMENT,
            "https://evil.example/cb",
            "read:user",
            None,
        ))
        .await;
    response.assert_status(400);
    assert_eq!(response.location(), None);
    // A URL whose document is not there is an unknown client.
    let response = alice
        .get(&authorize_path(
            "https://client.example/missing.json",
            redirect,
            "read:user",
            None,
        ))
        .await;
    response.assert_status(400);
    server.shutdown().await;
}

/// A local server that counts connections: it stands for a service inside the network the server must
/// never be made to call.
async fn internal_service() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });
    (port, hits)
}

#[tokio::test]
async fn a_metadata_url_cannot_aim_the_server_at_internal_addresses() {
    // The server's own fetcher (no replacement).
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let alice = browser(&server, "alice").await;
    let (port, hits) = internal_service().await;
    for url in [
        format!("https://127.0.0.1:{port}/client.json"),
        format!("https://localhost:{port}/client.json"),
        format!("https://[::1]:{port}/client.json"),
        format!("https://[::ffff:127.0.0.1]:{port}/client.json"),
        "https://10.0.0.5/client.json".to_owned(),
        "https://192.168.1.1/client.json".to_owned(),
        "https://169.254.169.254/latest/meta-data/client.json".to_owned(),
        "https://[fd00::1]/client.json".to_owned(),
        // Not https at all.
        format!("http://127.0.0.1:{port}/client.json"),
    ] {
        let response = alice
            .get(&authorize_path(
                &url,
                "https://client.example/cb",
                "read:user",
                None,
            ))
            .await;
        response.assert_status(400);
        assert_eq!(response.location(), None, "{url}");
        response.page().assert_exists("#authorize-error");
    }
    // The token endpoint takes such a client_id as an unknown client too.
    let response = TestClient::new(server.base_url())
        .post_form(
            "/login/oauth/access_token",
            &[
                ("grant_type", "authorization_code"),
                ("client_id", &format!("https://127.0.0.1:{port}/client.json")),
                ("code", "x"),
                ("code_verifier", VERIFIER),
            ],
        )
        .await;
    assert!(matches!(response.status(), 400 | 401));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "nothing connected to the internal service"
    );
    server.shutdown().await;
}
