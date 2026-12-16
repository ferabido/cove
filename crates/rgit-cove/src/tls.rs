//! Built-in HTTPS (E14.6): TLS from certificate files with rustls (ring), HTTP/2 through ALPN, the
//! certificate re-read when the files change, and a plain-HTTP listener that redirects to HTTPS.
//!
//! - **Files.** `http.tls_cert_file` (PEM, the certificate chain, leaf first) and `http.tls_key_file`
//!   (PEM, PKCS#8, PKCS#1 or SEC1). Both or neither.
//! - **Renewal.** [`Certificates::reload_if_changed`] compares the modification times of both files;
//!   [`crate::http::Server`] calls it every `http.tls_reload_secs` while it serves. A tool that renews
//!   the files (certbot, lego, acme.sh, a Caddy-managed copy) is picked up without a restart; a new pair
//!   that does not load (a half-written file, a key that does not match) leaves the old one in use and is
//!   logged. New connections get the new certificate, open ones keep theirs.
//! - **ACME.** Not built in: no ACME client of pure Rust passes the licence and dependency policy yet
//!   (docs/dev/https.md). Use a tool of your choice that writes the files, or a reverse proxy.
//! - **Redirect.** `http.redirect_listen` answers every request with `308` to the HTTPS address
//!   ([`redirect_location`]).

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
#[allow(deprecated)]
// the ring provider without post-quantum key exchange: what the rest of the tree uses
use tokio_rustls::rustls::crypto::ring::default_provider;
use tokio_rustls::rustls::crypto::ring::sign::any_supported_type;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_rustls::rustls::server::{ClientHello, ResolvesServerCert};
use tokio_rustls::rustls::sign::CertifiedKey;

/// Why the certificate files could not be used.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// A file could not be read or holds no usable PEM.
    #[error("cannot read {}: {message}", .path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
    /// The key is of a kind rustls does not support.
    #[error("the key {} is not supported (RSA, ECDSA P-256 and P-384, Ed25519 keys are)", .0.display())]
    UnsupportedKey(PathBuf),
    /// The key does not belong to the certificate.
    #[error("the key {} does not match the certificate {}", .key.display(), .cert.display())]
    Mismatch {
        /// The certificate file.
        cert: PathBuf,
        /// The key file.
        key: PathBuf,
    },
}

/// The certificate of the server, replaceable while it runs. Also the resolver rustls asks.
pub struct Certificates {
    cert_path: PathBuf,
    key_path: PathBuf,
    current: RwLock<Arc<CertifiedKey>>,
    stamp: Mutex<Option<(SystemTime, SystemTime)>>,
}

impl fmt::Debug for Certificates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Certificates")
            .field("cert", &self.cert_path)
            .field("key", &self.key_path)
            .finish_non_exhaustive()
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn load(cert: &Path, key: &Path) -> Result<CertifiedKey, TlsError> {
    let read = |path: &Path, message: String| TlsError::Read {
        path: path.to_owned(),
        message,
    };
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| read(cert, e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| read(cert, e.to_string()))?;
    if chain.is_empty() {
        return Err(read(cert, "no certificate found".to_owned()));
    }
    let key_der = PrivateKeyDer::from_pem_file(key).map_err(|e| read(key, e.to_string()))?;
    let signing = any_supported_type(&key_der).map_err(|_| TlsError::UnsupportedKey(key.to_owned()))?;
    let certified = CertifiedKey::new(chain, signing);
    if certified.keys_match().is_err() {
        return Err(TlsError::Mismatch {
            cert: cert.to_owned(),
            key: key.to_owned(),
        });
    }
    Ok(certified)
}

impl Certificates {
    /// Loads the files.
    ///
    /// # Errors
    /// [`TlsError`] when a file is missing or damaged, or the key does not match.
    pub fn load(cert: &Path, key: &Path) -> Result<Arc<Self>, TlsError> {
        let certified = load(cert, key)?;
        Ok(Arc::new(Self {
            cert_path: cert.to_owned(),
            key_path: key.to_owned(),
            current: RwLock::new(Arc::new(certified)),
            stamp: Mutex::new(modified(cert).zip(modified(key))),
        }))
    }

    /// Reads the files again when either changed since the last read. Returns whether a new certificate is
    /// in use. A pair that does not load is an error and changes nothing.
    ///
    /// # Errors
    /// [`TlsError`] as [`Certificates::load`].
    pub fn reload_if_changed(&self) -> Result<bool, TlsError> {
        let now = modified(&self.cert_path).zip(modified(&self.key_path));
        let Ok(mut stamp) = self.stamp.lock() else {
            return Ok(false);
        };
        if now == *stamp {
            return Ok(false);
        }
        let certified = load(&self.cert_path, &self.key_path)?;
        if let Ok(mut current) = self.current.write() {
            *current = Arc::new(certified);
        }
        *stamp = now;
        Ok(true)
    }

    /// [`Certificates::acceptor`] for `map`.
    pub fn acceptor_of(this: &Arc<Self>) -> TlsAcceptor {
        this.acceptor()
    }

    /// The acceptor for connections: TLS 1.2 and 1.3, ALPN `h2` and `http/1.1`.
    #[allow(deprecated)] // see the import
    pub fn acceptor(self: &Arc<Self>) -> TlsAcceptor {
        let provider = Arc::new(default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("the ring provider supports the default protocol versions")
            .with_no_client_auth()
            .with_cert_resolver(self.clone());
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        TlsAcceptor::from(Arc::new(config))
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.current.read().ok().map(|current| current.clone())
    }
}

/// Where a plain-HTTP request is sent: `<base_url><path>` when the instance's URL is `https`, else the
/// same host on `https` with the port of the HTTPS listener (left out on 443).
pub fn redirect_location(
    base_url: Option<&str>,
    host: Option<&str>,
    https_port: u16,
    path_and_query: &str,
) -> String {
    if let Some(base) = base_url.map(|b| b.trim_end_matches('/'))
        && base.starts_with("https://")
    {
        return format!("{base}{path_and_query}");
    }
    let host = host.unwrap_or("localhost");
    let name = strip_port(host);
    if https_port == 443 {
        format!("https://{name}{path_and_query}")
    } else {
        format!("https://{name}:{https_port}{path_and_query}")
    }
}

fn strip_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        // `[::1]:80` or `[::1]`
        return match rest.find(']') {
            Some(end) => &host[..end + 2],
            None => host,
        };
    }
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

/// Serves the redirect on `listener` until `stop` completes.
pub async fn serve_redirect(
    listener: tokio::net::TcpListener,
    base_url: Option<String>,
    https_port: u16,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    use hyper::service::service_fn;
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use hyper_util::server::conn::auto;
    tokio::pin!(stop);
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            () = &mut stop => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                };
                let base = base_url.clone();
                tasks.spawn(async move {
                    let service = service_fn(move |request: http::Request<hyper::body::Incoming>| {
                        let base = base.clone();
                        async move {
                            let host = request
                                .headers()
                                .get(http::header::HOST)
                                .and_then(|h| h.to_str().ok())
                                .or_else(|| request.uri().authority().map(http::uri::Authority::as_str))
                                .map(str::to_owned);
                            let path = request
                                .uri()
                                .path_and_query()
                                .map_or("/", http::uri::PathAndQuery::as_str)
                                .to_owned();
                            let location = redirect_location(base.as_deref(), host.as_deref(), https_port, &path);
                            let response = http::Response::builder()
                                .status(http::StatusCode::PERMANENT_REDIRECT)
                                .header(http::header::LOCATION, location)
                                .header(http::header::CACHE_CONTROL, "no-store")
                                .body(String::new())
                                .unwrap_or_default();
                            Ok::<_, std::convert::Infallible>(response)
                        }
                    });
                    let _ = auto::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
    tasks.abort_all();
    Ok(())
}

/// The address a redirect listener should bind: as configured.
pub fn describe(addr: SocketAddr) -> String {
    format!("http://{addr} (redirects to https)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_redirect_goes_to_the_https_address() {
        assert_eq!(
            redirect_location(
                Some("https://git.example.org/"),
                Some("git.example.org:80"),
                443,
                "/a?b=1"
            ),
            "https://git.example.org/a?b=1"
        );
        assert_eq!(
            redirect_location(None, Some("git.example.org"), 443, "/x"),
            "https://git.example.org/x"
        );
        assert_eq!(
            redirect_location(Some("http://x"), Some("host:8080"), 8443, "/x"),
            "https://host:8443/x"
        );
        assert_eq!(
            redirect_location(None, Some("[::1]:8080"), 8443, "/"),
            "https://[::1]:8443/"
        );
    }
}
