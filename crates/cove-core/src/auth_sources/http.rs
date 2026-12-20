//! The outgoing HTTP of the authentication sources: discovery documents, key sets, token and userinfo
//! requests, avatar pictures.
//!
//! The services do not speak HTTP themselves (no HTTP client in `cove-core`): the wiring supplies an
//! [`ExternalHttp`] ([`CtxBuilder::external_http`](crate::CtxBuilder::external_http)); `ferabido-cove` has one on
//! reqwest with rustls (pure Rust, no child process). Identity providers are very often *inside* the
//! network (Keycloak, Authentik, a company IdP), so the server's own implementation reaches internal
//! addresses by default; the setting `auth.block_internal_addresses` makes it refuse loopback, private and
//! link-local addresses like the fetcher of client metadata documents does (`docs/dev/auth-sources.md`).

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// A boxed future, as the trait needs it to stay object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The most bytes of a response body the services read (key sets and discovery documents are small;
/// pictures are checked against their own limit).
pub const RESPONSE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// An HTTP method of the requests the services make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
}

/// A request.
#[derive(Clone, Debug)]
pub struct HttpRequest {
    /// The method.
    pub method: Method,
    /// The absolute URL (`http` or `https`).
    pub url: String,
    /// Extra headers, name and value.
    pub headers: Vec<(String, String)>,
    /// A form body (`application/x-www-form-urlencoded`) for `POST`.
    pub form: Vec<(String, String)>,
    /// HTTP Basic credentials (user, password), already form-encoded where the protocol asks for it.
    pub basic_auth: Option<(String, String)>,
    /// A bearer token.
    pub bearer: Option<String>,
    /// The most response bytes to accept.
    pub max_bytes: usize,
    /// The whole request takes at most this long.
    pub timeout: Duration,
}

impl HttpRequest {
    /// A `GET` of `url` with the default limits.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            form: Vec::new(),
            basic_auth: None,
            bearer: None,
            max_bytes: RESPONSE_MAX_BYTES,
            timeout: Duration::from_secs(10),
        }
    }

    /// A form `POST` to `url`.
    pub fn post_form(url: impl Into<String>, form: Vec<(String, String)>) -> Self {
        Self {
            method: Method::Post,
            form,
            ..Self::get(url)
        }
    }

    /// Adds a header.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Sends a bearer token.
    pub fn bearer(mut self, token: impl Into<String>) -> Self {
        self.bearer = Some(token.into());
        self
    }
}

/// An answer.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    /// The status code.
    pub status: u16,
    /// The `Content-Type` header, if any.
    pub content_type: Option<String>,
    /// The body (at most the request's `max_bytes`).
    pub body: Vec<u8>,
    /// The response headers, names in lowercase (rate limits and paging of the migration sources read them).
    pub headers: Vec<(String, String)>,
}

impl HttpResponse {
    /// Whether the status is 2xx.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The value of the response header `name` (lowercase), if present.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The body as JSON.
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// Why a request failed before an answer came (an HTTP error status is an answer).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HttpError(pub String);

/// Sends the requests of the authentication sources. Implementations must not follow redirects to other
/// hosts silently, must enforce `max_bytes` while reading and the timeout, and must not log credentials.
pub trait ExternalHttp: Send + Sync + 'static {
    /// Sends `request` and returns the answer.
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>>;
}
