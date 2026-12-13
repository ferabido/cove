//! An HTTP client for tests: a cookie jar per client, no redirects followed, no proxy, buffered responses
//! with readable assertions.

use std::time::Duration;

use reqwest::header::HeaderMap;
use serde::de::DeserializeOwned;

use crate::csrf;
use crate::html::Page;

/// Longest time one request may take in a test.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// An HTTP client bound to a base URL, with its own cookie jar (one client = one browser session).
///
/// Redirects are not followed: assert them with [`TestResponse::location`]. The proxy settings of the
/// machine (`HTTP_PROXY` and friends) are ignored.
#[derive(Clone, Debug)]
pub struct TestClient {
    http: reqwest::Client,
    base: String,
}

impl TestClient {
    /// A client for the server at `base_url` (for example `http://127.0.0.1:41234`).
    pub fn new(base_url: impl Into<String>) -> TestClient {
        let http = reqwest::Client::builder()
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("build the HTTP client");
        TestClient {
            http,
            base: base_url.into().trim_end_matches('/').to_owned(),
        }
    }

    /// The base URL.
    pub fn base_url(&self) -> &str {
        &self.base
    }

    /// `path` (starting with `/`) on the server; an absolute URL is returned unchanged.
    #[track_caller]
    pub fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            return path.to_owned();
        }
        assert!(path.starts_with('/'), "paths start with `/`: {path:?}");
        format!("{}{path}", self.base)
    }

    /// The underlying reqwest client (same cookie jar), to build requests the helpers do not cover; send
    /// them with [`send`](Self::send).
    pub fn reqwest(&self) -> &reqwest::Client {
        &self.http
    }

    /// Sends a request and buffers the response. Panics when no response arrives.
    pub async fn send(&self, request: reqwest::RequestBuilder) -> TestResponse {
        let request = request.build().expect("build the request");
        let description = format!("{} {}", request.method(), request.url());
        let response = match self.http.execute(request).await {
            Ok(response) => response,
            Err(e) => panic!("{description} failed: {e}"),
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = match response.bytes().await {
            Ok(body) => body.to_vec(),
            Err(e) => panic!("{description}: cannot read the body: {e}"),
        };
        TestResponse {
            description,
            status,
            headers,
            body,
        }
    }

    /// `GET path`.
    pub async fn get(&self, path: &str) -> TestResponse {
        self.send(self.http.get(self.url(path))).await
    }

    /// `GET path`, asserting status 200, parsed as HTML.
    pub async fn get_page(&self, path: &str) -> Page {
        let response = self.get(path).await;
        response.assert_status(200);
        response.page()
    }

    /// `POST path` with an `application/x-www-form-urlencoded` body.
    pub async fn post_form(&self, path: &str, fields: &[(&str, &str)]) -> TestResponse {
        self.send(self.http.post(self.url(path)).form(fields)).await
    }

    /// `POST path` with a JSON body.
    pub async fn post_json(&self, path: &str, body: &serde_json::Value) -> TestResponse {
        self.send(self.http.post(self.url(path)).json(body)).await
    }

    /// The CSRF token of the page at `page_path` ([`csrf::token`]); panics when it has none.
    pub async fn csrf_token(&self, page_path: &str) -> String {
        let page = self.get_page(page_path).await;
        match csrf::token(&page) {
            Some(token) => token,
            None => panic!(
                "the page {page_path} has no CSRF token (no input `{}` and no meta `{}`):\n{}",
                csrf::FIELD,
                csrf::META_NAME,
                page.source()
            ),
        }
    }

    /// `POST path` with a form body that carries `token` as the field `_csrf` and as the header
    /// `x-csrf-token`.
    pub async fn post_form_csrf(&self, path: &str, token: &str, fields: &[(&str, &str)]) -> TestResponse {
        let mut all: Vec<(&str, &str)> = fields.to_vec();
        all.push((csrf::FIELD, token));
        let request = self
            .http
            .post(self.url(path))
            .header(csrf::HEADER, token)
            .form(&all);
        self.send(request).await
    }

    /// Like a browser: loads `page_path`, takes its CSRF token and posts `fields` to `form_path`.
    pub async fn submit_form(
        &self,
        page_path: &str,
        form_path: &str,
        fields: &[(&str, &str)],
    ) -> TestResponse {
        let token = self.csrf_token(page_path).await;
        self.post_form_csrf(form_path, &token, fields).await
    }
}

/// A buffered HTTP response.
#[derive(Clone)]
pub struct TestResponse {
    description: String,
    status: u16,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl std::fmt::Debug for TestResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestResponse")
            .field("request", &self.description)
            .field("status", &self.status)
            .field("body", &self.body_snippet())
            .finish()
    }
}

impl TestResponse {
    /// The status code.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// All headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The value of header `name`, if present and text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// The `Location` header of a redirect.
    pub fn location(&self) -> Option<&str> {
        self.header("location")
    }

    /// The body as bytes.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The body as text (invalid UTF-8 replaced).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body parsed as JSON; panics with the body when it is not valid for `T`.
    #[track_caller]
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "{}: the body is not the expected JSON: {e}\nbody:\n{}",
                self.description,
                self.body_snippet()
            )
        })
    }

    /// The body parsed as HTML.
    pub fn page(&self) -> Page {
        Page::parse(&self.text())
    }

    /// Panics with the request and the start of the body unless the status is `expected`.
    #[track_caller]
    pub fn assert_status(&self, expected: u16) -> &Self {
        if self.status != expected {
            panic!(
                "{} answered {}, expected {expected}\nbody:\n{}",
                self.description,
                self.status,
                self.body_snippet()
            );
        }
        self
    }

    fn body_snippet(&self) -> String {
        let text = self.text();
        match text.char_indices().nth(1000) {
            Some((cut, _)) => format!("{}[...]", &text[..cut]),
            None => text,
        }
    }
}
