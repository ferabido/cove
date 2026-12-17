//! The sender of webhook requests (E12.1): reqwest with rustls, in process, no child process.
//!
//! **Protection against internal addresses.** A webhook is a request the server makes for a user, so it
//! must not reach the internal network by accident or on purpose (SSRF). A target that is, or resolves to,
//! a loopback, private, link-local or otherwise non-public address is refused unless its host is listed in
//! `webhooks.allowed_hosts`. The name is resolved here, every address is checked, and the connection is made
//! to exactly those addresses (no second lookup that could answer differently). Redirects are never
//! followed (a redirect could lead inside) and no proxy from the environment is used.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use cove_core::hooks::{BoxFuture, WebhookError, WebhookRequest, WebhookResponse, WebhookSender};
use reqwest::redirect::Policy;

use crate::client_metadata::is_public_ip;

/// The server's [`WebhookSender`].
#[derive(Clone, Debug)]
pub struct ReqwestWebhookSender {
    allowed: Vec<String>,
}

impl ReqwestWebhookSender {
    /// A sender; `allowed_hosts` is the setting `webhooks.allowed_hosts`.
    pub fn new(allowed_hosts: &[String]) -> Self {
        Self {
            allowed: allowed_hosts
                .iter()
                .map(|h| h.trim().trim_matches(['[', ']']).to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect(),
        }
    }

    fn host_allowed(&self, host: &str) -> bool {
        let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
        self.allowed.iter().any(|rule| match rule.strip_prefix("*.") {
            Some(suffix) => host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}")),
            None => *rule == host,
        })
    }

    /// The addresses of `host` and `port`, all checked by the rules for webhook targets (E18.3: used by the
    /// SSH client of push mirrors).
    pub async fn resolve_host(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        let text = if host.contains(':') && !host.starts_with('[') {
            format!("ssh://[{host}]:{port}/")
        } else {
            format!("ssh://{host}:{port}/")
        };
        let url = url::Url::parse(&text).map_err(|_| "not a valid host".to_owned())?;
        self.resolve(&url).await.map_err(|e| e.message)
    }

    /// The addresses to connect to, all checked.
    async fn resolve(&self, url: &url::Url) -> Result<Vec<SocketAddr>, WebhookError> {
        let host = url
            .host()
            .ok_or_else(|| WebhookError::permanent("the URL has no host"))?;
        let port = url.port_or_known_default().unwrap_or(80);
        let name = match &host {
            url::Host::Domain(d) => (*d).to_owned(),
            url::Host::Ipv4(ip) => ip.to_string(),
            url::Host::Ipv6(ip) => ip.to_string(),
        };
        let allowed = self.host_allowed(&name);
        let addrs: Vec<SocketAddr> = match host {
            url::Host::Ipv4(ip) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
            url::Host::Ipv6(ip) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
            url::Host::Domain(domain) => tokio::net::lookup_host((domain, port))
                .await
                .map_err(|_| WebhookError::temporary("the host name does not resolve"))?
                .collect(),
        };
        if addrs.is_empty() {
            return Err(WebhookError::temporary("the host name does not resolve"));
        }
        if !allowed && addrs.iter().any(|a| !is_public_ip(a.ip())) {
            return Err(WebhookError::permanent(
                "the target is a non-public address (webhooks.allowed_hosts)",
            ));
        }
        Ok(addrs)
    }

    /// A client that connects to exactly the addresses checked for `url` (for the LFS transfers of mirrors).
    async fn client_for(
        &self,
        url: &str,
        timeout: Duration,
    ) -> Result<(reqwest::Client, url::Url), WebhookError> {
        let url = url::Url::parse(url).map_err(|_| WebhookError::permanent("not a URL"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(WebhookError::permanent("not an http(s) URL"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(WebhookError::permanent("credentials in the URL"));
        }
        let addrs = self.resolve(&url).await?;
        let mut builder = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5).min(timeout))
            .timeout(timeout)
            .user_agent(concat!("rgit-cove/", env!("CARGO_PKG_VERSION")));
        if let Some(domain) = url.domain() {
            builder = builder.resolve_to_addrs(domain, &addrs);
        }
        let client = builder
            .build()
            .map_err(|_| WebhookError::permanent("cannot make an HTTP client"))?;
        Ok((client, url))
    }

    async fn run(&self, request: WebhookRequest) -> Result<WebhookResponse, WebhookError> {
        let url = url::Url::parse(&request.url).map_err(|_| WebhookError::permanent("not a URL"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(WebhookError::permanent("not an http(s) URL"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(WebhookError::permanent("credentials in the URL"));
        }
        let addrs = self.resolve(&url).await?;
        let mut builder = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5).min(request.timeout))
            .timeout(request.timeout)
            .user_agent(concat!("rgit-cove/", env!("CARGO_PKG_VERSION")));
        if let Some(domain) = url.domain() {
            builder = builder.resolve_to_addrs(domain, &addrs);
        }
        let client = builder
            .build()
            .map_err(|_| WebhookError::permanent("cannot make an HTTP client"))?;
        let mut call = if request.method == "PUT" {
            client.put(url)
        } else {
            client.post(url)
        }
        .body(request.body);
        for (name, value) in &request.headers {
            call = call.header(name, value);
        }
        let mut response = call.send().await.map_err(|error| {
            WebhookError::temporary(if error.is_timeout() {
                "timeout"
            } else if error.is_connect() {
                "cannot connect"
            } else {
                "request failed"
            })
        })?;
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let mut body = Vec::new();
        while body.len() < request.max_response_bytes {
            match response.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                Ok(None) | Err(_) => break,
            }
        }
        body.truncate(request.max_response_bytes);
        Ok(WebhookResponse {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }
}

impl WebhookSender for ReqwestWebhookSender {
    fn send(&self, request: WebhookRequest) -> BoxFuture<'_, Result<WebhookResponse, WebhookError>> {
        Box::pin(self.run(request))
    }

    fn check_remote<'a>(&'a self, url: &'a url::Url) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // The name is resolved and every address checked, as for a delivery.
            self.resolve(url).await.map(|_| ()).map_err(|e| e.message)
        })
    }

    fn check_url(&self, url: &url::Url) -> Result<(), String> {
        // Only what can be decided without a lookup: an address literal and `localhost`.
        let host = url.host().ok_or("no host")?;
        let internal = match &host {
            url::Host::Ipv4(ip) => !is_public_ip(IpAddr::V4(*ip)),
            url::Host::Ipv6(ip) => !is_public_ip(IpAddr::V6(*ip)),
            url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost") || d.ends_with(".localhost"),
        };
        let name = host.to_string();
        if internal && !self.host_allowed(&name) {
            return Err("a non-public address (webhooks.allowed_hosts)".into());
        }
        Ok(())
    }
}

fn failed(error: &reqwest::Error) -> WebhookError {
    WebhookError::temporary(if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "cannot connect"
    } else {
        "request failed"
    })
}

impl cove_core::lfs::LfsTransfer for ReqwestWebhookSender {
    fn request(
        &self,
        request: cove_core::lfs::TransferRequest,
    ) -> BoxFuture<'_, Result<cove_core::lfs::TransferResponse, WebhookError>> {
        Box::pin(async move {
            let (client, url) = self.client_for(&request.url, request.timeout).await?;
            let method = if request.method == "GET" {
                reqwest::Method::GET
            } else {
                reqwest::Method::POST
            };
            let mut call = client.request(method, url).body(request.body);
            for (name, value) in &request.headers {
                call = call.header(name, value);
            }
            let mut response = call.send().await.map_err(|e| failed(&e))?;
            let status = response.status().as_u16();
            let mut body = Vec::new();
            while body.len() < request.max_response_bytes {
                match response.chunk().await {
                    Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                    Ok(None) | Err(_) => break,
                }
            }
            body.truncate(request.max_response_bytes);
            Ok(cove_core::lfs::TransferResponse { status, body })
        })
    }

    fn download(
        &self,
        url: String,
        headers: Vec<(String, String)>,
        destination: std::path::PathBuf,
        max_bytes: u64,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<(), WebhookError>> {
        Box::pin(async move {
            use tokio::io::AsyncWriteExt;
            let (client, url) = self.client_for(&url, timeout).await?;
            let mut call = client.get(url);
            for (name, value) in &headers {
                call = call.header(name, value);
            }
            let mut response = call.send().await.map_err(|e| failed(&e))?;
            if !response.status().is_success() {
                return Err(WebhookError::temporary(format!(
                    "the server answered {}",
                    response.status().as_u16()
                )));
            }
            let mut file = tokio::fs::File::create(&destination)
                .await
                .map_err(|_| WebhookError::temporary("cannot write the file"))?;
            let mut total = 0_u64;
            while let Some(chunk) = response.chunk().await.map_err(|e| failed(&e))? {
                total += chunk.len() as u64;
                if total > max_bytes {
                    return Err(WebhookError::permanent("the object is larger than announced"));
                }
                file.write_all(&chunk)
                    .await
                    .map_err(|_| WebhookError::temporary("cannot write the file"))?;
            }
            file.flush()
                .await
                .map_err(|_| WebhookError::temporary("cannot write the file"))?;
            Ok(())
        })
    }

    fn upload(
        &self,
        url: String,
        headers: Vec<(String, String)>,
        source: cove_core::attachments::ObjectReader,
        size: u64,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<u16, WebhookError>> {
        Box::pin(async move {
            let (client, url) = self.client_for(&url, timeout).await?;
            let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(source));
            let mut call = client.put(url).header("Content-Length", size).body(body);
            for (name, value) in &headers {
                call = call.header(name, value);
            }
            let response = call.send().await.map_err(|e| failed(&e))?;
            Ok(response.status().as_u16())
        })
    }
}
