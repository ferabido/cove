//! E03.16: the sign-in, sign-out and consent pages through a real server of the harness, as a browser
//! without JavaScript uses them: plain form posts with the CSRF token of the page.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::get;
use cove_auth_web::{
    AuthWeb, AuthWebConfig, BoxFuture, ConsentHandler, ConsentOutcome, ConsentRequest, SignedInUser, Viewer,
};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Ctx, Error, sessions};
use cove_test::{Page, TestClient, TestResponse, TestServer, csrf};

const PASSWORD: &str = "Tr0ub4dor&3";
const SESSION: &str = "__Host-cove_session";
const SEED: &str = "__Host-cove_csrf";

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

/// The `Set-Cookie` header for the cookie `name`, if the response sets one.
fn set_cookie<'a>(response: &'a TestResponse, name: &str) -> Option<&'a str> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
}

/// The value a `Set-Cookie` header sets.
fn cookie_value(set: &str) -> String {
    set.split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned()
}

async fn sign_in(client: &TestClient, login: &str, password: &str) -> TestResponse {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", password)],
        )
        .await
}

fn no_scripts(page: &Page) {
    // The styled pages carry the web UI's import map and module script; no other inline script.
    page.assert_missing("script:not([src]):not([type=importmap])");
    for handler in ["onclick=", "onsubmit=", "onload=", "javascript:"] {
        assert!(!page.source().contains(handler), "no inline script: {handler}");
    }
}

#[tokio::test]
async fn sign_in_and_sign_out_work_with_plain_forms() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let client = server.client();

    let first = client.get("/user/login").await;
    first.assert_status(200);
    let seed = set_cookie(&first, SEED).expect("a CSRF seed cookie for visitors");
    assert!(seed.contains("Secure") && seed.contains("HttpOnly") && seed.contains("SameSite=Lax"));
    assert!(
        first
            .header("content-security-policy")
            .unwrap()
            .contains("default-src 'none'")
    );
    let page = first.page();
    no_scripts(&page);
    page.assert_exists("form#sign-in[method=post][action='/user/login']")
        .assert_exists("input[name=login]")
        .assert_exists("input[type=password][name=password]")
        .assert_exists("input[type=hidden][name=_csrf]")
        .assert_text("h1", "Sign in");

    // A wrong password: the form again, with an error and the login kept.
    let wrong = sign_in(&client, "alice", "nope").await;
    wrong.assert_status(401);
    let page = wrong.page();
    page.assert_exists("#sign-in-error");
    assert_eq!(page.attr("input[name=login]", "value").as_deref(), Some("alice"));
    assert!(set_cookie(&wrong, SESSION).is_none());

    // The right one: a session cookie and back to the start.
    let ok = sign_in(&client, "Alice", PASSWORD).await;
    ok.assert_status(303);
    assert_eq!(ok.location(), Some("/"));
    let cookie = set_cookie(&ok, SESSION).expect("a session cookie");
    for attribute in ["Path=/", "HttpOnly", "SameSite=Lax", "Secure"] {
        assert!(cookie.contains(attribute), "{cookie} lacks {attribute}");
    }
    assert!(
        !cookie.contains("Domain"),
        "__Host- cookies have no Domain: {cookie}"
    );
    let value = cookie_value(cookie);
    let active = sessions::authenticate_session(server.services(), &value)
        .await
        .unwrap();
    assert!(active.actor.user_id().is_some());

    // Signed in: the page offers to sign out.
    let page = client.get_page("/user/login").await;
    page.assert_exists("#signed-in").assert_exists("form#sign-out");
    no_scripts(&page);

    let out = client.submit_form("/user/login", "/user/logout", &[]).await;
    out.assert_status(303);
    assert_eq!(out.location(), Some("/user/login"));
    assert!(set_cookie(&out, SESSION).unwrap().contains("Max-Age=0"));
    assert_eq!(
        sessions::authenticate_session(server.services(), &value).await,
        Err(Error::Unauthenticated)
    );
    client.get_page("/user/login").await.assert_exists("form#sign-in");
    server.shutdown().await;
}

#[tokio::test]
async fn sign_in_returns_to_a_local_path_only() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let client = server.client();
    let page = client
        .get_page("/user/login?redirect_to=%2Falice%2Frepo%3Ftab%3D1")
        .await;
    assert_eq!(
        page.attr("input[name=redirect_to]", "value").as_deref(),
        Some("/alice/repo?tab=1")
    );
    let token = csrf::token(&page).unwrap();
    let ok = client
        .post_form_csrf(
            "/user/login",
            &token,
            &[
                ("login", "alice"),
                ("password", PASSWORD),
                ("redirect_to", "/alice/repo?tab=1"),
            ],
        )
        .await;
    assert_eq!(ok.location(), Some("/alice/repo?tab=1"));

    let other = server.client();
    let ok = other
        .submit_form(
            "/user/login",
            "/user/login",
            &[
                ("login", "alice"),
                ("password", PASSWORD),
                ("redirect_to", "//evil.example/"),
            ],
        )
        .await;
    assert_eq!(ok.location(), Some("/"));
    server.shutdown().await;
}

#[tokio::test]
async fn the_session_value_changes_on_sign_in_and_a_planted_one_is_ended() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    user(server.services(), "mallory").await;

    // Mallory signs in and plants her session value in Alice's browser.
    let mallory = server.client();
    let planted = cookie_value(set_cookie(&sign_in(&mallory, "mallory", PASSWORD).await, SESSION).unwrap());

    // Alice's browser, driven by hand so the cookies are exactly what we send.
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let page = http
        .get(server.url("/user/login"))
        .header("cookie", format!("{SESSION}={planted}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // The planted session is Mallory's: the page offers to sign out, with a token bound to it.
    let token = csrf::token(&Page::parse(&page)).unwrap();
    let response = http
        .post(server.url("/user/login"))
        .header("cookie", format!("{SESSION}={planted}"))
        .form(&[
            ("login", "alice"),
            ("password", PASSWORD),
            ("_csrf", token.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    let set = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .find(|v| v.starts_with(&format!("{SESSION}=")))
        .unwrap();
    let alice_value = cookie_value(&set);
    assert_ne!(alice_value, planted, "the session value changes on sign-in");
    assert_eq!(
        sessions::authenticate_session(server.services(), &planted).await,
        Err(Error::Unauthenticated),
        "the planted session is ended"
    );
    let alice = sessions::authenticate_session(server.services(), &alice_value)
        .await
        .unwrap();
    let alice_id = users::get_user(server.services(), &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap()
        .id;
    assert_eq!(alice.actor.user_id(), Some(alice_id));

    // Signing in again in the same browser rotates the value once more.
    let client = server.client();
    let first = cookie_value(set_cookie(&sign_in(&client, "alice", PASSWORD).await, SESSION).unwrap());
    let second = cookie_value(set_cookie(&sign_in(&client, "alice", PASSWORD).await, SESSION).unwrap());
    assert_ne!(first, second);
    assert!(
        sessions::authenticate_session(server.services(), &first)
            .await
            .is_err()
    );
    server.shutdown().await;
}

#[tokio::test]
async fn unsafe_requests_without_the_right_csrf_token_are_refused() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let client = server.client();
    let fields = [("login", "alice"), ("password", PASSWORD)];

    // No token at all, also on a first visit without cookies.
    let response = client.post_form("/user/login", &fields).await;
    response.assert_status(403);
    response.page().assert_exists("#csrf-error");
    assert!(set_cookie(&response, SESSION).is_none());
    // A wrong token.
    client.csrf_token("/user/login").await;
    client
        .post_form_csrf(
            "/user/login",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            &fields,
        )
        .await
        .assert_status(403);
    // Another browser's token.
    let other = server.client().csrf_token("/user/login").await;
    client
        .post_form_csrf("/user/login", &other, &fields)
        .await
        .assert_status(403);
    // A request a browser marks as cross-site, even with the right token.
    let token = client.csrf_token("/user/login").await;
    let request = client
        .reqwest()
        .post(client.url("/user/login"))
        .header("sec-fetch-site", "cross-site")
        .form(&[
            ("login", "alice"),
            ("password", PASSWORD),
            ("_csrf", token.as_str()),
        ]);
    client.send(request).await.assert_status(403);
    // The token in the header alone is enough (scripts).
    let request = client
        .reqwest()
        .post(client.url("/user/login"))
        .header(csrf::HEADER, token.as_str())
        .form(&fields);
    client.send(request).await.assert_status(303);

    // Signed in: sign-out without the token is refused and the session lives on.
    let response = client.post_form("/user/logout", &[]).await;
    response.assert_status(403);
    client.get_page("/user/login").await.assert_exists("#signed-in");
    // The token from before the sign-in no longer works: it was bound to the seed.
    client
        .post_form_csrf("/user/logout", &token, &[])
        .await
        .assert_status(403);
    client.get_page("/user/login").await.assert_exists("#signed-in");
    server.shutdown().await;
}

#[tokio::test]
async fn failed_sign_ins_are_throttled() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let client = server.client();
    for _ in 0..sessions::throttle::ACCOUNT_FREE + 1 {
        sign_in(&client, "alice", "wrong").await.assert_status(401);
    }
    let blocked = sign_in(&client, "alice", PASSWORD).await;
    blocked.assert_status(429);
    assert!(blocked.header("retry-after").is_some());
    blocked.page().assert_exists("#sign-in-error");
    assert!(set_cookie(&blocked, SESSION).is_none());
    server.shutdown().await;
}

#[tokio::test]
async fn an_ended_session_counts_as_signed_out_and_loses_its_cookie() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let client = server.client();
    sign_in(&client, "alice", PASSWORD).await.assert_status(303);
    client.get_page("/user/login").await.assert_exists("#signed-in");

    sessions::revoke_sessions(server.services(), &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    let response = client.get("/user/login").await;
    response.assert_status(200);
    response.page().assert_exists("form#sign-in");
    assert!(set_cookie(&response, SESSION).unwrap().contains("Max-Age=0"));
    server.shutdown().await;
}

#[tokio::test]
async fn the_pages_speak_german() {
    let server = TestServer::start().await;
    let client = server.client();
    let request = client
        .reqwest()
        .get(client.url("/user/login"))
        .header("accept-language", "de-DE,de;q=0.9,en;q=0.5");
    let response = client.send(request).await;
    let page = response.page();
    assert_eq!(page.attr("html", "lang").as_deref(), Some("de"));
    page.assert_text("h1", "Anmelden")
        .assert_text("label[for=password]", "Passwort");
    server.shutdown().await;
}

// ---------------------------------------------------------------------------------------------------
// The consent page, with a handler standing in for OAuth (M18), and the extractors for other routes.

#[derive(Default)]
struct TestConsent {
    decisions: Mutex<Vec<(String, bool)>>,
}

impl ConsentHandler for TestConsent {
    fn pending<'a>(
        &'a self,
        _ctx: &'a Ctx,
        actor: &'a Actor,
        request: &'a str,
    ) -> BoxFuture<'a, Result<ConsentRequest, Error>> {
        Box::pin(async move {
            assert!(actor.user_id().is_some());
            match request {
                "r1" => Ok(ConsentRequest {
                    client_name: "<Agent> & Co".into(),
                    redirect_host: "agent.example".into(),
                    scopes: vec!["read:repository".into(), "write:issue".into()],
                    repositories: vec!["alice/one".into()],
                }),
                "r2" => Ok(ConsentRequest {
                    client_name: "Editor".into(),
                    redirect_host: "editor.example".into(),
                    scopes: vec!["read:user".into()],
                    repositories: vec![],
                }),
                _ => Err(Error::NotFound),
            }
        })
    }

    fn decide<'a>(
        &'a self,
        _ctx: &'a Ctx,
        _actor: &'a Actor,
        request: &'a str,
        approved: bool,
    ) -> BoxFuture<'a, Result<ConsentOutcome, Error>> {
        Box::pin(async move {
            self.decisions
                .lock()
                .unwrap()
                .push((request.to_owned(), approved));
            match (request, approved) {
                ("r1", true) => Ok(ConsentOutcome::Redirect(
                    "http://127.0.0.1:9/callback?code=abc".into(),
                )),
                ("r1" | "r2", _) => Ok(ConsentOutcome::Done { approved }),
                _ => Err(Error::NotFound),
            }
        })
    }
}

async fn whoami(viewer: Viewer) -> String {
    match viewer.user_id() {
        Some(id) => format!("user {id}"),
        None => "anonymous".to_owned(),
    }
}

async fn private(user: SignedInUser) -> String {
    format!("hello {}", user.id())
}

/// A server with the pages, the test consent handler and two routes using the extractors.
async fn consent_server(ctx: Ctx, handler: Arc<TestConsent>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let auth = AuthWeb::new(ctx, AuthWebConfig::for_base_url(&base)).with_consent(handler);
    let others = Router::new()
        .route("/whoami", get(whoami))
        .route("/private", get(private).post(private));
    let app = auth.router().merge(auth.protect(others));
    let task = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap();
    });
    (base, task)
}

#[tokio::test]
async fn the_consent_page_shows_the_request_and_passes_the_decision_on() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let handler = Arc::new(TestConsent::default());
    let (base, task) = consent_server(server.services().clone(), handler.clone()).await;
    let client = TestClient::new(&base);

    // Anonymous: to the sign-in page and back.
    let response = client.get("/user/consent?request=r1").await;
    response.assert_status(303);
    let location = response.location().unwrap().to_owned();
    assert_eq!(
        location,
        "/user/login?redirect_to=%2Fuser%2Fconsent%3Frequest%3Dr1"
    );
    let page = client.get_page(&location).await;
    let token = csrf::token(&page).unwrap();
    let back = page.attr("input[name=redirect_to]", "value").unwrap();
    let ok = client
        .post_form_csrf(
            "/user/login",
            &token,
            &[("login", "alice"), ("password", PASSWORD), ("redirect_to", &back)],
        )
        .await;
    assert_eq!(ok.location(), Some("/user/consent?request=r1"));

    let response = client.get("/user/consent?request=r1").await;
    response.assert_status(200);
    let page = response.page();
    no_scripts(&page);
    page.assert_text("#consent-client strong", "<Agent> & Co")
        .assert_count("#consent-scopes li", 2)
        .assert_text("#consent-repositories li", "alice/one")
        .assert_exists("form#consent button#approve[name=decision][value=approve]")
        .assert_exists("form#consent button#deny[name=decision][value=deny]");
    assert!(page.source().contains("&lt;Agent&gt; &amp; Co"));
    client
        .get_page("/user/consent?request=r2")
        .await
        .assert_exists("#consent-all-repositories");

    // Approve: the handler's redirect. Deny: the result page.
    let approved = client
        .submit_form(
            "/user/consent?request=r1",
            "/user/consent",
            &[("request", "r1"), ("decision", "approve")],
        )
        .await;
    approved.assert_status(303);
    assert_eq!(approved.location(), Some("http://127.0.0.1:9/callback?code=abc"));
    let denied = client
        .submit_form(
            "/user/consent?request=r2",
            "/user/consent",
            &[("request", "r2"), ("decision", "deny")],
        )
        .await;
    denied.assert_status(200);
    denied.page().assert_exists("#consent-denied");
    assert_eq!(
        *handler.decisions.lock().unwrap(),
        [("r1".to_owned(), true), ("r2".to_owned(), false)]
    );

    // Unknown requests, and a decision without the CSRF token.
    client.get("/user/consent?request=nope").await.assert_status(404);
    client.get("/user/consent").await.assert_status(404);
    client
        .post_form("/user/consent", &[("request", "r1"), ("decision", "approve")])
        .await
        .assert_status(403);
    assert_eq!(handler.decisions.lock().unwrap().len(), 2);
    task.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn the_extractors_tell_who_is_signed_in() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let (base, task) = consent_server(server.services().clone(), Arc::default()).await;
    let client = TestClient::new(&base);

    assert_eq!(client.get("/whoami").await.text(), "anonymous");
    let response = client.get("/private?x=1").await;
    response.assert_status(303);
    assert_eq!(
        response.location(),
        Some("/user/login?redirect_to=%2Fprivate%3Fx%3D1")
    );
    // Unsafe requests of anonymous visitors: the CSRF check first, then 401.
    let token = client.csrf_token("/user/login").await;
    client
        .post_form_csrf("/private", &token, &[])
        .await
        .assert_status(401);

    sign_in(&client, "alice", PASSWORD).await.assert_status(303);
    let id = users::get_user(server.services(), &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap()
        .id;
    assert_eq!(client.get("/whoami").await.text(), format!("user {id}"));
    assert_eq!(client.get("/private").await.text(), format!("hello {id}"));
    task.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn without_a_handler_the_consent_page_does_not_exist() {
    let server = TestServer::start().await;
    user(server.services(), "alice").await;
    let client = server.client();
    sign_in(&client, "alice", PASSWORD).await.assert_status(303);
    client.get("/user/consent?request=r1").await.assert_status(404);
    server.shutdown().await;
}
