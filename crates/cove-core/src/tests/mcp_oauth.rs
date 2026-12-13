//! MCP authorization (E03.15) at the level of the services: resource indicators and audience-bound tokens,
//! dynamic client registration and client ID metadata documents.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};

use super::repos::{Fixture, user};
use crate::instance::{self, UpdateInstanceSettings};
use crate::oauth::{
    self, ApplicationOwner, ApplicationQuery, AuthorizeFailure, AuthorizeRequest, ClientCredentials,
    ClientMetadataFetcher, DecisionOutcome, FetchFailure, FetchedDocument, IssuedTokens, RegisterClient,
    TokenRequest,
};
use crate::tokens;
use crate::{PageRequest, UserId};

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const REDIRECT: &str = "https://client.example/cb";
const LOOPBACK: &str = "http://127.0.0.1:8123/callback";
const DOCUMENT_URL: &str = "https://client.example/oauth/metadata.json";

fn challenge() -> String {
    Base64UrlUnpadded::encode_string(&Sha256::digest(VERIFIER.as_bytes()))
}

/// The documents "on the internet" and how often they were fetched.
#[derive(Default)]
struct Web {
    documents: Mutex<HashMap<String, Result<FetchedDocument, FetchFailure>>>,
    fetches: AtomicUsize,
}

impl Web {
    fn put(&self, url: &str, body: &str, max_age: Option<Duration>) {
        self.documents.lock().unwrap().insert(
            url.to_owned(),
            Ok(FetchedDocument {
                body: body.as_bytes().to_vec(),
                max_age,
            }),
        );
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

impl ClientMetadataFetcher for Web {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<FetchedDocument, FetchFailure>> + Send + 'a>>
    {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        let found = self.documents.lock().unwrap().get(url).cloned();
        Box::pin(async move { found.unwrap_or(Err(FetchFailure("not found"))) })
    }
}

fn document(redirect: &str, name: &str) -> String {
    format!(r#"{{"client_id":"{DOCUMENT_URL}","client_name":"{name}","redirect_uris":["{redirect}"]}}"#)
}

fn request(client_id: &str, redirect: &str, resource: Option<&str>) -> AuthorizeRequest {
    AuthorizeRequest {
        client_id: client_id.to_owned(),
        redirect_uri: Some(redirect.to_owned()),
        response_type: Some("code".to_owned()),
        scope: Some("read:user read:repository".to_owned()),
        state: Some("s".to_owned()),
        code_challenge: Some(challenge()),
        code_challenge_method: Some("S256".to_owned()),
        resource: resource.map(str::to_owned),
        ..Default::default()
    }
}

async fn approve(f: &Fixture, who: UserId, request: AuthorizeRequest) -> Result<String, AuthorizeFailure> {
    let actor = user(who, false);
    let id = oauth::begin_authorization(f.ctx(), &actor, request).await?;
    match oauth::decide_authorization(f.ctx(), &actor, &id, true)
        .await
        .unwrap()
        .outcome
    {
        DecisionOutcome::Approved(code) => Ok(code.expose().to_owned()),
        DecisionOutcome::Denied => panic!("approved"),
    }
}

fn exchange(client_id: &str, code: &str, redirect: &str, resource: Option<&str>) -> TokenRequest {
    TokenRequest {
        client: ClientCredentials {
            client_id: Some(client_id.to_owned()),
            client_secret: None,
        },
        grant_type: "authorization_code".to_owned(),
        code: Some(code.to_owned()),
        redirect_uri: Some(redirect.to_owned()),
        code_verifier: Some(VERIFIER.to_owned()),
        resource: resource.map(str::to_owned),
        ..Default::default()
    }
}

fn refresh_request(client_id: &str, refresh: &str, resource: Option<&str>) -> TokenRequest {
    TokenRequest {
        client: ClientCredentials {
            client_id: Some(client_id.to_owned()),
            client_secret: None,
        },
        grant_type: "refresh_token".to_owned(),
        refresh_token: Some(refresh.to_owned()),
        resource: resource.map(str::to_owned),
        ..Default::default()
    }
}

async fn register_loopback(f: &Fixture) -> String {
    oauth::register_client(
        f.ctx(),
        RegisterClient {
            redirect_uris: vec![LOOPBACK.to_owned()],
            client_name: Some("Inspector".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .client_id
}

async fn flow(f: &Fixture, client_id: &str, redirect: &str, resource: Option<&str>) -> IssuedTokens {
    let code = approve(f, f.alice, request(client_id, redirect, resource))
        .await
        .unwrap();
    oauth::issue_tokens(f.ctx(), exchange(client_id, &code, redirect, resource))
        .await
        .unwrap()
}

async fn serves(f: &Fixture, issued: &IssuedTokens) -> (bool, bool) {
    let value = issued.access_token.expose();
    let mcp = oauth::mcp_resource(&f.ctx().base_url());
    (
        tokens::authenticate_token_for(f.ctx(), value, &mcp).await.is_ok(),
        tokens::authenticate_token(f.ctx(), value).await.is_ok(),
    )
}

// ---- Resource indicators ------------------------------------------------------------------------------

#[tokio::test]
async fn a_token_for_the_mcp_resource_is_refused_elsewhere() {
    let f = Fixture::new().await;
    let client = register_loopback(&f).await;
    let mcp = oauth::mcp_resource(&f.ctx().base_url());
    let base = f.ctx().base_url();

    // Bound to the MCP endpoint (named in the authorization request and again at the token endpoint).
    let bound = flow(&f, &client, LOOPBACK, Some(&mcp)).await;
    assert_eq!(
        serves(&f, &bound).await,
        (true, false),
        "only the MCP endpoint takes it"
    );
    // Bound to the instance: the other way round.
    let instance = flow(&f, &client, LOOPBACK, Some(&base)).await;
    assert_eq!(serves(&f, &instance).await, (false, true));
    // No resource named: unbound, accepted everywhere (clients that know no resource indicators).
    let open = flow(&f, &client, LOOPBACK, None).await;
    assert_eq!(serves(&f, &open).await, (true, true));
}

#[tokio::test]
async fn the_audience_follows_the_grant_through_refreshes_and_cannot_be_changed() {
    let f = Fixture::new().await;
    let client = register_loopback(&f).await;
    let mcp = oauth::mcp_resource(&f.ctx().base_url());
    let issued = flow(&f, &client, LOOPBACK, Some(&mcp)).await;

    // A refresh without `resource` keeps the audience.
    let refreshed = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&client, issued.refresh_token.expose(), None),
    )
    .await
    .unwrap();
    assert_eq!(serves(&f, &refreshed).await, (true, false));
    // A refresh cannot move the grant to another resource.
    let moved = oauth::issue_tokens(
        f.ctx(),
        refresh_request(
            &client,
            refreshed.refresh_token.expose(),
            Some(&f.ctx().base_url()),
        ),
    )
    .await;
    assert_eq!(moved.unwrap_err().code, "invalid_target");
    // Naming the same resource is fine.
    let again = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&client, refreshed.refresh_token.expose(), Some(&mcp)),
    )
    .await
    .unwrap();
    assert_eq!(serves(&f, &again).await, (true, false));
}

#[tokio::test]
async fn the_token_request_cannot_name_another_resource_than_the_authorization() {
    let f = Fixture::new().await;
    let client = register_loopback(&f).await;
    let mcp = oauth::mcp_resource(&f.ctx().base_url());
    let base = f.ctx().base_url();
    let code = approve(&f, f.alice, request(&client, LOOPBACK, Some(&mcp)))
        .await
        .unwrap();
    let error = oauth::issue_tokens(f.ctx(), exchange(&client, &code, LOOPBACK, Some(&base)))
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalid_target");
    // The code is burnt.
    let error = oauth::issue_tokens(f.ctx(), exchange(&client, &code, LOOPBACK, Some(&mcp)))
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalid_grant");

    // A resource only at the token endpoint binds the token there.
    let code = approve(&f, f.alice, request(&client, LOOPBACK, None))
        .await
        .unwrap();
    let issued = oauth::issue_tokens(f.ctx(), exchange(&client, &code, LOOPBACK, Some(&mcp)))
        .await
        .unwrap();
    assert_eq!(serves(&f, &issued).await, (true, false));
    // A resource that is not of this instance is refused outright.
    let code = approve(&f, f.alice, request(&client, LOOPBACK, None))
        .await
        .unwrap();
    let error = oauth::issue_tokens(
        f.ctx(),
        exchange(&client, &code, LOOPBACK, Some("https://other.example/mcp")),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_target");
}

// ---- Dynamic client registration ----------------------------------------------------------------------

fn registration(uris: &[&str]) -> RegisterClient {
    RegisterClient {
        redirect_uris: uris.iter().map(|uri| (*uri).to_owned()).collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_registered_client_runs_the_whole_flow_and_is_listed_nowhere() {
    let f = Fixture::new().await;
    let registered = oauth::register_client(
        f.ctx(),
        RegisterClient {
            client_name: Some("MCP Inspector".to_owned()),
            token_endpoint_auth_method: Some("none".to_owned()),
            grant_types: Some(vec!["authorization_code".to_owned(), "refresh_token".to_owned()]),
            response_types: Some(vec!["code".to_owned()]),
            ..registration(&[LOOPBACK, "https://client.example/cb"])
        },
    )
    .await
    .unwrap();
    assert!(registered.client_id.starts_with("cove_app_"));
    assert_eq!(registered.client_name, "MCP Inspector");
    assert_eq!(
        registered.client_id_issued_at,
        crate::tests::T0.as_unix_millis() / 1000
    );
    // The loopback port may differ (RFC 8252); the other URI is exact.
    let issued = flow(&f, &registered.client_id, "http://127.0.0.1:60001/callback", None).await;
    assert_eq!(serves(&f, &issued).await, (true, true));
    // Neither the administrators' list of the instance's applications nor the name check sees it.
    let admin = user(f.admin, true);
    let page = oauth::list_applications(
        f.ctx(),
        &admin,
        ApplicationQuery {
            owner: Some(ApplicationOwner::Instance),
        },
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(page.items.is_empty());
    oauth::create_application(
        f.ctx(),
        &admin,
        oauth::CreateApplication {
            name: "MCP Inspector".to_owned(),
            owner: Some(ApplicationOwner::Instance),
            redirect_uris: vec![REDIRECT.to_owned()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // The user sees the grant (to revoke it) under the client's name.
    let grants = oauth::list_grants(
        f.ctx(),
        &user(f.alice, false),
        oauth::GrantQuery::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(grants.items[0].application.name, "MCP Inspector");
}

#[tokio::test]
async fn registration_refuses_what_a_public_client_may_not_have() {
    let f = Fixture::new().await;
    let error =
        |input: RegisterClient| async { oauth::register_client(f.ctx(), input).await.unwrap_err().code };
    for bad in [
        &[][..],
        &["http://client.example/cb"],
        &["javascript:alert(1)"],
        &["cursor://anysphere.cursor-mcp/oauth/callback"],
        &["https://client.example/cb#frag"],
        &["/relative"],
    ] {
        assert_eq!(error(registration(bad)).await, "invalid_redirect_uri", "{bad:?}");
    }
    let many: Vec<String> = (0..11).map(|i| format!("https://client.example/{i}")).collect();
    let many_refs: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(error(registration(&many_refs)).await, "invalid_redirect_uri");
    for bad in [
        RegisterClient {
            token_endpoint_auth_method: Some("client_secret_basic".to_owned()),
            ..registration(&[REDIRECT])
        },
        RegisterClient {
            grant_types: Some(vec!["password".to_owned()]),
            ..registration(&[REDIRECT])
        },
        RegisterClient {
            response_types: Some(vec!["token".to_owned()]),
            ..registration(&[REDIRECT])
        },
        RegisterClient {
            client_name: Some("x".repeat(101)),
            ..registration(&[REDIRECT])
        },
        RegisterClient {
            client_name: Some("bad\nname".to_owned()),
            ..registration(&[REDIRECT])
        },
    ] {
        assert_eq!(error(bad).await, "invalid_client_metadata");
    }
    // An unnamed client gets a placeholder.
    let unnamed = oauth::register_client(f.ctx(), registration(&[REDIRECT]))
        .await
        .unwrap();
    assert_eq!(unnamed.client_name, "Unnamed client");
}

#[tokio::test]
async fn registration_can_be_switched_off_and_is_rate_limited() {
    let f = Fixture::new().await;
    assert!(oauth::registration_enabled(f.ctx()));
    let admin = user(f.admin, true);
    let off = UpdateInstanceSettings {
        oauth_dynamic_registration: Some(false),
        ..Default::default()
    };
    instance::update_instance_settings(f.ctx(), &admin, off)
        .await
        .unwrap();
    assert!(!oauth::registration_enabled(f.ctx()));
    assert_eq!(
        oauth::register_client(f.ctx(), registration(&[REDIRECT]))
            .await
            .unwrap_err()
            .code,
        "access_denied"
    );
    let metadata = oauth::authorization_server_metadata_for(f.ctx());
    assert!(metadata.get("registration_endpoint").is_none());
    let on = UpdateInstanceSettings {
        oauth_dynamic_registration: Some(true),
        ..Default::default()
    };
    instance::update_instance_settings(f.ctx(), &admin, on)
        .await
        .unwrap();
    let metadata = oauth::authorization_server_metadata_for(f.ctx());
    assert_eq!(
        metadata["registration_endpoint"],
        format!("{}/login/oauth/register", f.ctx().base_url())
    );
    assert!(metadata.get("client_id_metadata_document_supported").is_none());

    // One address: ten per hour; another address is not affected.
    let from = |ip: &str| RegisterClient {
        source: Some(ip.parse().unwrap()),
        ..registration(&[REDIRECT])
    };
    for _ in 0..10 {
        oauth::register_client(f.ctx(), from("192.0.2.7")).await.unwrap();
    }
    assert_eq!(
        oauth::register_client(f.ctx(), from("192.0.2.7"))
            .await
            .unwrap_err()
            .code,
        "temporarily_unavailable"
    );
    oauth::register_client(f.ctx(), from("192.0.2.8")).await.unwrap();
    // The window passes.
    f.t.clock.advance(Duration::from_secs(3601));
    oauth::register_client(f.ctx(), from("192.0.2.7")).await.unwrap();
}

#[tokio::test]
async fn unused_clients_expire_with_their_grants_and_used_ones_stay() {
    let f = Fixture::new().await;
    let idle = register_loopback(&f).await;
    let used = register_loopback(&f).await;
    let idle_tokens = flow(&f, &idle, LOOPBACK, None).await;
    let used_tokens = flow(&f, &used, LOOPBACK, None).await;
    assert!(serves(&f, &idle_tokens).await.0);

    f.t.clock.advance(Duration::from_secs(20 * 86_400));
    // Used again on day 20: stays.
    let refreshed = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&used, used_tokens.refresh_token.expose(), None),
    )
    .await
    .unwrap();
    f.t.clock.advance(Duration::from_secs(11 * 86_400));
    assert_eq!(
        oauth::purge_unused_clients(f.ctx()).await.unwrap(),
        1,
        "day 31: the idle one"
    );
    // The idle client, its grant and its token are gone; the used one still works.
    assert_eq!(
        oauth::issue_tokens(
            f.ctx(),
            refresh_request(&idle, idle_tokens.refresh_token.expose(), None)
        )
        .await
        .unwrap_err()
        .code,
        "invalid_client"
    );
    assert!(
        oauth::issue_tokens(
            f.ctx(),
            refresh_request(&used, refreshed.refresh_token.expose(), None)
        )
        .await
        .is_ok()
    );
    assert_eq!(oauth::purge_unused_clients(f.ctx()).await.unwrap(), 0);
}

// ---- Client ID metadata documents -----------------------------------------------------------------------

async fn with_web() -> (Fixture, Arc<Web>) {
    let web = Arc::new(Web::default());
    web.put(DOCUMENT_URL, &document(REDIRECT, "Claude"), None);
    (Fixture::with_fetcher(web.clone()).await, web)
}

#[tokio::test]
async fn a_client_id_that_is_a_url_is_fetched_validated_and_cached() {
    let (f, web) = with_web().await;
    assert!(oauth::metadata_documents_supported(f.ctx()));
    assert_eq!(
        oauth::authorization_server_metadata_for(f.ctx())["client_id_metadata_document_supported"],
        true
    );
    let issued = flow(&f, DOCUMENT_URL, REDIRECT, None).await;
    assert!(serves(&f, &issued).await.0);
    assert_eq!(web.fetches(), 1);
    // The consent page names the client and where its document is.
    let alice = user(f.alice, false);
    let id = oauth::begin_authorization(f.ctx(), &alice, request(DOCUMENT_URL, REDIRECT, None))
        .await
        .unwrap();
    let pending = oauth::pending_authorization(f.ctx(), &alice, &id).await.unwrap();
    assert_eq!(pending.application_name, "Claude (client.example)");
    assert_eq!(pending.redirect_host, "client.example");
    assert_eq!(web.fetches(), 1, "cached for an hour");

    // After the cache time the document is fetched again and a changed redirect URI applies.
    web.put(
        DOCUMENT_URL,
        &document("https://client.example/new", "Claude 2"),
        None,
    );
    f.t.clock.advance(Duration::from_secs(3601));
    assert_eq!(
        match oauth::begin_authorization(f.ctx(), &alice, request(DOCUMENT_URL, REDIRECT, None)).await {
            Err(AuthorizeFailure::Invalid(error)) => error.code,
            other => panic!("{other:?}"),
        },
        "invalid_request",
        "the old redirect URI is not registered any more"
    );
    assert_eq!(web.fetches(), 2);
    let id = oauth::begin_authorization(
        f.ctx(),
        &alice,
        request(DOCUMENT_URL, "https://client.example/new", None),
    )
    .await
    .unwrap();
    assert_eq!(
        oauth::pending_authorization(f.ctx(), &alice, &id)
            .await
            .unwrap()
            .application_name,
        "Claude 2 (client.example)"
    );
}

#[tokio::test]
async fn an_unfit_document_makes_an_unknown_client() {
    let (f, web) = with_web().await;
    let alice = user(f.alice, false);
    let attempt = |client_id: &'static str| {
        let f = &f;
        let alice = alice.clone();
        async move {
            match oauth::begin_authorization(f.ctx(), &alice, request(client_id, REDIRECT, None)).await {
                Err(AuthorizeFailure::Invalid(error)) => error.code,
                other => panic!("{other:?}"),
            }
        }
    };
    // Not found, wrong client_id inside, secret inside, bad redirect URIs, not JSON.
    web.put(
        "https://client.example/other.json",
        &document(REDIRECT, "x"),
        None,
    );
    web.put(
        "https://client.example/secret.json",
        r#"{"client_id":"https://client.example/secret.json","client_secret":"s","redirect_uris":["https://client.example/cb"]}"#,
        None,
    );
    web.put(
        "https://client.example/http.json",
        r#"{"client_id":"https://client.example/http.json","redirect_uris":["http://client.example/cb"]}"#,
        None,
    );
    web.put("https://client.example/junk.json", "<html>", None);
    web.put(
        "https://client.example/huge.json",
        &format!(
            r#"{{"client_id":"https://client.example/huge.json","redirect_uris":["https://client.example/cb"],"x":"{}"}}"#,
            "a".repeat(20_000)
        ),
        None,
    );
    for url in [
        "https://client.example/missing.json",
        "https://client.example/other.json",
        "https://client.example/secret.json",
        "https://client.example/http.json",
        "https://client.example/junk.json",
        "https://client.example/huge.json",
        // Not an acceptable URL: never even fetched.
        "https://client.example/",
        "https://client.example/a/../b.json",
        "https://client.example/a#f",
    ] {
        assert_eq!(attempt(url).await, "invalid_client", "{url}");
    }
    let fetched = web.fetches();
    assert!(web.fetches() >= 6 && fetched <= 7, "{fetched}");
    // A failing fetch fails closed even for a client known before.
    let issued_before = flow(&f, DOCUMENT_URL, REDIRECT, None).await;
    assert!(serves(&f, &issued_before).await.0);
    web.documents.lock().unwrap().remove(DOCUMENT_URL);
    f.t.clock.advance(Duration::from_secs(3601));
    assert_eq!(attempt(DOCUMENT_URL).await, "invalid_client");
}

#[tokio::test]
async fn without_a_fetcher_a_url_is_an_unknown_client() {
    let f = Fixture::new().await;
    assert!(!oauth::metadata_documents_supported(f.ctx()));
    let result = oauth::begin_authorization(
        f.ctx(),
        &user(f.alice, false),
        request(DOCUMENT_URL, REDIRECT, None),
    )
    .await;
    match result {
        Err(AuthorizeFailure::Invalid(error)) => assert_eq!(error.code, "invalid_client"),
        other => panic!("{other:?}"),
    }
}
