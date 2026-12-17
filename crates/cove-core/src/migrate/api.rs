//! The HTTP side of the sources: the address guard, the token, rate limits, redirects for downloads.
//!
//! Every request first passes the guard of webhooks ([`crate::hooks::WebhookSender::check_remote`]): the host
//! is resolved and checked, non-public addresses are refused unless `webhooks.allowed_hosts` lists the host.
//! The token goes in a header only, is never part of a URL, an error text or a log line, and is not sent to
//! another host than the API's when a download is redirected.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::source::SrcError;
use crate::auth_sources::{ExternalHttp, HttpRequest, HttpResponse};
use crate::ctx::Ctx;

/// How the token is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenStyle {
    /// `Authorization: Bearer <token>`.
    Bearer,
    /// `PRIVATE-TOKEN: <token>` (GitLab).
    PrivateToken,
}

/// The longest a rate limit is waited for inside a request; a longer one pauses the migration.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// Tries per request when the source asks to wait.
const TRIES: u32 = 4;
/// The most a JSON answer holds.
const JSON_MAX_BYTES: usize = 16 * 1024 * 1024;

/// A client for one source.
#[derive(Clone)]
pub(crate) struct ApiClient {
    ctx: Ctx,
    http: Arc<dyn ExternalHttp>,
    token: String,
    style: TokenStyle,
    accept: &'static str,
    /// The origin the token belongs to (`scheme://host:port`).
    origin: String,
    /// How long one request takes at most.
    pub(crate) timeout: Duration,
}

impl std::fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiClient")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

fn origin_of(url: &url::Url) -> String {
    format!(
        "{}://{}{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        url.port().map(|p| format!(":{p}")).unwrap_or_default()
    )
}

impl ApiClient {
    pub(crate) fn new(
        ctx: &Ctx,
        base: &str,
        token: String,
        style: TokenStyle,
        accept: &'static str,
    ) -> Result<Self, SrcError> {
        let http = ctx
            .external_http()
            .cloned()
            .ok_or_else(|| SrcError::Failed("this server has no HTTP client".into()))?;
        let url =
            url::Url::parse(base).map_err(|_| SrcError::Failed("the source address is not valid".into()))?;
        Ok(Self {
            ctx: ctx.clone(),
            http,
            token,
            style,
            accept,
            origin: origin_of(&url),
            timeout: Duration::from_secs(30),
        })
    }

    async fn guard(&self, url: &url::Url) -> Result<(), SrcError> {
        let Some(sender) = self.ctx.webhook_sender() else {
            return Err(SrcError::Refused);
        };
        sender.check_remote(url).await.map_err(|_| SrcError::Refused)
    }

    fn request(&self, url: &str, with_token: bool, accept: Option<&str>) -> HttpRequest {
        let mut request = HttpRequest::get(url).header("accept", accept.unwrap_or(self.accept));
        request.max_bytes = JSON_MAX_BYTES;
        request.timeout = self.timeout;
        if with_token && !self.token.is_empty() {
            match self.style {
                TokenStyle::Bearer => request = request.bearer(self.token.clone()),
                TokenStyle::PrivateToken => request = request.header("private-token", &self.token),
            }
        }
        request
    }

    /// One `GET`, waiting out rate limits that end soon. Returns the response of any status the caller can
    /// read (`200..300`); other statuses are errors.
    pub(crate) async fn get(&self, url: &str) -> Result<HttpResponse, SrcError> {
        let parsed = url::Url::parse(url).map_err(|_| SrcError::Failed("not a URL".into()))?;
        if origin_of(&parsed) != self.origin {
            return Err(SrcError::Refused);
        }
        self.guard(&parsed).await?;
        let mut tries = 0;
        loop {
            tries += 1;
            let response = self
                .http
                .send(self.request(url, true, None))
                .await
                .map_err(|e| SrcError::Unreachable(e.0))?;
            match response.status {
                200..=299 => return Ok(response),
                401 => return Err(SrcError::LoginRefused),
                404 => return Err(SrcError::NotFound),
                403 | 429 => {
                    let wait = rate_wait(&response, self.ctx.now());
                    match wait {
                        Some(wait) if wait <= MAX_WAIT && tries < TRIES => {
                            tokio::time::sleep(wait).await;
                        }
                        Some(wait) => return Err(SrcError::RateLimited(wait)),
                        None => return Err(SrcError::LoginRefused),
                    }
                }
                500..=599 if tries < TRIES => {
                    tokio::time::sleep(Duration::from_millis(200 * u64::from(tries))).await
                }
                status => return Err(SrcError::Failed(format!("the source answered {status}"))),
            }
        }
    }

    /// A JSON document.
    pub(crate) async fn json(&self, url: &str) -> Result<Value, SrcError> {
        self.get(url)
            .await?
            .json()
            .ok_or_else(|| SrcError::Failed("the source answered with something that is not JSON".into()))
    }

    /// A file: follows up to three redirects, guards every host, sends the token to the API's origin only.
    pub(crate) async fn download(
        &self,
        url: &str,
        api_media_type: bool,
        max_bytes: usize,
    ) -> Result<Vec<u8>, SrcError> {
        let mut current = url.to_owned();
        for _ in 0..4 {
            let parsed = url::Url::parse(&current).map_err(|_| SrcError::Failed("not a URL".into()))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(SrcError::Refused);
            }
            self.guard(&parsed).await?;
            let own = origin_of(&parsed) == self.origin;
            let mut request = self.request(
                &current,
                own,
                Some(if api_media_type && own {
                    "application/octet-stream"
                } else {
                    "*/*"
                }),
            );
            request.max_bytes = max_bytes;
            request.timeout = Duration::from_secs(600);
            let response = self
                .http
                .send(request)
                .await
                .map_err(|e| SrcError::Unreachable(e.0))?;
            match response.status {
                200..=299 => return Ok(response.body),
                301 | 302 | 303 | 307 | 308 => {
                    let location = response.header("location").ok_or(SrcError::NotFound)?;
                    current = parsed
                        .join(location)
                        .map_err(|_| SrcError::Failed("a bad redirect".into()))?
                        .to_string();
                }
                401 | 403 => return Err(SrcError::LoginRefused),
                404 => return Err(SrcError::NotFound),
                status => return Err(SrcError::Failed(format!("the download answered {status}"))),
            }
        }
        Err(SrcError::Failed("too many redirects".into()))
    }
}

/// How long the source asks to wait: `Retry-After`, or until `X-RateLimit-Reset` (GitHub: Unix seconds, GitLab:
/// `RateLimit-Reset` Unix seconds) when the quota is used up. `None`: not a rate limit (a refused login).
fn rate_wait(response: &HttpResponse, now: cove_store::Timestamp) -> Option<Duration> {
    if let Some(seconds) = response
        .header("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        return Some(Duration::from_secs(seconds));
    }
    let remaining = response
        .header("x-ratelimit-remaining")
        .or_else(|| response.header("ratelimit-remaining"))
        .and_then(|v| v.trim().parse::<i64>().ok());
    let reset = response
        .header("x-ratelimit-reset")
        .or_else(|| response.header("ratelimit-reset"))
        .and_then(|v| v.trim().parse::<i64>().ok());
    match (remaining, reset) {
        (Some(0), Some(reset)) => {
            let now_s = now.as_unix_millis() / 1000;
            Some(Duration::from_secs(
                u64::try_from((reset - now_s).max(0)).unwrap_or(0) + 1,
            ))
        }
        _ if response.status == 429 => Some(Duration::from_secs(1)),
        _ => None,
    }
}
