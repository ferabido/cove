//! An OpenID Connect provider inside the test process (E04.12): discovery, JWKS, authorize, token,
//! userinfo and the GitHub-style `/user` endpoints, with claims and faults the test configures.
//!
//! ```no_run
//! # async fn example() {
//! use cove_test::oidc_provider::{Algorithm, TestOidcProvider};
//! let provider = TestOidcProvider::start(Algorithm::Es256).await;
//! provider.set_user(serde_json::json!({"sub": "u-1", "email": "ann@example.org", "email_verified": true}));
//! // issuer: provider.issuer(), client: provider.client_id() / provider.client_secret()
//! # }
//! ```
//!
//! The provider speaks plain HTTP on `127.0.0.1` (the instance's default lets outgoing requests go to such
//! addresses). A test follows the flow like a browser: it gets the redirect of `/user/oauth2/{id}` from the
//! instance, hands that URL to [`TestOidcProvider::authorize`], which answers with the callback URL the
//! provider would redirect to, and requests that URL from the instance.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64ct::{Base64UrlUnpadded, Encoding};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const RSA_KEY: &[u8] = include_bytes!("oidc_rsa_key.pk8");
const RSA_OTHER_KEY: &[u8] = include_bytes!("oidc_rsa_other_key.pk8");

/// The signature algorithm of the ID tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    /// ECDSA P-256 with SHA-256.
    Es256,
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    Rs256,
}

/// What the provider gets wrong on purpose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    /// Nothing.
    #[default]
    None,
    /// The ID token is signed with a key that is not in the key set (same key id).
    BadSignature,
    /// The ID token carries another nonce than the request had.
    WrongNonce,
    /// The ID token expired an hour ago.
    Expired,
    /// The ID token is for another client.
    WrongAudience,
    /// The ID token names another issuer.
    WrongIssuer,
    /// The ID token is signed `none`.
    AlgNone,
    /// The token endpoint refuses every code.
    TokenError,
    /// The ID token has HS256 and the client secret as key.
    Hs256,
}

#[derive(Default)]
struct State {
    user: Map<String, Value>,
    fault: Fault,
    claims_in_id_token: bool,
    codes: HashMap<String, Grant>,
    token_requests: u32,
    userinfo_requests: u32,
    jwks_requests: u32,
    discovery_requests: u32,
    github_emails: Value,
    last_token_form: Vec<(String, String)>,
    basic_only: bool,
}

#[derive(Clone)]
struct Grant {
    nonce: Option<String>,
    challenge: Option<String>,
    redirect_uri: String,
    scope: String,
}

enum Signer {
    Es(EcdsaKeyPair),
    Rs(RsaKeyPair),
}

/// The provider. Dropping it stops the server.
pub struct TestOidcProvider {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    algorithm: Algorithm,
    task: tokio::task::JoinHandle<()>,
}

const KEY_ID: &str = "test-key-1";
/// The client id the provider knows.
pub const CLIENT_ID: &str = "cove-test-client";
/// The client secret the provider knows.
pub const CLIENT_SECRET: &str = "cove-test-secret";

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn b64(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

fn random(n: usize) -> String {
    use ring::rand::SecureRandom;
    let mut bytes = vec![0u8; n];
    let _ = SystemRandom::new().fill(&mut bytes);
    b64(&bytes)
}

impl TestOidcProvider {
    /// Starts a provider on a free port.
    pub async fn start(algorithm: Algorithm) -> TestOidcProvider {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the test provider");
        let addr = listener.local_addr().expect("address");
        let state = Arc::new(Mutex::new(State {
            claims_in_id_token: true,
            github_emails: json!([]),
            ..State::default()
        }));
        let signer = Arc::new(make_signer(algorithm));
        let shared = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let state = shared.clone();
                let signer = signer.clone();
                tokio::spawn(async move {
                    let _ = serve(stream, addr, state, signer, algorithm).await;
                });
            }
        });
        TestOidcProvider {
            addr,
            state,
            algorithm,
            task,
        }
    }

    /// The issuer URL: `http://127.0.0.1:<port>`.
    pub fn issuer(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The client id of the registered client.
    pub fn client_id(&self) -> &'static str {
        CLIENT_ID
    }

    /// The client secret of the registered client.
    pub fn client_secret(&self) -> &'static str {
        CLIENT_SECRET
    }

    /// The signature algorithm.
    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    /// The claims of the person who signs in: `sub` and what else the test wants (`email`,
    /// `email_verified`, `preferred_username`, `name`, `groups`, `picture`).
    pub fn set_user(&self, claims: Value) {
        let Value::Object(map) = claims else {
            panic!("claims must be an object")
        };
        self.state.lock().expect("lock").user = map;
    }

    /// Makes the provider misbehave.
    pub fn set_fault(&self, fault: Fault) {
        self.state.lock().expect("lock").fault = fault;
    }

    /// Whether the ID token carries the profile claims (default) or only `sub` and the protocol claims, so
    /// the instance has to ask the userinfo endpoint.
    pub fn claims_in_id_token(&self, yes: bool) {
        self.state.lock().expect("lock").claims_in_id_token = yes;
    }

    /// The discovery document lists only `client_secret_basic` as token endpoint authentication.
    pub fn basic_auth_only(&self, yes: bool) {
        self.state.lock().expect("lock").basic_only = yes;
    }

    /// The answer of `/user/emails` (GitHub style).
    pub fn set_github_emails(&self, emails: Value) {
        self.state.lock().expect("lock").github_emails = emails;
    }

    /// How many token requests arrived.
    pub fn token_requests(&self) -> u32 {
        self.state.lock().expect("lock").token_requests
    }

    /// How many userinfo requests arrived.
    pub fn userinfo_requests(&self) -> u32 {
        self.state.lock().expect("lock").userinfo_requests
    }

    /// How many times the key set was fetched.
    pub fn jwks_requests(&self) -> u32 {
        self.state.lock().expect("lock").jwks_requests
    }

    /// How many times the discovery document was fetched.
    pub fn discovery_requests(&self) -> u32 {
        self.state.lock().expect("lock").discovery_requests
    }

    /// The form fields of the last token request.
    pub fn last_token_form(&self) -> Vec<(String, String)> {
        self.state.lock().expect("lock").last_token_form.clone()
    }

    /// The person agrees: `authorization_url` is the redirect of the instance; the result is the URL the
    /// provider sends the browser back to (a full URL on the instance).
    pub async fn authorize(&self, authorization_url: &str) -> String {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client");
        let response = client
            .get(authorization_url)
            .send()
            .await
            .expect("authorize request");
        assert_eq!(response.status().as_u16(), 302, "the provider redirects");
        response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .expect("location")
            .to_owned()
    }

    /// The query parameters of an authorization URL.
    pub fn query_of(url: &str) -> HashMap<String, String> {
        let query = url.split_once('?').map_or("", |(_, q)| q);
        parse_pairs(query).into_iter().collect()
    }
}

impl Drop for TestOidcProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn make_signer(algorithm: Algorithm) -> Signer {
    match algorithm {
        Algorithm::Es256 => {
            let rng = SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).expect("key");
            let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                .expect("pair");
            Signer::Es(pair)
        }
        Algorithm::Rs256 => Signer::Rs(RsaKeyPair::from_pkcs8(RSA_KEY).expect("rsa key")),
    }
}

fn jwks(signer: &Signer) -> Value {
    match signer {
        Signer::Es(pair) => {
            let public = pair.public_key().as_ref();
            json!({"keys": [{"kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": KEY_ID,
                "x": b64(&public[1..33]), "y": b64(&public[33..65])}]})
        }
        Signer::Rs(pair) => {
            let public = pair.public();
            let der = public.as_ref();
            let (n, e) = rsa_components(der);
            json!({"keys": [{"kty": "RSA", "alg": "RS256", "use": "sig", "kid": KEY_ID, "n": b64(&n), "e": b64(&e)}]})
        }
    }
}

/// The modulus and exponent of a DER `RSAPublicKey` (SEQUENCE of two INTEGERs).
fn rsa_components(der: &[u8]) -> (Vec<u8>, Vec<u8>) {
    fn read_len(data: &[u8], at: &mut usize) -> usize {
        let first = data[*at];
        *at += 1;
        if first < 0x80 {
            return first as usize;
        }
        let count = (first & 0x7f) as usize;
        let mut len = 0usize;
        for _ in 0..count {
            len = (len << 8) | data[*at] as usize;
            *at += 1;
        }
        len
    }
    fn read_int(data: &[u8], at: &mut usize) -> Vec<u8> {
        assert_eq!(data[*at], 0x02);
        *at += 1;
        let len = read_len(data, at);
        let mut bytes = data[*at..*at + len].to_vec();
        *at += len;
        while bytes.first() == Some(&0) && bytes.len() > 1 {
            bytes.remove(0);
        }
        bytes
    }
    let mut at = 0;
    assert_eq!(der[at], 0x30);
    at += 1;
    let _ = read_len(der, &mut at);
    let n = read_int(der, &mut at);
    let e = read_int(der, &mut at);
    (n, e)
}

fn sign(
    signer: &Signer,
    algorithm: Algorithm,
    fault: Fault,
    secret: &str,
    header: &Value,
    claims: &Value,
) -> String {
    let rng = SystemRandom::new();
    let mut header = header.clone();
    match fault {
        Fault::AlgNone => header["alg"] = json!("none"),
        Fault::Hs256 => header["alg"] = json!("HS256"),
        _ => {}
    }
    let input = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    if fault == Fault::AlgNone {
        return format!("{input}.");
    }
    if fault == Fault::Hs256 {
        // Not a real HMAC: a token that must be refused for its algorithm alone.
        return format!("{input}.{}", b64(secret.as_bytes()));
    }
    let signature = if fault == Fault::BadSignature {
        match algorithm {
            Algorithm::Es256 => {
                let pkcs8 =
                    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).expect("key");
                let other = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                    .expect("pair");
                other
                    .sign(&rng, input.as_bytes())
                    .expect("sign")
                    .as_ref()
                    .to_vec()
            }
            Algorithm::Rs256 => rsa_sign(
                &RsaKeyPair::from_pkcs8(RSA_OTHER_KEY).expect("rsa"),
                input.as_bytes(),
            ),
        }
    } else {
        match signer {
            Signer::Es(pair) => pair.sign(&rng, input.as_bytes()).expect("sign").as_ref().to_vec(),
            Signer::Rs(pair) => rsa_sign(pair, input.as_bytes()),
        }
    };
    format!("{input}.{}", b64(&signature))
}

fn rsa_sign(pair: &RsaKeyPair, message: &[u8]) -> Vec<u8> {
    let mut signature = vec![0u8; pair.public().modulus_len()];
    pair.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), message, &mut signature)
        .expect("rsa sign");
    signature
}

// ---- A small HTTP/1.1 server ---------------------------------------------------------------------------

struct Request {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn parse_pairs(text: &str) -> Vec<(String, String)> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(k), decode(v))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if data.len() > 64 * 1024 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    Some(Request {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        headers,
        body,
    })
}

async fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &str) {
    let reason = match status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        _ => "Not Found",
    };
    let mut text = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        text.push_str(&format!("{k}: {v}\r\n"));
    }
    text.push_str("\r\n");
    text.push_str(body);
    let _ = stream.write_all(text.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The token endpoint, without any waiting: the status and the JSON body.
fn token(
    state: &Mutex<State>,
    request: &Request,
    issuer: &str,
    signer: &Signer,
    algorithm: Algorithm,
) -> (u16, String) {
    let form = parse_pairs(&String::from_utf8_lossy(&request.body));
    let mut s = state.lock().expect("lock");
    s.token_requests += 1;
    s.last_token_form = form.clone();
    let field = |name: &str| form.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    // Client authentication: post or basic.
    let basic = request
        .headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|v| {
            use base64ct::Base64;
            Base64::decode_vec(v).ok().and_then(|b| String::from_utf8(b).ok())
        });
    let (id, secret) = match basic {
        Some(text) => {
            let (a, b) = text.split_once(':').unwrap_or((&text, ""));
            (decode(a), decode(b))
        }
        None => (
            field("client_id").unwrap_or_default(),
            field("client_secret").unwrap_or_default(),
        ),
    };
    let fail = |reason: &str| (400, json!({"error": reason}).to_string());
    if s.fault == Fault::TokenError || id != CLIENT_ID || secret != CLIENT_SECRET {
        return fail("invalid_client");
    }
    let Some(grant) = field("code").and_then(|c| s.codes.remove(&c)) else {
        return fail("invalid_grant");
    };
    if field("redirect_uri").as_deref() != Some(grant.redirect_uri.as_str()) {
        return fail("invalid_grant");
    }
    if let Some(challenge) = &grant.challenge {
        use ring::digest::{SHA256, digest};
        let verifier = field("code_verifier").unwrap_or_default();
        if b64(digest(&SHA256, verifier.as_bytes()).as_ref()) != *challenge {
            return fail("invalid_grant");
        }
    }
    let fault = s.fault;
    let user = s.user.clone();
    let in_token = s.claims_in_id_token;
    drop(s);
    let t = now();
    let mut claims = Map::new();
    if in_token {
        claims.extend(user.clone());
    } else if let Some(sub) = user.get("sub") {
        claims.insert("sub".into(), sub.clone());
    }
    claims.insert(
        "iss".into(),
        json!(if fault == Fault::WrongIssuer {
            "https://other.example"
        } else {
            issuer
        }),
    );
    claims.insert(
        "aud".into(),
        json!(if fault == Fault::WrongAudience {
            "someone-else"
        } else {
            CLIENT_ID
        }),
    );
    claims.insert("iat".into(), json!(t));
    claims.insert(
        "exp".into(),
        json!(if fault == Fault::Expired {
            t - 3600
        } else {
            t + 600
        }),
    );
    if let Some(nonce) = &grant.nonce {
        claims.insert(
            "nonce".into(),
            json!(if fault == Fault::WrongNonce {
                "not-the-nonce"
            } else {
                nonce.as_str()
            }),
        );
    }
    let header = json!({"alg": if algorithm == Algorithm::Es256 { "ES256" } else { "RS256" }, "typ": "JWT", "kid": KEY_ID});
    let id_token = sign(
        signer,
        algorithm,
        fault,
        CLIENT_SECRET,
        &header,
        &Value::Object(claims),
    );
    let body = json!({"access_token": format!("at-{}", random(12)), "token_type": "Bearer", "expires_in": 300,
        "id_token": id_token, "scope": grant.scope});
    (200, body.to_string())
}

async fn serve(
    mut stream: TcpStream,
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    signer: Arc<Signer>,
    algorithm: Algorithm,
) -> Option<()> {
    let request = read_request(&mut stream).await?;
    let issuer = format!("http://{addr}");
    let json_header = [("Content-Type", "application/json".to_owned())];
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/.well-known/openid-configuration") => {
            let basic_only = {
                let mut s = state.lock().expect("lock");
                s.discovery_requests += 1;
                s.basic_only
            };
            let methods = if basic_only {
                json!(["client_secret_basic"])
            } else {
                json!(["client_secret_post", "client_secret_basic"])
            };
            let alg = if algorithm == Algorithm::Es256 {
                "ES256"
            } else {
                "RS256"
            };
            let doc = json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "userinfo_endpoint": format!("{issuer}/userinfo"),
                "jwks_uri": format!("{issuer}/jwks"),
                "response_types_supported": ["code"],
                "id_token_signing_alg_values_supported": [alg],
                "token_endpoint_auth_methods_supported": methods,
                "code_challenge_methods_supported": ["S256"],
            });
            respond(&mut stream, 200, &json_header, &doc.to_string()).await;
        }
        ("GET", "/jwks") => {
            state.lock().expect("lock").jwks_requests += 1;
            respond(&mut stream, 200, &json_header, &jwks(&signer).to_string()).await;
        }
        ("GET", "/authorize") => {
            let q: HashMap<String, String> = parse_pairs(&request.query).into_iter().collect();
            let (Some(redirect), Some(state_param)) = (q.get("redirect_uri"), q.get("state")) else {
                respond(&mut stream, 400, &[], "bad request").await;
                return Some(());
            };
            if q.get("client_id").map(String::as_str) != Some(CLIENT_ID)
                || q.get("response_type").map(String::as_str) != Some("code")
            {
                respond(&mut stream, 400, &[], "unknown client").await;
                return Some(());
            }
            let code = random(18);
            state.lock().expect("lock").codes.insert(
                code.clone(),
                Grant {
                    nonce: q.get("nonce").cloned(),
                    challenge: q.get("code_challenge").cloned(),
                    redirect_uri: redirect.clone(),
                    scope: q.get("scope").cloned().unwrap_or_default(),
                },
            );
            let sep = if redirect.contains('?') { '&' } else { '?' };
            let location = format!(
                "{redirect}{sep}code={}&state={}",
                encode(&code),
                encode(state_param)
            );
            respond(&mut stream, 302, &[("Location", location)], "").await;
        }
        ("POST", "/token") => {
            let (status, body) = token(&state, &request, &issuer, &signer, algorithm);
            respond(&mut stream, status, &json_header, &body).await;
        }
        ("GET", "/userinfo" | "/user") => {
            let authorized = request
                .headers
                .get("authorization")
                .is_some_and(|v| v.starts_with("Bearer at-") || v.starts_with("token at-"));
            let user = {
                let mut s = state.lock().expect("lock");
                s.userinfo_requests += 1;
                Value::Object(s.user.clone())
            };
            if authorized {
                respond(&mut stream, 200, &json_header, &user.to_string()).await;
            } else {
                respond(&mut stream, 401, &json_header, "{}").await;
            }
        }
        ("GET", "/user/emails" | "/userinfo/emails") => {
            let emails = state.lock().expect("lock").github_emails.clone();
            respond(&mut stream, 200, &json_header, &emails.to_string()).await;
        }
        _ => respond(&mut stream, 404, &[], "not found").await,
    }
    Some(())
}
