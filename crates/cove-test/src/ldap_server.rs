//! An in-process LDAP directory for the tests of E04.13 (no container): bind, search with the usual filters,
//! `StartTLS` and `ldaps` (with a leaf certificate for `localhost` and `127.0.0.1` signed by a test authority a
//! client can be told to trust: [`TestLdapServer::certificate`]). It is a small model of a directory, not a real one:
//!
//! - entries are a DN, attributes (names compare without regard to case) and an optional password;
//! - a simple bind with the right password succeeds, a wrong one is `invalidCredentials`; **an empty DN with
//!   an empty password is an anonymous bind and succeeds**, like on real servers (the code under test must
//!   never send one for a person's login);
//! - searches: base, one level and subtree; filters `&`, `|`, `!`, equality (case-insensitive), presence,
//!   substring, `>=`, `<=`; the attribute list (`*`, `1.1`) and the size limit;
//! - anonymous searches can be refused ([`LdapOptions::allow_anonymous_search`]);
//! - every bind is logged ([`TestLdapServer::binds`]).
//!
//! ```no_run
//! # async fn example() {
//! let server = cove_test::ldap_server::TestLdapServer::start(Default::default()).await;
//! server.add("uid=ann,ou=people,dc=example,dc=org", &[("uid", &["ann"]), ("mail", &["ann@example.org"])], Some("secret"));
//! # }
//! ```

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use ldap3_proto::LdapCodec;
use ldap3_proto::proto::{
    LdapBindCred, LdapBindResponse, LdapExtendedResponse, LdapFilter, LdapMsg, LdapOp, LdapPartialAttribute,
    LdapResult, LdapResultCode, LdapSearchRequest, LdapSearchResultEntry, LdapSearchScope,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_util::codec::Framed;

const CA: &str = include_str!("ldap_test_ca.pem");
const CERT: &str = include_str!("ldap_test_cert.pem");
const KEY: &str = include_str!("ldap_test_key.pem");
const STARTTLS_OID: &str = "1.3.6.1.4.1.1466.20037";

/// How the server speaks TLS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TlsMode {
    /// Plain text only.
    #[default]
    None,
    /// Plain text, with the `StartTLS` operation offered.
    StartTls,
    /// TLS from the first byte (`ldaps`).
    Ldaps,
}

/// How the directory behaves.
#[derive(Clone, Debug)]
pub struct LdapOptions {
    /// TLS.
    pub tls: TlsMode,
    /// Whether a connection that is not bound (or bound anonymously) may search (default yes).
    pub allow_anonymous_search: bool,
}

impl Default for LdapOptions {
    fn default() -> Self {
        Self {
            tls: TlsMode::None,
            allow_anonymous_search: true,
        }
    }
}

/// An entry of the directory.
#[derive(Clone, Debug, Default)]
struct Entry {
    dn: String,
    attributes: BTreeMap<String, Vec<Vec<u8>>>,
    password: Option<String>,
}

/// One bind the server saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindRecord {
    /// The DN the client bound as.
    pub dn: String,
    /// Whether the password was empty.
    pub empty_password: bool,
    /// Whether the bind succeeded.
    pub ok: bool,
    /// Whether the connection was encrypted.
    pub tls: bool,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    binds: Vec<BindRecord>,
    searches: u64,
    connections: u64,
}

/// The running directory. It stops when dropped.
pub struct TestLdapServer {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
}

impl Drop for TestLdapServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A DN for comparison: no space around the commas, lowercase.
fn norm(dn: &str) -> String {
    dn.split(',')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(",")
        .to_lowercase()
}

fn is_below(dn: &str, base: &str) -> bool {
    let (dn, base) = (norm(dn), norm(base));
    base.is_empty() || dn == base || dn.ends_with(&format!(",{base}"))
}

fn is_child(dn: &str, base: &str) -> bool {
    let (dn, base) = (norm(dn), norm(base));
    match dn.split_once(',') {
        Some((_, parent)) => parent == base,
        None => base.is_empty(),
    }
}

fn values_of<'a>(entry: &'a Entry, name: &str) -> Vec<&'a [u8]> {
    if name.eq_ignore_ascii_case("dn") {
        return vec![entry.dn.as_bytes()];
    }
    entry
        .attributes
        .get(&name.to_ascii_lowercase())
        .map(|values| values.iter().map(Vec::as_slice).collect())
        .unwrap_or_default()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_lowercase()
}

fn matches(entry: &Entry, filter: &LdapFilter) -> bool {
    match filter {
        LdapFilter::And(parts) => parts.iter().all(|f| matches(entry, f)),
        LdapFilter::Or(parts) => parts.iter().any(|f| matches(entry, f)),
        LdapFilter::Not(inner) => !matches(entry, inner),
        // Every entry has an object class, even in this model.
        LdapFilter::Present(name) => {
            name.eq_ignore_ascii_case("objectclass") || !values_of(entry, name).is_empty()
        }
        LdapFilter::Equality(name, wanted) | LdapFilter::Approx(name, wanted) => {
            let wanted = norm_value(name, wanted);
            values_of(entry, name)
                .iter()
                .any(|v| norm_value(name, &text(v)) == wanted)
        }
        LdapFilter::GreaterOrEqual(name, wanted) => values_of(entry, name)
            .iter()
            .any(|v| text(v) >= wanted.to_lowercase()),
        LdapFilter::LessOrEqual(name, wanted) => values_of(entry, name)
            .iter()
            .any(|v| text(v) <= wanted.to_lowercase()),
        LdapFilter::Substring(name, sub) => values_of(entry, name).iter().any(|v| {
            let value = text(v);
            let mut rest = value.as_str();
            if let Some(initial) = &sub.initial {
                let initial = initial.to_lowercase();
                if !rest.starts_with(&initial) {
                    return false;
                }
                rest = &rest[initial.len()..];
            }
            for part in &sub.any {
                let part = part.to_lowercase();
                match rest.find(&part) {
                    Some(at) => rest = &rest[at + part.len()..],
                    None => return false,
                }
            }
            sub.final_
                .as_ref()
                .is_none_or(|last| rest.ends_with(&last.to_lowercase()))
        }),
        LdapFilter::Extensible(_) => false,
    }
}

fn norm_value(name: &str, value: &str) -> String {
    // DN-valued attributes compare as DNs.
    if name.eq_ignore_ascii_case("dn") || name.eq_ignore_ascii_case("member") {
        norm(value)
    } else {
        value.to_lowercase()
    }
}

#[allow(deprecated)]
fn acceptor() -> TlsAcceptor {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(CERT.as_bytes())
        .collect::<Result<_, _>>()
        .expect("the test certificate parses");
    let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).expect("the test key parses");
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the protocol versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("the test certificate fits its key");
    TlsAcceptor::from(Arc::new(config))
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

fn done(msgid: i32, code: LdapResultCode, message: &str) -> LdapMsg {
    LdapMsg {
        msgid,
        op: LdapOp::SearchResultDone(LdapResult {
            code,
            matcheddn: String::new(),
            message: message.to_owned(),
            referral: Vec::new(),
        }),
        ctrl: Vec::new(),
    }
}

fn result(code: LdapResultCode) -> LdapResult {
    LdapResult {
        code,
        matcheddn: String::new(),
        message: String::new(),
        referral: Vec::new(),
    }
}

struct Connection {
    state: Arc<Mutex<State>>,
    options: LdapOptions,
    acceptor: TlsAcceptor,
    tls: bool,
    /// Whether the last successful bind was not anonymous.
    authenticated: bool,
}

impl Connection {
    fn bind(&mut self, msgid: i32, dn: &str, cred: &LdapBindCred) -> LdapMsg {
        let password = match cred {
            LdapBindCred::Simple(password) => password.clone(),
            _ => {
                return LdapMsg {
                    msgid,
                    op: LdapOp::BindResponse(LdapBindResponse {
                        res: result(LdapResultCode::AuthMethodNotSupported),
                        saslcreds: None,
                    }),
                    ctrl: Vec::new(),
                };
            }
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let anonymous = dn.is_empty() && password.is_empty();
        let ok = anonymous
            || (!password.is_empty()
                && state
                    .entries
                    .iter()
                    .any(|e| norm(&e.dn) == norm(dn) && e.password.as_deref() == Some(password.as_str())));
        state.binds.push(BindRecord {
            dn: dn.to_owned(),
            empty_password: password.is_empty(),
            ok,
            tls: self.tls,
        });
        self.authenticated = ok && !anonymous;
        let code = if ok {
            LdapResultCode::Success
        } else {
            LdapResultCode::InvalidCredentials
        };
        LdapMsg {
            msgid,
            op: LdapOp::BindResponse(LdapBindResponse {
                res: result(code),
                saslcreds: None,
            }),
            ctrl: Vec::new(),
        }
    }

    fn search(&mut self, msgid: i32, request: &LdapSearchRequest) -> Vec<LdapMsg> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.searches += 1;
        if !self.authenticated && !self.options.allow_anonymous_search {
            return vec![done(msgid, LdapResultCode::InsufficentAccessRights, "bind first")];
        }
        if !state.entries.iter().any(|e| is_below(&e.dn, &request.base)) && !request.base.is_empty() {
            return vec![done(msgid, LdapResultCode::NoSuchObject, "")];
        }
        let mut out = Vec::new();
        let mut count = 0;
        let mut exceeded = false;
        for entry in &state.entries {
            let in_scope = match request.scope {
                LdapSearchScope::Base => norm(&entry.dn) == norm(&request.base),
                LdapSearchScope::OneLevel => is_child(&entry.dn, &request.base),
                LdapSearchScope::Subtree | LdapSearchScope::Children => is_below(&entry.dn, &request.base),
            };
            if !in_scope || !matches(entry, &request.filter) {
                continue;
            }
            if request.sizelimit > 0 && count >= request.sizelimit {
                exceeded = true;
                break;
            }
            count += 1;
            let all = request.attrs.is_empty() || request.attrs.iter().any(|a| a == "*");
            let attributes = entry
                .attributes
                .iter()
                .filter(|(name, _)| {
                    all || request
                        .attrs
                        .iter()
                        .any(|wanted| wanted.eq_ignore_ascii_case(name))
                })
                .filter(|_| !request.attrs.iter().any(|a| a == "1.1"))
                .map(|(name, values)| LdapPartialAttribute {
                    atype: name.clone(),
                    vals: values.clone(),
                })
                .collect();
            out.push(LdapMsg {
                msgid,
                op: LdapOp::SearchResultEntry(LdapSearchResultEntry {
                    dn: entry.dn.clone(),
                    attributes,
                }),
                ctrl: Vec::new(),
            });
        }
        out.push(if exceeded {
            done(msgid, LdapResultCode::SizeLimitExceeded, "")
        } else {
            done(msgid, LdapResultCode::Success, "")
        });
        out
    }
}

async fn serve(stream: TcpStream, mut connection: Connection) {
    let mut io: Box<dyn Io> = if connection.options.tls == TlsMode::Ldaps {
        match connection.acceptor.accept(stream).await {
            Ok(tls) => {
                connection.tls = true;
                Box::new(tls)
            }
            Err(_) => return,
        }
    } else {
        Box::new(stream)
    };
    let mut framed = Framed::new(io, LdapCodec::default());
    while let Some(Ok(message)) = framed.next().await {
        let msgid = message.msgid;
        match message.op {
            LdapOp::BindRequest(request) => {
                let reply = connection.bind(msgid, &request.dn, &request.cred);
                if framed.send(reply).await.is_err() {
                    return;
                }
            }
            LdapOp::SearchRequest(request) => {
                for reply in connection.search(msgid, &request) {
                    if framed.send(reply).await.is_err() {
                        return;
                    }
                }
            }
            LdapOp::ExtendedRequest(request)
                if request.name == STARTTLS_OID
                    && connection.options.tls == TlsMode::StartTls
                    && !connection.tls =>
            {
                let reply = LdapMsg {
                    msgid,
                    op: LdapOp::ExtendedResponse(LdapExtendedResponse {
                        res: result(LdapResultCode::Success),
                        name: Some(STARTTLS_OID.to_owned()),
                        value: None,
                    }),
                    ctrl: Vec::new(),
                };
                if framed.send(reply).await.is_err() {
                    return;
                }
                let parts = framed.into_parts();
                io = parts.io;
                match connection.acceptor.accept(io).await {
                    Ok(tls) => {
                        connection.tls = true;
                        connection.authenticated = false;
                        framed = Framed::new(Box::new(tls) as Box<dyn Io>, LdapCodec::default());
                    }
                    Err(_) => return,
                }
            }
            LdapOp::ExtendedRequest(_) => {
                let reply = LdapMsg {
                    msgid,
                    op: LdapOp::ExtendedResponse(LdapExtendedResponse {
                        res: result(LdapResultCode::ProtocolError),
                        name: None,
                        value: None,
                    }),
                    ctrl: Vec::new(),
                };
                if framed.send(reply).await.is_err() {
                    return;
                }
            }
            LdapOp::UnbindRequest => return,
            _ => {}
        }
    }
}

impl TestLdapServer {
    /// Starts a directory on a free port of `127.0.0.1`.
    pub async fn start(options: LdapOptions) -> TestLdapServer {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the LDAP test server");
        let addr = listener.local_addr().expect("the server's address");
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        let acceptor = acceptor();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                shared.lock().unwrap_or_else(|e| e.into_inner()).connections += 1;
                let connection = Connection {
                    state: Arc::clone(&shared),
                    options: options.clone(),
                    acceptor: acceptor.clone(),
                    tls: false,
                    authenticated: false,
                };
                tokio::spawn(serve(stream, connection));
            }
        });
        TestLdapServer { addr, state, task }
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The certificate authority (PEM) that signed the certificate the server presents with TLS: a client
    /// under test is told to trust it (`ca_certificate`).
    pub fn certificate(&self) -> &'static str {
        CA
    }

    /// Adds an entry (replacing one with the same DN). `password` is what a bind as this DN must send.
    pub fn add(&self, dn: &str, attributes: &[(&str, &[&str])], password: Option<&str>) {
        let mut entry = Entry {
            dn: dn.to_owned(),
            password: password.map(str::to_owned),
            ..Default::default()
        };
        for (name, values) in attributes {
            entry.attributes.insert(
                name.to_ascii_lowercase(),
                values.iter().map(|v| v.as_bytes().to_vec()).collect(),
            );
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.retain(|e| norm(&e.dn) != norm(dn));
        state.entries.push(entry);
    }

    /// Sets a binary attribute of an entry (`objectGUID`, `jpegPhoto`).
    pub fn set_binary(&self, dn: &str, name: &str, value: &[u8]) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.iter_mut().find(|e| norm(&e.dn) == norm(dn)) {
            entry
                .attributes
                .insert(name.to_ascii_lowercase(), vec![value.to_vec()]);
        }
    }

    /// Replaces the values of an attribute (an empty list removes the attribute).
    pub fn set_attribute(&self, dn: &str, name: &str, values: &[&str]) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.iter_mut().find(|e| norm(&e.dn) == norm(dn)) {
            if values.is_empty() {
                entry.attributes.remove(&name.to_ascii_lowercase());
            } else {
                entry.attributes.insert(
                    name.to_ascii_lowercase(),
                    values.iter().map(|v| v.as_bytes().to_vec()).collect(),
                );
            }
        }
    }

    /// Changes the password of an entry.
    pub fn set_password(&self, dn: &str, password: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.iter_mut().find(|e| norm(&e.dn) == norm(dn)) {
            entry.password = Some(password.to_owned());
        }
    }

    /// Removes an entry. Returns whether it existed.
    pub fn remove(&self, dn: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let before = state.entries.len();
        state.entries.retain(|e| norm(&e.dn) != norm(dn));
        state.entries.len() != before
    }

    /// Removes every entry.
    pub fn clear(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .clear();
    }

    /// Every bind seen so far, oldest first.
    pub fn binds(&self) -> Vec<BindRecord> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).binds.clone()
    }

    /// How many searches were made.
    pub fn searches(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).searches
    }

    /// How many connections were made.
    pub fn connections(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).connections
    }
}
