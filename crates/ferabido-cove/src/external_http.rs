//! The HTTP client of the authentication sources (E04.12): reqwest with rustls, pure Rust, no child process.
//!
//! Identity providers are often inside the network, so this client reaches internal addresses by default.
//! `auth.block_internal_addresses` switches that off: names must then resolve to public addresses only
//! (the connection is made to exactly the addresses that were checked, so a second lookup cannot give
//! another answer), IP literals must be public, and `http` is refused. Never followed: redirects (a
//! provider that moved needs its new address in the settings). Never used: proxies from the environment.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cove_core::auth_sources::{BoxFuture, ExternalHttp, HttpError, HttpRequest, HttpResponse, Method};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;

use crate::client_metadata::is_public_ip;

/// Resolves names to public addresses only.
#[derive(Clone, Copy, Debug, Default)]
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if found.is_empty() || found.iter().any(|addr| !is_public_ip(addr.ip())) {
                return Err("the name does not resolve to public addresses only".into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// The server's [`ExternalHttp`].
#[derive(Clone, Debug)]
pub struct ReqwestHttp {
    /// Built on first use: making a client loads the system's trust roots (hundreds of small files), which
    /// cost start-up time and resident memory in instances that never reach an authentication source.
    client: Arc<OnceLock<reqwest::Client>>,
    block_internal: bool,
}

impl ReqwestHttp {
    /// A client; `block_internal` is the setting `auth.block_internal_addresses`.
    ///
    /// The TLS stack is initialised at the first request.
    ///
    /// # Panics
    /// At the first request, when the TLS stack cannot be initialised.
    pub fn new(block_internal: bool) -> Self {
        Self {
            client: Arc::new(OnceLock::new()),
            block_internal,
        }
    }

    fn client(&self) -> &reqwest::Client {
        self.client.get_or_init(|| {
            let mut builder = reqwest::Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(5))
                .user_agent(concat!(
                    "ferabido-cove/",
                    env!("CARGO_PKG_VERSION"),
                    " (authentication source)"
                ));
            if self.block_internal {
                builder = builder.https_only(true).dns_resolver(Arc::new(PublicOnly));
            }
            builder
                .build()
                .expect("an HTTP client for authentication sources")
        })
    }

    async fn run(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let url = url::Url::parse(&request.url).map_err(|_| HttpError("not a URL".into()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(HttpError("not an http(s) URL".into()));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(HttpError("credentials in the URL".into()));
        }
        if self.block_internal {
            let internal = match url.host() {
                Some(url::Host::Ipv4(ip)) => !is_public_ip(ip.into()),
                Some(url::Host::Ipv6(ip)) => !is_public_ip(ip.into()),
                Some(url::Host::Domain(_)) => false,
                None => true,
            };
            if internal {
                return Err(HttpError(
                    "a non-public address (auth.block_internal_addresses)".into(),
                ));
            }
        }
        let mut builder = match request.method {
            Method::Get => self.client().get(url),
            Method::Post => self.client().post(url).form(&request.form),
        }
        .timeout(request.timeout);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some((user, password)) = &request.basic_auth {
            builder = builder.basic_auth(user, Some(password));
        }
        if let Some(token) = &request.bearer {
            builder = builder.bearer_auth(token);
        }
        let mut response = builder.send().await.map_err(|error| {
            // The message of a reqwest error can contain the URL, which has no secrets (no credentials, no
            // query with a code: the requests carry those in headers and bodies).
            HttpError(if error.is_timeout() {
                "timeout".into()
            } else if error.is_connect() {
                "cannot connect".into()
            } else {
                "request failed".into()
            })
        })?;
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if response
            .content_length()
            .is_some_and(|n| n > request.max_bytes as u64)
        {
            return Err(HttpError("response too large".into()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| HttpError("body not received".into()))?
        {
            if body.len() + chunk.len() > request.max_bytes {
                return Err(HttpError("response too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {
            status,
            content_type,
            body,
            headers,
        })
    }
}

impl ExternalHttp for ReqwestHttp {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>> {
        Box::pin(self.run(request))
    }
}
