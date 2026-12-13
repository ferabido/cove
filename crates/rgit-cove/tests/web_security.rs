//! E20.3: security headers, open redirects and CSRF over every route of the web UI.

use std::path::{Path, PathBuf};

use cove_core::Actor;
use cove_core::users::{self, CreateUser, Password};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn instance() -> TestServer {
    let server = TestServer::start().await;
    for (name, admin) in [("root", true), ("alice", false)] {
        let input = CreateUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            password: Some(Password::new(PASSWORD)),
            is_admin: admin,
            ..Default::default()
        };
        if admin {
            users::bootstrap_admin(server.services(), &Actor::System, input)
                .await
                .unwrap();
        } else {
            users::create_user(server.services(), &Actor::System, input)
                .await
                .unwrap();
        }
    }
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
        .await;
    client
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    for path in [
        "/healthz",
        "/user/settings",
        "/user/login",
        "/no/such/page",
        "/mcp",
        "/api/v1/nothing",
    ] {
        let response = client.get(path).await;
        let h = |name: &str| {
            response
                .header(name)
                .unwrap_or_else(|| panic!("{path}: no {name}"))
                .to_owned()
        };
        assert_eq!(h("x-content-type-options"), "nosniff", "{path}");
        assert!(
            h("referrer-policy").contains("origin") || h("referrer-policy") == "no-referrer",
            "{path}"
        );
        assert_eq!(h("cross-origin-opener-policy"), "same-origin", "{path}");
        assert_eq!(h("cross-origin-resource-policy"), "same-origin", "{path}");
        let csp = h("content-security-policy");
        assert!(csp.contains("frame-ancestors 'none'"), "{path}: {csp}");
        assert!(csp.contains("base-uri 'none'"), "{path}: {csp}");
        assert!(csp.contains("default-src 'none'"), "{path}: {csp}");
    }
    // The pages keep form-action 'self'.
    let page = client.get("/user/settings").await;
    assert!(
        page.header("content-security-policy")
            .unwrap()
            .contains("form-action 'self'")
    );
    // Plain HTTP: no HSTS.
    assert!(page.header("strict-transport-security").is_none());
    server.shutdown().await;
}

#[tokio::test]
async fn hsts_is_sent_for_https_base_urls_only() {
    let server = TestServer::builder()
        .settings(|s| {
            s.base_url = Some("https://git.example.org".into());
            s.security.hsts_include_subdomains = true;
        })
        .start()
        .await;
    let response = server.client().get("/healthz").await;
    assert_eq!(
        response.header("strict-transport-security"),
        Some("max-age=31536000; includeSubDomains")
    );
    server.shutdown().await;

    let server = TestServer::builder()
        .settings(|s| {
            s.base_url = Some("https://git.example.org".into());
            s.security.hsts_max_age_secs = 0;
        })
        .start()
        .await;
    assert!(
        server
            .client()
            .get("/healthz")
            .await
            .header("strict-transport-security")
            .is_none()
    );
    server.shutdown().await;
}

#[tokio::test]
async fn sign_in_never_redirects_to_another_site() {
    let server = instance().await;
    let hostile = [
        "https://evil.example/x",
        "//evil.example",
        "/\\evil.example",
        "\\\\evil.example",
        "javascript:alert(1)",
        "/%0d%0aSet-Cookie:x=1",
        "/ //evil.example",
        "http:evil.example",
        "",
    ];
    for target in hostile {
        let client = server.client();
        // The form field.
        let token = client.csrf_token("/user/login").await;
        let response = client
            .post_form_csrf(
                "/user/login",
                &token,
                &[
                    ("login", "alice"),
                    ("password", PASSWORD),
                    ("redirect_to", target),
                ],
            )
            .await;
        let location = response.location().unwrap_or("/").to_owned();
        assert!(
            location.starts_with('/') && !location.starts_with("//") && !location.contains('\\'),
            "{target:?} led to {location:?}"
        );
        // The query parameter of the page is only echoed as a local path.
        let encoded: String = target.bytes().map(|b| format!("%{b:02X}")).collect();
        let query = format!("redirect_to={encoded}");
        let page = server.client().get_page(&format!("/user/login?{query}")).await;
        let value = page
            .attr("input[name=\"redirect_to\"]", "value")
            .unwrap_or_default();
        assert!(
            value.is_empty() || (value.starts_with('/') && !value.starts_with("//") && !value.contains('\\')),
            "{target:?} echoed as {value:?}"
        );
    }
    // OAuth: an unknown client never gets a redirect to its address.
    let response = server
        .client()
        .get("/login/oauth/authorize?client_id=none&response_type=code&redirect_uri=https%3A%2F%2Fevil.example%2Fcb&state=x")
        .await;
    assert!(
        response
            .location()
            .is_none_or(|l| l.starts_with('/') && !l.starts_with("//")),
        "{:?}",
        response.location()
    );
    server.shutdown().await;
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The literal paths of every `.route("...")` call of the web UI's sources.
fn web_routes() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cove-web/src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut routes = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let mut rest = text.as_str();
        while let Some(at) = rest.find(".route(") {
            rest = &rest[at + ".route(".len()..];
            let trimmed = rest.trim_start();
            if let Some(literal) = trimmed.strip_prefix('"')
                && let Some(end) = literal.find('"')
                && literal.starts_with('/')
            {
                routes.push(literal[..end].to_owned());
            }
        }
    }
    routes.sort();
    routes.dedup();
    routes
}

/// A concrete path for a route pattern: parameters become `1`, wildcards `a/b`.
fn concrete(route: &str) -> String {
    let mut out = String::new();
    let mut chars = route.chars();
    while let Some(c) = chars.next() {
        if c == '{' {
            let name: String = chars.by_ref().take_while(|c| *c != '}').collect();
            out.push_str(if name.starts_with('*') { "a/b" } else { "1" });
        } else {
            out.push(c);
        }
    }
    out
}

#[tokio::test]
async fn no_state_changing_route_accepts_a_request_without_the_csrf_token() {
    let mut routes = web_routes();
    for builtin in [
        cove_auth_web::SIGN_IN_PATH,
        cove_auth_web::SIGN_OUT_PATH,
        cove_auth_web::CONSENT_PATH,
    ] {
        routes.push(builtin.to_owned());
    }
    assert!(routes.len() > 30, "the scan found only {} routes", routes.len());

    let server = instance().await;
    let admin = signed_in(&server, "root").await;
    let anonymous = server.client();
    for route in &routes {
        let path = concrete(route);
        for client in [&admin, &anonymous] {
            for method in [
                reqwest::Method::POST,
                reqwest::Method::PUT,
                reqwest::Method::PATCH,
                reqwest::Method::DELETE,
            ] {
                let response = client
                    .send(
                        client
                            .reqwest()
                            .request(method.clone(), client.url(&path))
                            .header("content-type", "application/x-www-form-urlencoded")
                            .body("a=b"),
                    )
                    .await;
                // 403: the token is missing; 404/405: no such state-changing route; 401: not signed in.
                assert!(
                    matches!(response.status(), 401 | 403 | 404 | 405),
                    "{method} {route} ({path}) answered {} without a CSRF token",
                    response.status()
                );
            }
        }
    }
    server.shutdown().await;
}
