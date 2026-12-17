//! The outgoing HTTP of webhooks.
//!
//! `cove-core` has no HTTP client. The wiring supplies a [`WebhookSender`]
//! ([`CtxBuilder::webhook_sender`](crate::CtxBuilder::webhook_sender)); `rgit-cove` has one on reqwest with
//! rustls, in process (no child process), that **refuses private addresses** unless the setting
//! `webhooks.allowed_hosts` allows them (`docs/dev/hooks.md`, "Protection against internal addresses").
//! The services decide *what* is sent (the URL, the headers, the signed body); the sender only sends it and
//! reports what came back.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// A boxed future, as the trait needs it to stay object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One delivery request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookRequest {
    /// The absolute URL (`http` or `https`).
    pub url: String,
    /// The method: `POST`, or `GET` with the payload in the query.
    pub method: &'static str,
    /// The headers, name and value (the content type and the signatures among them).
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
    /// The whole request takes at most this long.
    pub timeout: Duration,
    /// The most response bytes to keep (the rest is dropped).
    pub max_response_bytes: usize,
}

/// The answer of the receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookResponse {
    /// The status code.
    pub status: u16,
    /// The headers, name and value.
    pub headers: Vec<(String, String)>,
    /// The first bytes of the body (at most `max_response_bytes`), as text.
    pub body: String,
}

/// Why nothing was received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookError {
    /// What to tell people: short, without secrets and without the URL's query.
    pub message: String,
    /// A retry cannot help (the address is refused, the URL is not valid).
    pub permanent: bool,
}

impl WebhookError {
    /// A failure that may pass.
    pub fn temporary(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: false,
        }
    }

    /// A failure a retry will not change.
    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: true,
        }
    }
}

/// Sends webhook requests.
pub trait WebhookSender: Send + Sync + 'static {
    /// Sends `request` and returns the answer, whatever its status; an error when no answer came.
    fn send(&self, request: WebhookRequest) -> BoxFuture<'_, Result<WebhookResponse, WebhookError>>;

    /// Whether a URL may be used for a hook at all, checked when a hook is made or changed (an address
    /// that is refused is refused again at every delivery). `Err` carries the reason.
    fn check_url(&self, _url: &url::Url) -> Result<(), String> {
        Ok(())
    }

    /// Whether the services may transfer with the repository at `url` (import, pull and push mirrors): the
    /// same rules as for webhooks, with the host name resolved and every address checked. The default
    /// checks only what [`check_url`](Self::check_url) can without a lookup. `Err` carries the reason.
    fn check_remote<'a>(&'a self, url: &'a url::Url) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.check_url(url) })
    }
}
