//! Fetching client ID metadata documents (MCP authorization, E03.15) without letting a client aim the
//! server at its own network (server-side request forgery).
//!
//! The `client_id` of an authorization request may be an HTTPS URL the requester chooses. The fetch is
//! therefore locked down:
//!
//! - **HTTPS only**, and the URL's host is checked before anything is sent: an IP literal must be a public
//!   address ([`is_public_ip`]).
//! - **A name resolves through a resolver that admits public addresses only**: every address the name resolves to must be public, else the
//!   fetch fails; the connection is made to exactly the addresses that were checked, so a second lookup
//!   cannot give another answer (DNS rebinding).
//! - **No redirects**: a redirect is a failure. A document that moved needs a new `client_id`; following
//!   redirects would let a public host point the server at a private one.
//! - **No proxy** from the environment, a short timeout, a size limit read while streaming, and a JSON
//!   content type.
//!
//! [`SafeFetcher::new`] is what the server uses. The harness and the tests of this module use
//! [`SafeFetcher::for_tests`], which also allows plain HTTP to loopback addresses.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cove_core::oauth::{ClientMetadataFetcher, FetchFailure, FetchedDocument, METADATA_DOCUMENT_MAX_BYTES};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use url::Url;

/// The whole fetch (connect, request, body) takes at most this long.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `ip` is an address the public internet routes to: not loopback, private, link-local, shared
/// (CGNAT), multicast, documentation, reserved or otherwise special; IPv4-mapped and NAT64 or 6to4
/// addresses count as the IPv4 address they embed.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // shared address space (RFC 6598)
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || a >= 240) // reserved
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let segments = ip.segments();
    // NAT64 (64:ff9b::/96) and 6to4 (2002::/16) embed an IPv4 address.
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let [a, b] = segments[6..].try_into().unwrap_or([0, 0]);
        return is_public_v4(Ipv4Addr::new(
            (a >> 8) as u8,
            (a & 0xff) as u8,
            (b >> 8) as u8,
            (b & 0xff) as u8,
        ));
    }
    if segments[0] == 0x2002 {
        return is_public_v4(Ipv4Addr::new(
            (segments[1] >> 8) as u8,
            (segments[1] & 0xff) as u8,
            (segments[2] >> 8) as u8,
            (segments[2] & 0xff) as u8,
        ));
    }
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00 // unique local
        || (segments[0] & 0xffc0) == 0xfe80 // link-local
        || (segments[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
        || (segments[0] == 0x2001 && segments[1] == 0x0db8) // documentation
        || segments[0] == 0x0100 && segments[1..4] == [0, 0, 0]) // discard-only
}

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

/// The fetcher of the server: see the module documentation.
#[derive(Clone, Debug)]
pub struct SafeFetcher {
    /// Built on first use: making a client loads the system's trust roots (hundreds of small files), which
    /// cost start-up time and resident memory in instances that never fetch a client metadata document.
    client: Arc<OnceLock<reqwest::Client>>,
    timeout: Duration,
    allow_loopback: bool,
}

impl Default for SafeFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl SafeFetcher {
    /// The fetcher of the server.
    ///
    /// # Panics
    /// When the TLS stack cannot be initialised (the same condition under which the stdio bridge fails).
    pub fn new() -> Self {
        Self::build(FETCH_TIMEOUT, false)
    }

    /// For tests: also fetches `http://` URLs from loopback addresses (a local server stands in for the
    /// internet) and takes the timeout as an argument. Everything else stays locked down: redirects are
    /// refused, the size is limited, and any address that is not loopback must be public.
    pub fn for_tests(timeout: Duration) -> Self {
        Self::build(timeout, true)
    }

    fn build(timeout: Duration, allow_loopback: bool) -> Self {
        Self {
            client: Arc::new(OnceLock::new()),
            timeout,
            allow_loopback,
        }
    }

    fn client(&self) -> &reqwest::Client {
        self.client.get_or_init(|| {
            let mut builder = reqwest::Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .timeout(self.timeout)
                .connect_timeout(self.timeout)
                .user_agent(concat!(
                    "ferabido-cove/",
                    env!("CARGO_PKG_VERSION"),
                    " (client metadata)"
                ));
            if !self.allow_loopback {
                builder = builder.https_only(true).dns_resolver(Arc::new(PublicOnly));
            }
            builder
                .build()
                .expect("an HTTP client for client metadata documents")
        })
    }

    /// Whether the URL may be requested at all, before anything is sent.
    fn permitted(&self, url: &str) -> Result<Url, FetchFailure> {
        let url = Url::parse(url).map_err(|_| FetchFailure("not a URL"))?;
        let loopback = self.allow_loopback && url.scheme() == "http" && host_is_loopback(&url);
        if url.scheme() != "https" && !loopback {
            return Err(FetchFailure("not an https URL"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(FetchFailure("credentials in the URL"));
        }
        match url.host() {
            None => return Err(FetchFailure("no host")),
            Some(url::Host::Ipv4(ip)) if !loopback && !is_public_ip(IpAddr::V4(ip)) => {
                return Err(FetchFailure("a non-public address"));
            }
            Some(url::Host::Ipv6(ip)) if !loopback && !is_public_ip(IpAddr::V6(ip)) => {
                return Err(FetchFailure("a non-public address"));
            }
            Some(_) => {}
        }
        Ok(url)
    }

    async fn get(&self, url: &str) -> Result<FetchedDocument, FetchFailure> {
        let url = self.permitted(url)?;
        let mut response = self
            .client()
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    FetchFailure("timeout")
                } else if error.is_redirect() {
                    FetchFailure("redirect")
                } else {
                    FetchFailure("request failed")
                }
            })?;
        if response.status().is_redirection() {
            return Err(FetchFailure("redirect"));
        }
        if response.status() != reqwest::StatusCode::OK {
            return Err(FetchFailure("status is not 200"));
        }
        let json = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(|mime| mime.trim().to_ascii_lowercase())
            .is_some_and(|mime| mime == "application/json" || mime.ends_with("+json"));
        if !json {
            return Err(FetchFailure("content type is not JSON"));
        }
        if response
            .content_length()
            .is_some_and(|length| length > METADATA_DOCUMENT_MAX_BYTES as u64)
        {
            return Err(FetchFailure("document too large"));
        }
        let max_age = response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
            .and_then(max_age);
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| FetchFailure("body not received"))?
        {
            if body.len() + chunk.len() > METADATA_DOCUMENT_MAX_BYTES {
                return Err(FetchFailure("document too large"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(FetchedDocument { body, max_age })
    }
}

fn host_is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

/// The `max-age` of a `Cache-Control` header (`no-store` and `no-cache` count as none).
fn max_age(header: &str) -> Option<Duration> {
    let mut age = None;
    for directive in header.split(',').map(|part| part.trim().to_ascii_lowercase()) {
        if directive == "no-store" || directive == "no-cache" {
            return Some(Duration::ZERO);
        }
        if let Some(seconds) = directive.strip_prefix("max-age=") {
            age = seconds
                .trim_matches('"')
                .parse::<u64>()
                .ok()
                .map(Duration::from_secs);
        }
    }
    age
}

impl ClientMetadataFetcher for SafeFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedDocument, FetchFailure>> + Send + 'a>> {
        Box::pin(self.get(url))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// Answers every connection with `reply` and counts the connections.
    async fn serve(reply: Vec<u8>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/doc.json", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                counter.fetch_add(1, Ordering::SeqCst);
                let reply = reply.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 2048];
                    let _ = socket.read(&mut buffer).await;
                    let _ = socket.write_all(&reply).await;
                    // Stay open a while for the slow-server test.
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
        (url, hits)
    }

    fn json_reply(extra_headers: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn fetcher() -> SafeFetcher {
        SafeFetcher::for_tests(Duration::from_millis(800))
    }

    #[tokio::test]
    async fn a_document_is_fetched_with_its_cache_time() {
        let (url, hits) = serve(json_reply("Cache-Control: public, max-age=600\r\n", "{\"a\":1}")).await;
        let fetched = fetcher().fetch(&url).await.unwrap();
        assert_eq!(fetched.body, b"{\"a\":1}");
        assert_eq!(fetched.max_age, Some(Duration::from_secs(600)));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_redirect_is_a_failure_and_is_not_followed() {
        let (target, target_hits) = serve(json_reply("", "{}")).await;
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (url, hits) = serve(redirect.into_bytes()).await;
        assert_eq!(fetcher().fetch(&url).await.unwrap_err(), FetchFailure("redirect"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "the target was never asked"
        );
    }

    #[tokio::test]
    async fn oversized_wrongly_typed_and_failing_responses_are_refused() {
        let big = "x".repeat(METADATA_DOCUMENT_MAX_BYTES + 1);
        let (url, _) = serve(json_reply("", &big)).await;
        assert_eq!(
            fetcher().fetch(&url).await.unwrap_err(),
            FetchFailure("document too large")
        );
        // Without a Content-Length the size is counted while streaming.
        let chunked =
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{big}");
        let (url, _) = serve(chunked.into_bytes()).await;
        assert_eq!(
            fetcher().fetch(&url).await.unwrap_err(),
            FetchFailure("document too large")
        );
        let html =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        let (url, _) = serve(html.to_vec()).await;
        assert_eq!(
            fetcher().fetch(&url).await.unwrap_err(),
            FetchFailure("content type is not JSON")
        );
        let missing = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (url, _) = serve(missing.to_vec()).await;
        assert_eq!(
            fetcher().fetch(&url).await.unwrap_err(),
            FetchFailure("status is not 200")
        );
    }

    #[tokio::test]
    async fn a_server_that_never_answers_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/x", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _held = listener.accept().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let started = std::time::Instant::now();
        assert_eq!(fetcher().fetch(&url).await.unwrap_err(), FetchFailure("timeout"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn the_server_fetcher_never_connects_to_private_addresses() {
        // A local server that must never be asked.
        let (local, hits) = serve(json_reply("", "{}")).await;
        let port = local
            .rsplit_once(':')
            .unwrap()
            .1
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let fetcher = SafeFetcher::new();
        for url in [
            format!("https://127.0.0.1:{port}/doc.json"),
            format!("https://[::1]:{port}/doc.json"),
            format!("https://localhost:{port}/doc.json"),
            "https://10.1.2.3/doc.json".to_owned(),
            "https://172.16.0.1/doc.json".to_owned(),
            "https://192.168.1.1/doc.json".to_owned(),
            "https://169.254.169.254/latest/meta-data".to_owned(),
            "https://100.64.0.1/doc.json".to_owned(),
            "https://0.0.0.0/doc.json".to_owned(),
            "https://[fd00::1]/doc.json".to_owned(),
            "https://[fe80::1]/doc.json".to_owned(),
            "https://[::ffff:127.0.0.1]/doc.json".to_owned(),
            "https://[::ffff:10.0.0.1]/doc.json".to_owned(),
            "https://[64:ff9b::a00:1]/doc.json".to_owned(),
            "https://[2002:7f00:1::]/doc.json".to_owned(),
            // Plain HTTP, even to a public name, and a URL with credentials.
            format!("http://127.0.0.1:{port}/doc.json"),
            "http://example.com/doc.json".to_owned(),
            "https://user:pw@example.com/doc.json".to_owned(),
            "ftp://example.com/doc.json".to_owned(),
        ] {
            assert!(fetcher.fetch(&url).await.is_err(), "{url}");
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "no connection was made to the local server"
        );
    }

    #[test]
    fn public_addresses_are_told_from_special_ones() {
        for public in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "2a00:1450:4001::200e",
        ] {
            assert!(is_public_ip(public.parse().unwrap()), "{public}");
        }
        for special in [
            "0.0.0.0",
            "127.0.0.1",
            "127.1.2.3",
            "10.0.0.1",
            "172.16.5.5",
            "172.31.255.255",
            "192.168.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:192.168.1.1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:c0a8:101::",
            "100::1",
        ] {
            assert!(!is_public_ip(special.parse().unwrap()), "{special}");
        }
        // The edges of 172.16/12 and 100.64/10.
        assert!(is_public_ip("172.15.255.255".parse().unwrap()));
        assert!(is_public_ip("172.32.0.1".parse().unwrap()));
        assert!(is_public_ip("100.63.255.255".parse().unwrap()));
        assert!(is_public_ip("100.128.0.1".parse().unwrap()));
    }

    #[test]
    fn cache_control_is_read() {
        assert_eq!(max_age("max-age=60"), Some(Duration::from_secs(60)));
        assert_eq!(
            max_age("public, max-age=3600, immutable"),
            Some(Duration::from_secs(3600))
        );
        assert_eq!(max_age("no-store"), Some(Duration::ZERO));
        assert_eq!(max_age("public"), None);
        assert_eq!(max_age("max-age=abc"), None);
    }
}
