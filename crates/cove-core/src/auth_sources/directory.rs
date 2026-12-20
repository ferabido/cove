//! The outgoing connections of the password sources: an LDAP directory (E04.13) and an SMTP server
//! (E04.16). `cove-core` speaks neither protocol itself (no LDAP or SMTP client in the services): the wiring
//! supplies an [`LdapConnector`] and an [`SmtpAuthenticator`] (`CtxBuilder::ldap_connector`,
//! `CtxBuilder::smtp_authenticator`); `ferabido-cove` has real ones (ldap3 and lettre with rustls, pure Rust, no
//! child process). Like the HTTP client, they reach internal addresses by default (directories are inside the
//! network) and refuse everything but public addresses with `auth.block_internal_addresses`.

use std::collections::BTreeMap;
use std::time::Duration;

use super::config::{LdapSecurity, SmtpSecurity};
use super::http::BoxFuture;

/// A failed operation at the directory or the mail server: unreachable, a TLS or protocol problem. The text
/// is for the log and the connection test; it never contains a password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryError(pub String);

impl std::fmt::Display for DirectoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DirectoryError {}

/// Where and how to connect to a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LdapEndpoint {
    /// Host name or address.
    pub host: String,
    /// Port (never 0 here).
    pub port: u16,
    /// How the connection is secured.
    pub security: LdapSecurity,
    /// Accept a certificate that does not verify.
    pub skip_verify: bool,
    /// An additional trusted certificate authority (PEM).
    pub ca_certificate: Option<String>,
    /// Connecting and every operation take at most this long.
    pub timeout: Duration,
}

/// How deep a search goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LdapScope {
    /// Only the entry named by the base.
    Base,
    /// The entry's direct children.
    OneLevel,
    /// The entry and everything below it.
    Subtree,
}

/// A search.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LdapSearch {
    /// The base DN.
    pub base: String,
    /// The depth.
    pub scope: LdapScope,
    /// The filter (RFC 4515).
    pub filter: String,
    /// The attributes to return.
    pub attributes: Vec<String>,
    /// At most this many entries (0: no limit of the client; the server's own limit still applies).
    pub size_limit: i32,
}

impl LdapSearch {
    /// A search with no size limit of the client.
    pub fn new(
        base: impl Into<String>,
        scope: LdapScope,
        filter: impl Into<String>,
        attributes: Vec<String>,
    ) -> Self {
        Self {
            base: base.into(),
            scope,
            filter: filter.into(),
            attributes,
            size_limit: 0,
        }
    }
}

/// An entry of a search result. Attribute names are in lowercase.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LdapEntry {
    /// The distinguished name.
    pub dn: String,
    /// Text values by attribute name (lowercase).
    pub attributes: BTreeMap<String, Vec<String>>,
    /// Values that are not text (`objectGUID`, `jpegPhoto`) by attribute name (lowercase).
    pub binary: BTreeMap<String, Vec<Vec<u8>>>,
}

impl LdapEntry {
    /// The first text value of an attribute (name in any case).
    pub fn first(&self, name: &str) -> Option<&str> {
        self.attributes
            .get(&name.to_ascii_lowercase())
            .and_then(|values| values.first())
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// All text values of an attribute.
    pub fn values(&self, name: &str) -> &[String] {
        self.attributes
            .get(&name.to_ascii_lowercase())
            .map_or(&[], Vec::as_slice)
    }

    /// The first non-text value of an attribute.
    pub fn first_binary(&self, name: &str) -> Option<&[u8]> {
        self.binary
            .get(&name.to_ascii_lowercase())
            .and_then(|values| values.first())
            .map(Vec::as_slice)
    }
}

/// Makes connections to directories.
pub trait LdapConnector: Send + Sync {
    /// Connects (and, as the endpoint asks, secures the connection with TLS). Nothing is bound yet.
    fn connect<'a>(
        &'a self,
        endpoint: &'a LdapEndpoint,
    ) -> BoxFuture<'a, Result<Box<dyn LdapSession>, DirectoryError>>;
}

/// An open connection to a directory.
pub trait LdapSession: Send {
    /// A simple bind. `Ok(true)`: accepted. `Ok(false)`: refused because of the credentials (invalid
    /// credentials). Any other refusal and every transport problem is an error. The caller never binds with
    /// an empty password (that would be an anonymous bind, which directories accept).
    fn bind<'a>(&'a mut self, dn: &'a str, password: &'a str) -> BoxFuture<'a, Result<bool, DirectoryError>>;

    /// Searches. An empty result is `Ok`; a base that does not exist is an empty result too.
    fn search<'a>(
        &'a mut self,
        search: &'a LdapSearch,
    ) -> BoxFuture<'a, Result<Vec<LdapEntry>, DirectoryError>>;
}

/// Where and how to log in at an SMTP server, and with what.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SmtpLogin {
    /// Host name.
    pub host: String,
    /// Port (never 0 here).
    pub port: u16,
    /// How the connection is secured.
    pub security: SmtpSecurity,
    /// Accept a certificate that does not verify.
    pub skip_verify: bool,
    /// The user name for `AUTH` (the person's address).
    pub user: String,
    /// The password; `None` only for a connection test, which does not log in.
    pub password: Option<String>,
    /// Connecting and every answer take at most this long.
    pub timeout: Duration,
}

impl std::fmt::Debug for SmtpLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpLogin")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .finish_non_exhaustive()
    }
}

/// What the SMTP server said to a login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SmtpAnswer {
    /// `AUTH` succeeded (or, without a password, the connection and the security setting work).
    Accepted,
    /// The server refused the credentials (535 and the like).
    Refused,
}

/// Logs in at SMTP servers.
pub trait SmtpAuthenticator: Send + Sync {
    /// Connects, secures the connection as asked, says `EHLO` and, with a password, logs in with `AUTH`
    /// (`PLAIN` or `LOGIN`). No message is sent. Unreachable, no TLS where TLS is asked, a server without
    /// `AUTH` and the like are errors.
    fn check<'a>(&'a self, login: &'a SmtpLogin) -> BoxFuture<'a, Result<SmtpAnswer, DirectoryError>>;
}
