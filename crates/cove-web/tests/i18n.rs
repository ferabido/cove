//! Internationalization (E08.3) and the error and status pages (E08.4) against a real server.

use cove_test::{TestClient, TestResponse, TestServer};

async fn get(client: &TestClient, path: &str, headers: &[(&str, &str)]) -> TestResponse {
    let mut request = client.reqwest().get(client.url(path));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    client.send(request).await
}

#[tokio::test]
async fn the_sample_page_renders_in_both_languages() {
    let server = TestServer::start().await;
    let client = server.client();

    let en = get(&client, "/-/sample?name=Ada&count=1", &[]).await;
    en.assert_status(200);
    assert_eq!(en.header("content-language"), Some("en"));
    en.page()
        .assert_exists("html[lang=en]")
        .assert_text("main h1", "Template chain")
        .assert_text("a.skip-link", "Skip to content")
        .assert_text("#greeting", "Hello, Ada!")
        .assert_text("#count", "1 item")
        .assert_text("#when", "3 minutes ago");

    let de = get(
        &client,
        "/-/sample?name=Ada&count=5",
        &[("accept-language", "de-DE,de;q=0.9,en;q=0.5")],
    )
    .await;
    assert_eq!(de.header("content-language"), Some("de"));
    de.page()
        .assert_exists("html[lang=de]")
        .assert_text("main h1", "Vorlagenkette")
        .assert_text("a.skip-link", "Zum Inhalt springen")
        .assert_text("#greeting", "Hallo, Ada!")
        .assert_text("#count", "5 Einträge")
        .assert_text("#when", "Aktualisiert vor 3 Minuten");

    // The cookie wins over Accept-Language.
    let cookie = get(
        &client,
        "/-/sample",
        &[("accept-language", "en"), ("cookie", "cove_lang=de")],
    )
    .await;
    cookie.page().assert_text("main h1", "Vorlagenkette");
    // Markup in a value is escaped.
    let escaped = get(&client, "/-/sample?name=%3Cb%3E", &[]).await;
    assert!(!escaped.text().contains("<b>!"), "{}", escaped.text());
    server.shutdown().await;
}

const ACCEPT_JSON: &[(&str, &str)] = &[("accept", "application/json")];
const ACCEPT_HTML: &[(&str, &str)] = &[("accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")];

#[tokio::test]
async fn every_error_status_has_a_page_and_a_json_form_in_both_languages() {
    let server = TestServer::start().await;
    // Once the instance has an administrator its pages answer; before that they lead to the setup page.
    cove_core::users::bootstrap_admin(
        server.services(),
        &cove_core::Actor::System,
        cove_core::users::CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(cove_core::users::Password::new("a long setup passphrase")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = server.client();
    // (path, status, code, English title, German title)
    let cases = [
        (
            "/does/not/exist",
            404,
            "not_found",
            "Page not found",
            "Seite nicht gefunden",
        ),
        (
            "/-/sample/status/403",
            403,
            "forbidden",
            "Access denied",
            "Zugriff verweigert",
        ),
        (
            "/-/sample/status/500",
            500,
            "internal",
            "Something went wrong",
            "Etwas ist schiefgegangen",
        ),
        (
            "/-/sample/status/503",
            503,
            "unavailable",
            "Down for maintenance",
            "Wartungsarbeiten",
        ),
    ];
    for (path, status, code, en_title, de_title) in cases {
        for (lang, title) in [("en", en_title), ("de", de_title)] {
            // HTML.
            let mut headers = ACCEPT_HTML.to_vec();
            headers.push(("accept-language", lang));
            headers.push(("x-request-id", "req-abc123"));
            let response = get(&client, path, &headers).await;
            response.assert_status(status);
            assert_eq!(
                response.header("content-type"),
                Some("text/html; charset=utf-8"),
                "{path}"
            );
            assert!(response.header("content-security-policy").is_some(), "{path}");
            let page = response.page();
            page.assert_exists(&format!("html[lang={lang}]"))
                .assert_text("main h1", title)
                .assert_exists("main a.btn[href='/']");
            let has_id = response.text().contains("req-abc123");
            assert_eq!(has_id, status >= 500, "request id only on server errors: {path}");
            if status == 503 {
                assert!(response.header("retry-after").is_some());
            }

            // JSON.
            let mut headers = ACCEPT_JSON.to_vec();
            headers.push(("accept-language", lang));
            headers.push(("x-request-id", "req-abc123"));
            let response = get(&client, path, &headers).await;
            response.assert_status(status);
            assert!(
                response
                    .header("content-type")
                    .unwrap()
                    .starts_with("application/json"),
                "{path}"
            );
            let body: serde_json::Value = response.json();
            assert_eq!(body["error"]["code"], code, "{path}");
            assert_eq!(body["error"]["message"], title, "{path} {lang}");
            assert!(body["error"]["detail"].as_str().is_some_and(|d| !d.is_empty()));
            if status >= 500 {
                assert_eq!(body["error"]["request_id"], "req-abc123");
            } else {
                assert!(body["error"].get("request_id").is_none());
            }
        }
    }
    // Without Accept (a plain client) the answer is HTML.
    let response = get(&client, "/nothing-here", &[]).await;
    response.assert_status(404);
    assert_eq!(response.header("content-type"), Some("text/html; charset=utf-8"));
    server.shutdown().await;
}
