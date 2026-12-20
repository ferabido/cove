//! The LDAP and SMTP clients of the authentication sources (E04.13, E04.16): `ldap3` and `lettre` with
//! rustls (ring), pure Rust, no child process, no OpenSSL.
//!
//! Directories and mail servers are usually *inside* the network, so internal addresses are reachable by
//! default. `auth.block_internal_addresses` makes both refuse a host that is, or resolves to, a loopback,
//! private, link-local or otherwise non-public address; the LDAP connection is then made to exactly the
//! address that was checked.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use cove_core::auth_sources::{
    BoxFuture, DirectoryError, LdapConnector, LdapEndpoint, LdapEntry, LdapScope, LdapSearch, LdapSecurity,
    LdapSession, SmtpAnswer, SmtpAuthenticator, SmtpLogin, SmtpSecurity,
};
use ldap3::adapters::{Adapter, EntriesOnly, PagedResults};
use ldap3::{Ldap, LdapConnAsync, LdapConnSettings, Scope, SearchEntry, SearchOptions};
use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

use crate::client_metadata::is_public_ip;

/// The size of the pages of a search without a limit.
const PAGE_SIZE: i32 = 500;
/// Result codes the sessions interpret.
const RC_SUCCESS: u32 = 0;
const RC_SIZE_LIMIT: u32 = 4;
const RC_NO_SUCH_OBJECT: u32 = 32;
const RC_INVALID_DN_SYNTAX: u32 = 34;
const RC_INVALID_CREDENTIALS: u32 = 49;

fn failure(what: &str, error: impl std::fmt::Display) -> DirectoryError {
    // The text of a library error holds no password: bind passwords are arguments, never part of messages.
    let text: String = error
        .to_string()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    DirectoryError(format!("{what}: {text}"))
}

/// Resolves `host` and refuses it unless every address is public; returns the address to connect to.
async fn public_address(host: &str, port: u16) -> Result<SocketAddr, DirectoryError> {
    let found: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| failure("the host does not resolve", e))?
        .collect();
    if found.is_empty() || found.iter().any(|addr| !is_public_ip(addr.ip())) {
        return Err(DirectoryError(
            "a non-public address (auth.block_internal_addresses)".into(),
        ));
    }
    Ok(found[0])
}

/// The TLS configuration: the system's roots, plus the given certificate authority.
#[allow(deprecated)] // the ring provider of rustls without post-quantum key exchange: what the rest of the tree uses
fn tls_config(ca_pem: Option<&str>) -> Result<ClientConfig, DirectoryError> {
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for certificate in native.certs {
        // A root the library cannot parse is skipped, like everywhere else.
        let _ = roots.add(certificate);
    }
    if let Some(pem) = ca_pem {
        let mut added = 0;
        for certificate in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            let certificate = certificate.map_err(|e| failure("the CA certificate is not valid", e))?;
            roots
                .add(certificate)
                .map_err(|e| failure("the CA certificate is not valid", e))?;
            added += 1;
        }
        if added == 0 {
            return Err(DirectoryError("the CA certificate holds no certificate".into()));
        }
    }
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| failure("TLS is not available", e))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// The server's [`LdapConnector`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Ldap3Connector {
    block_internal: bool,
}

impl Ldap3Connector {
    /// A connector; `block_internal` is the setting `auth.block_internal_addresses`.
    pub fn new(block_internal: bool) -> Self {
        Self { block_internal }
    }

    async fn open(&self, endpoint: &LdapEndpoint) -> Result<Box<dyn LdapSession>, DirectoryError> {
        let scheme = if endpoint.security == LdapSecurity::Ldaps {
            "ldaps"
        } else {
            "ldap"
        };
        let host = if endpoint.host.contains(':') && !endpoint.host.starts_with('[') {
            format!("[{}]", endpoint.host)
        } else {
            endpoint.host.clone()
        };
        let url = format!("{scheme}://{host}:{}", endpoint.port);
        let mut settings = LdapConnSettings::new()
            .set_conn_timeout(endpoint.timeout)
            .set_starttls(endpoint.security == LdapSecurity::StartTls);
        if endpoint.security != LdapSecurity::None {
            if endpoint.skip_verify {
                settings = settings.set_no_tls_verify(true);
            } else {
                settings = settings.set_config(Arc::new(tls_config(endpoint.ca_certificate.as_deref())?));
            }
        }
        if self.block_internal {
            let address = public_address(&endpoint.host, endpoint.port).await?;
            let stream = tokio::time::timeout(endpoint.timeout, tokio::net::TcpStream::connect(address))
                .await
                .map_err(|_| DirectoryError("connecting took too long".into()))?
                .map_err(|e| failure("cannot connect", e))?;
            let stream = stream.into_std().map_err(|e| failure("cannot connect", e))?;
            settings = settings.set_std_stream(ldap3::StdStream::Tcp(stream));
        }
        let (connection, ldap) = LdapConnAsync::with_settings(settings, &url)
            .await
            .map_err(|e| failure("cannot connect", e))?;
        ldap3::drive!(connection);
        Ok(Box::new(Ldap3Session {
            ldap,
            timeout: endpoint.timeout,
        }))
    }
}

impl LdapConnector for Ldap3Connector {
    fn connect<'a>(
        &'a self,
        endpoint: &'a LdapEndpoint,
    ) -> BoxFuture<'a, Result<Box<dyn LdapSession>, DirectoryError>> {
        Box::pin(self.open(endpoint))
    }
}

struct Ldap3Session {
    ldap: Ldap,
    timeout: Duration,
}

fn entry_of(entry: SearchEntry) -> LdapEntry {
    let lower = |name: String| name.to_ascii_lowercase();
    LdapEntry {
        dn: entry.dn,
        attributes: entry.attrs.into_iter().map(|(k, v)| (lower(k), v)).collect(),
        binary: entry.bin_attrs.into_iter().map(|(k, v)| (lower(k), v)).collect(),
    }
}

impl Ldap3Session {
    async fn do_bind(&mut self, dn: &str, password: &str) -> Result<bool, DirectoryError> {
        let result = self
            .ldap
            .with_timeout(self.timeout)
            .simple_bind(dn, password)
            .await
            .map_err(|e| failure("the bind failed", e))?;
        match result.rc {
            RC_SUCCESS => Ok(true),
            RC_INVALID_CREDENTIALS | RC_NO_SUCH_OBJECT | RC_INVALID_DN_SYNTAX => Ok(false),
            other => Err(DirectoryError(format!(
                "the directory refused the bind (result code {other})"
            ))),
        }
    }

    async fn do_search(&mut self, search: &LdapSearch) -> Result<Vec<LdapEntry>, DirectoryError> {
        let scope = match search.scope {
            LdapScope::Base => Scope::Base,
            LdapScope::OneLevel => Scope::OneLevel,
            LdapScope::Subtree => Scope::Subtree,
        };
        let attributes: Vec<&str> = search.attributes.iter().map(String::as_str).collect();
        let mut options = SearchOptions::new();
        if search.size_limit > 0 {
            options = options.sizelimit(search.size_limit);
        }
        self.ldap.with_timeout(self.timeout).with_search_options(options);
        let mut entries = Vec::new();
        let result = if search.size_limit == 0 && search.scope != LdapScope::Base {
            // No limit: in pages, so a directory with a size limit (Active Directory: 1000) is read whole.
            let adapters: Vec<Box<dyn Adapter<'_, &str, Vec<&str>>>> = vec![
                Box::new(EntriesOnly::new()),
                Box::new(PagedResults::new(PAGE_SIZE)),
            ];
            let mut stream = self
                .ldap
                .streaming_search_with(adapters, &search.base, scope, &search.filter, attributes)
                .await
                .map_err(|e| failure("the search failed", e))?;
            loop {
                match stream.next().await {
                    Ok(Some(entry)) => entries.push(entry_of(SearchEntry::construct(entry))),
                    Ok(None) => break,
                    Err(e) => return Err(failure("the search failed", e)),
                }
            }
            stream.finish().await
        } else {
            let (found, result) = self
                .ldap
                .search(&search.base, scope, &search.filter, attributes)
                .await
                .map_err(|e| failure("the search failed", e))?
                .success_or_size_limit()?;
            entries.extend(found.into_iter().map(|e| entry_of(SearchEntry::construct(e))));
            result
        };
        match result.rc {
            RC_SUCCESS | RC_SIZE_LIMIT => Ok(entries),
            RC_NO_SUCH_OBJECT => Ok(Vec::new()),
            other => Err(DirectoryError(format!(
                "the search was refused (result code {other})"
            ))),
        }
    }
}

trait SizeLimited {
    fn success_or_size_limit(self) -> Result<(Vec<ldap3::ResultEntry>, ldap3::LdapResult), DirectoryError>;
}

impl SizeLimited for ldap3::SearchResult {
    fn success_or_size_limit(self) -> Result<(Vec<ldap3::ResultEntry>, ldap3::LdapResult), DirectoryError> {
        // A search the client limited ends with "size limit exceeded" and still returns its entries.
        Ok((self.0, self.1))
    }
}

impl LdapSession for Ldap3Session {
    fn bind<'a>(&'a mut self, dn: &'a str, password: &'a str) -> BoxFuture<'a, Result<bool, DirectoryError>> {
        Box::pin(self.do_bind(dn, password))
    }

    fn search<'a>(
        &'a mut self,
        search: &'a LdapSearch,
    ) -> BoxFuture<'a, Result<Vec<LdapEntry>, DirectoryError>> {
        Box::pin(self.do_search(search))
    }
}

/// The server's [`SmtpAuthenticator`], on lettre (through `cove-mail`).
#[derive(Clone, Copy, Debug, Default)]
pub struct LettreSmtpAuth {
    block_internal: bool,
}

impl LettreSmtpAuth {
    /// An authenticator; `block_internal` is the setting `auth.block_internal_addresses`.
    pub fn new(block_internal: bool) -> Self {
        Self { block_internal }
    }

    async fn run(&self, login: &SmtpLogin) -> Result<SmtpAnswer, DirectoryError> {
        if self.block_internal {
            public_address(&login.host, login.port).await?;
        }
        let mut settings = cove_mail::SmtpSettings::new(login.host.clone());
        settings.port = login.port;
        settings.security = match login.security {
            SmtpSecurity::StartTls => cove_mail::Security::StartTls,
            SmtpSecurity::Tls => cove_mail::Security::Tls,
            SmtpSecurity::None => cove_mail::Security::None,
        };
        settings.accept_invalid_certs = login.skip_verify;
        settings.timeout = login.timeout;
        settings.credentials = login
            .password
            .as_ref()
            .map(|password| (login.user.clone(), cove_mail::Secret::new(password.clone())));
        match cove_mail::check_login(&settings).await {
            Ok(cove_mail::LoginAnswer::Accepted) => Ok(SmtpAnswer::Accepted),
            Ok(cove_mail::LoginAnswer::Refused) => Ok(SmtpAnswer::Refused),
            Err(error) => Err(DirectoryError(error.to_string())),
        }
    }
}

impl SmtpAuthenticator for LettreSmtpAuth {
    fn check<'a>(&'a self, login: &'a SmtpLogin) -> BoxFuture<'a, Result<SmtpAnswer, DirectoryError>> {
        Box::pin(self.run(login))
    }
}
