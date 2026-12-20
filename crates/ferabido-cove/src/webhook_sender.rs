//! The sender of webhook requests (E12.1): reqwest with rustls, in process, no child process.
//!
//! **Protection against internal addresses.** A webhook is a request the server makes for a user, so it
//! must not reach the internal network by accident or on purpose (SSRF). A target that is, or resolves to,
//! a loopback, private, link-local or otherwise non-public address is refused unless its host is listed in
//! `webhooks.allowed_hosts`. The name is resolved here, every address is checked, and the connection is made
//! to exactly those addresses (no second lookup that could answer differently). Redirects are never
//! followed (a redirect could lead inside) and no proxy from the environment is used.
//!
//! **One client.** Making a reqwest client loads the system's trust roots, so the sender builds one client
//! at the first request and reuses it (and its connection pool). What differs per request is kept out of
//! the client: the timeout is set on the request, and the checked addresses are handed to the client's
//! resolver (`Pins`) under the host name just before the request is made.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use cove_core::hooks::{BoxFuture, WebhookError, WebhookRequest, WebhookResponse, WebhookSender};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;

use crate::client_metadata::is_public_ip;

/// The addresses the sender has checked, by lower-case host name. The shared client's resolver answers
/// from here and never does a lookup of its own, so the connection goes to exactly the checked addresses.
#[derive(Clone, Debug, Default)]
struct Pins(Arc<Mutex<HashMap<String, Vec<SocketAddr>>>>);

/// More names than this are never pinned at once; the table is emptied when it is full (a request that is
/// resolving at that moment fails with a temporary error and is retried).
const MAX_PINS: usize = 4096;

impl Pins {
    fn set(&self, domain: &str, addrs: &[SocketAddr]) {
        let mut map = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() >= MAX_PINS {
            map.clear();
        }
        // The port comes from the URL: the client replaces port 0.
        let addrs = addrs.iter().map(|a| SocketAddr::new(a.ip(), 0)).collect();
        map.insert(domain.to_ascii_lowercase(), addrs);
    }

    fn get(&self, domain: &str) -> Option<Vec<SocketAddr>> {
        let map = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(&domain.to_ascii_lowercase()).cloned()
    }
}

impl Resolve for Pins {
    fn resolve(&self, name: Name) -> Resolving {
        let found = self.get(name.as_str());
        Box::pin(async move {
            match found {
                Some(addrs) => Ok(Box::new(addrs.into_iter()) as Addrs),
                None => Err("the name was not checked".into()),
            }
        })
    }
}

/// The server's [`WebhookSender`].
#[derive(Clone, Debug)]
pub struct ReqwestWebhookSender {
    allowed: Vec<String>,
    pins: Pins,
    client: Arc<OnceLock<reqwest::Client>>,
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
            pins: Pins::default(),
            client: Arc::new(OnceLock::new()),
        }
    }

    /// The shared client, made at the first request (loading the trust roots costs start-up time).
    fn client(&self) -> Result<&reqwest::Client, WebhookError> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .user_agent(concat!("ferabido-cove/", env!("CARGO_PKG_VERSION")))
            .dns_resolver(Arc::new(self.pins.clone()))
            .build()
            .map_err(|_| WebhookError::permanent("cannot make an HTTP client"))?;
        Ok(self.client.get_or_init(|| client))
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

    /// The shared client and the checked URL, with the addresses of its host name pinned for the connection
    /// (for the requests below and the LFS transfers of mirrors).
    async fn prepare(&self, url: &str) -> Result<(&reqwest::Client, url::Url), WebhookError> {
        let url = url::Url::parse(url).map_err(|_| WebhookError::permanent("not a URL"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(WebhookError::permanent("not an http(s) URL"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(WebhookError::permanent("credentials in the URL"));
        }
        let addrs = self.resolve(&url).await?;
        if let Some(domain) = url.domain() {
            self.pins.set(domain, &addrs);
        }
        Ok((self.client()?, url))
    }

    async fn run(&self, request: WebhookRequest) -> Result<WebhookResponse, WebhookError> {
        let (client, url) = self.prepare(&request.url).await?;
        let mut call = if request.method == "PUT" {
            client.put(url)
        } else {
            client.post(url)
        }
        .timeout(request.timeout)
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
            let (client, url) = self.prepare(&request.url).await?;
            let method = if request.method == "GET" {
                reqwest::Method::GET
            } else {
                reqwest::Method::POST
            };
            let mut call = client
                .request(method, url)
                .timeout(request.timeout)
                .body(request.body);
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
            let (client, url) = self.prepare(&url).await?;
            let mut call = client.get(url).timeout(timeout);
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
            let (client, url) = self.prepare(&url).await?;
            let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(source));
            let mut call = client
                .put(url)
                .timeout(timeout)
                .header("Content-Length", size)
                .body(body);
            for (name, value) in &headers {
                call = call.header(name, value);
            }
            let response = call.send().await.map_err(|e| failed(&e))?;
            Ok(response.status().as_u16())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn request(url: String) -> WebhookRequest {
        WebhookRequest {
            url,
            method: "POST",
            headers: vec![("content-type".into(), "text/plain".into())],
            body: b"hello".to_vec(),
            timeout: Duration::from_secs(5),
            max_response_bytes: 1024,
        }
    }

    /// Two requests to a host *name* use the one shared client and the pinned, checked addresses.
    #[tokio::test]
    async fn a_host_name_is_delivered_through_the_shared_client() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buffer = [0_u8; 4096];
                    let _ = socket.read(&mut buffer).await;
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                        .await;
                });
            }
        });
        let sender = ReqwestWebhookSender::new(&["localhost".to_owned()]);
        for _ in 0..2 {
            let response = sender
                .run(request(format!("http://localhost:{port}/hook")))
                .await
                .unwrap();
            assert_eq!((response.status, response.body.as_str()), (200, "ok"));
        }
        assert!(sender.client.get().is_some());
    }

    /// The pinned addresses are the checked ones: a name that is not allowed is refused before any connection.
    #[tokio::test]
    async fn a_non_public_name_is_still_refused() {
        let sender = ReqwestWebhookSender::new(&[]);
        let error = sender
            .run(request("http://localhost:9/hook".to_owned()))
            .await
            .unwrap_err();
        assert!(error.permanent, "{error:?}");
        assert!(
            sender.client.get().is_none(),
            "no client is made for a refused target"
        );
    }
}
