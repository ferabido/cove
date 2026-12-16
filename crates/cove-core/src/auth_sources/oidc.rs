//! The OpenID Connect and OAuth2 sign-in (E04.12): authorization code flow with PKCE, `state` and `nonce`,
//! ID token verification (RS256 and ES256 against the provider's key set, which is cached), the userinfo
//! endpoint, and plain OAuth2 for GitHub and providers without discovery.
//!
//! Protocol rules, in the order the flow meets them:
//!
//! 1. [`begin_external_login`] / [`begin_external_link`] make a random `state`, `nonce`, PKCE verifier and a
//!    browser binding value; the database keeps their hashes (`external_login_states`, ten minutes) and the
//!    caller puts the binding into a cookie. The answer is the provider's authorization URL.
//! 2. [`complete_external_login`] takes the state **once** (a replayed callback finds nothing), requires the
//!    binding cookie of the same browser, exchanges the code (with the PKCE verifier, over the server's HTTP
//!    client), verifies the ID token (algorithm in {RS256, ES256}, signature, `iss`, `aud`/`azp`, `exp`,
//!    `iat`, `nonce`) and builds an [`ExternalProfile`] from its claims and the userinfo endpoint.
//! 3. The shared pipeline of `identity` finds or creates the account; for a sign-in the session starts.

use std::net::IpAddr;
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::auth_sources::{self as store, NewState, SourceRow};
use cove_store::ids::UserId;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use super::config::{OidcConfig, Resolved as Endpoints, SourceConfig};
use super::http::{HttpRequest, HttpResponse};
use super::identity::{self, ExternalProfile};
use super::load_config;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::security_log::{self, NewEntry, Outcome, kinds};
use crate::sessions::{self, SignInStep, SignedIn};
use crate::twofa::PendingSignIn;
use crate::users::{self, UserRef};

/// A redirect to the provider stays valid this long.
pub const STATE_LIFETIME: Duration = Duration::from_secs(10 * 60);
const DISCOVERY_TTL: Duration = Duration::from_secs(60 * 60);
const JWKS_TTL: Duration = Duration::from_secs(10 * 60);
/// An unknown key id does not make the server refetch the key set more often than this.
const JWKS_MIN_REFETCH: Duration = Duration::from_secs(30);
/// How far clocks of provider and instance may differ.
const LEEWAY_SECS: i64 = 120;
/// The largest picture the avatar sync takes.
const PICTURE_MAX_BYTES: usize = 1024 * 1024;

/// The path the provider redirects back to for source `id`.
pub fn callback_path(id: i64) -> String {
    format!("/user/oauth2/{id}/callback")
}

/// A random URL-safe value of `bytes` bytes.
fn random(bytes: usize) -> Result<String, Error> {
    let mut buffer = vec![0u8; bytes];
    SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| Error::Internal)?;
    Ok(Base64UrlUnpadded::encode_string(&buffer))
}

fn sha_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// A path of this site: one leading `/`, not `//` or `/\`, no control characters or blanks.
fn local_path(target: &str) -> String {
    if target.starts_with('/')
        && !target.starts_with("//")
        && !target.starts_with("/\\")
        && target.len() <= 2048
        && !target.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        target.to_owned()
    } else {
        "/".to_owned()
    }
}

/// Where to send the browser, and the value its cookie must carry back.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExternalLoginStart {
    /// The provider's authorization URL.
    pub redirect_url: String,
    /// A secret for a cookie of this browser (`HttpOnly`, short lived): [`complete_external_login`] needs
    /// it again. It binds the callback to the browser that started the flow.
    pub binding: String,
}

#[derive(Clone, Copy)]
enum Purpose {
    SignIn,
    Link(UserId),
}

async fn enabled_oidc(ctx: &Ctx, id: i64) -> Result<(SourceRow, OidcConfig), Error> {
    let row = store::get_source(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    if !row.enabled {
        return Err(Error::NotFound);
    }
    match load_config(ctx, &row).await? {
        SourceConfig::Oidc(config) => Ok((row, config)),
        _ => Err(Error::NotFound),
    }
}

/// Starts a sign-in through source `source`: the redirect to the provider. `redirect_to` is the local path
/// to return to afterwards.
///
/// Errors: `NotFound` (no such enabled OpenID Connect source), `Conflict` with
/// [`codes::PROVIDER_UNAVAILABLE`] or [`codes::NO_HTTP_CLIENT`].
pub async fn begin_external_login(
    ctx: &Ctx,
    source: i64,
    redirect_to: &str,
) -> Result<ExternalLoginStart, Error> {
    begin(ctx, source, Purpose::SignIn, redirect_to).await
}

/// Starts linking the acting user's account to an identity at source `source`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`, `Conflict` as [`begin_external_login`].
pub async fn begin_external_link(
    ctx: &Ctx,
    actor: &Actor,
    source: i64,
    redirect_to: &str,
) -> Result<ExternalLoginStart, Error> {
    let user = actor.user_id().ok_or(match actor {
        Actor::Anonymous => Error::Unauthenticated,
        _ => Error::Forbidden,
    })?;
    begin(ctx, source, Purpose::Link(user), redirect_to).await
}

async fn begin(
    ctx: &Ctx,
    source: i64,
    purpose: Purpose,
    redirect_to: &str,
) -> Result<ExternalLoginStart, Error> {
    let (row, config) = enabled_oidc(ctx, source).await?;
    let endpoints = config.resolve();
    let authorization = if endpoints.openid {
        let doc = discover(ctx, &row, &endpoints, false).await?;
        doc.authorization_endpoint
    } else {
        endpoints
            .authorization_endpoint
            .clone()
            .ok_or(Error::conflict(codes::PROVIDER_UNAVAILABLE))?
    };
    let state = random(32)?;
    let nonce = random(32)?;
    let verifier = random(32)?;
    let binding = random(32)?;
    let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
    let redirect_uri = format!("{}{}", ctx.base_url(), callback_path(row.id));

    let mut url = Url::parse(&authorization).map_err(|_| Error::conflict(codes::PROVIDER_UNAVAILABLE))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", &endpoints.scopes.join(" "))
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    if endpoints.openid {
        url.query_pairs_mut().append_pair("nonce", &nonce);
    }

    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    store::delete_expired_states(&mut tx, now).await?;
    store::insert_state(
        &mut tx,
        &NewState {
            state_hash: &sha_hex(&state),
            binding_hash: &sha_hex(&binding),
            source_id: row.id,
            nonce: &nonce,
            code_verifier: &verifier,
            purpose: match purpose {
                Purpose::SignIn => "sign_in",
                Purpose::Link(_) => "link",
            },
            user_id: match purpose {
                Purpose::SignIn => None,
                Purpose::Link(user) => Some(user),
            },
            redirect_to: &local_path(redirect_to),
            now,
            expires_at: now.checked_add(STATE_LIFETIME).ok_or(Error::Internal)?,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(ExternalLoginStart {
        redirect_url: url.to_string(),
        binding,
    })
}

/// Deletes the pending redirects that ended. Returns how many went. Administrators' maintenance and the
/// purge job call it; every [`begin_external_login`] also cleans up.
pub async fn purge_login_states(ctx: &Ctx, actor: &Actor) -> Result<u64, Error> {
    crate::instance::administer(actor, crate::actor::Access::Write)?;
    let mut tx = ctx.store().write().await?;
    let count = store::delete_expired_states(&mut tx, ctx.now()).await?;
    tx.commit().await?;
    Ok(count)
}

// ---- The callback --------------------------------------------------------------------------------------

/// The parameters of the provider's redirect back, and what the request knows about the browser.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CompleteExternal {
    /// The `state` query parameter.
    pub state: String,
    /// The `code` query parameter.
    pub code: Option<String>,
    /// The `error` query parameter (the provider refused or the user cancelled).
    pub error: Option<String>,
    /// The value of the browser's binding cookie.
    pub binding: String,
    /// The client address, for the session.
    pub client: Option<IpAddr>,
    /// The `User-Agent` header.
    pub user_agent: Option<String>,
    /// The session value the browser presented (ended by the sign-in).
    pub previous: Option<String>,
    /// The user signed in at the callback (for a link, it must be the user who started it).
    pub signed_in_user: Option<UserId>,
}

impl CompleteExternal {
    /// A callback with `state`, `code` and the browser's binding value.
    pub fn new(state: impl Into<String>, code: Option<String>, binding: impl Into<String>) -> Self {
        Self {
            state: state.into(),
            code,
            error: None,
            binding: binding.into(),
            client: None,
            user_agent: None,
            previous: None,
            signed_in_user: None,
        }
    }
}

/// How a callback ended.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExternalLoginOutcome {
    /// The person is signed in: set the session cookie and go to `redirect_to`.
    SignedIn {
        /// The new session.
        signed_in: Box<SignedIn>,
        /// Where to go (a local path).
        redirect_to: String,
        /// The account was created by this sign-in.
        created: bool,
    },
    /// The provider vouched for the person, who has a second factor and the instance asks for it for
    /// sign-ins through sources (`two_factor_external`, E04.17): set the pending cookie and send them to the
    /// second-factor page; [`sessions::complete_second_factor`] finishes the sign-in.
    SecondFactor {
        /// The pending sign-in (its secret value goes into a cookie).
        pending: PendingSignIn,
        /// Where to go afterwards (a local path).
        redirect_to: String,
    },
    /// The account was linked to the identity: go back to `redirect_to`.
    Linked {
        /// Where to go (a local path).
        redirect_to: String,
        /// The source's name.
        source: String,
    },
}

/// Finishes a sign-in or a link: the provider's redirect back to the instance.
///
/// Errors: `Unauthenticated` (unknown, used or expired state, another browser, the provider refused, bad
/// code, ID token that does not verify: all alike, the cause is logged), `Forbidden` (disabled account),
/// `Conflict` with [`codes::PROVIDER_UNAVAILABLE`], [`codes::NO_HTTP_CLIENT`], [`codes::GROUP_REQUIRED`],
/// [`codes::AWAITING_APPROVAL`], [`codes::REGISTRATION_NOT_ALLOWED`], [`codes::EMAIL_NOT_VERIFIED`],
/// [`codes::EMAIL_TAKEN`], [`codes::IDENTITY_TAKEN`], [`codes::IDENTITY_EXISTS`].
pub async fn complete_external_login(
    ctx: &Ctx,
    input: CompleteExternal,
) -> Result<ExternalLoginOutcome, Error> {
    let refused = |reason: &'static str| async move {
        tracing::info!(reason, "an external sign-in was refused");
        security_log::record(
            ctx,
            &Actor::Anonymous,
            NewEntry::new(kinds::SIGN_IN)
                .outcome(Outcome::Failed)
                .detail("reason", reason)
                .detail("step", "external"),
        )
        .await;
        Error::Unauthenticated
    };

    // The state is used up here, whatever happens next: a callback works once.
    let now = ctx.now();
    let state = {
        let mut tx = ctx.store().write().await?;
        let state = store::take_state(&mut tx, &sha_hex(&input.state)).await?;
        tx.commit().await?;
        state
    };
    let Some(state) = state else {
        return Err(refused("unknown_state").await);
    };
    if state.expires_at <= now {
        return Err(refused("state_expired").await);
    }
    let binding_ok: bool = sha_hex(&input.binding)
        .as_bytes()
        .ct_eq(state.binding_hash.as_bytes())
        .into();
    if !binding_ok {
        return Err(refused("wrong_browser").await);
    }
    if input.error.is_some() {
        return Err(refused("provider_error").await);
    }
    let Some(code) = input.code.as_deref().filter(|c| !c.is_empty()) else {
        return Err(refused("no_code").await);
    };
    let (row, config) = match enabled_oidc(ctx, state.source_id).await {
        Ok(found) => found,
        Err(_) => return Err(refused("source_gone").await),
    };
    let profile = match fetch_profile(ctx, &row, &config, code, &state.code_verifier, &state.nonce).await {
        Ok(profile) => profile,
        Err(Failure::Unavailable) => return Err(Error::conflict(codes::PROVIDER_UNAVAILABLE)),
        Err(Failure::NoClient) => return Err(Error::conflict(codes::NO_HTTP_CLIENT)),
        Err(Failure::Rejected(reason)) => return Err(refused(reason).await),
    };

    match state.purpose.as_str() {
        "link" => {
            let user = state.user_id.ok_or(Error::Internal)?;
            if input.signed_in_user != Some(user) {
                return Err(refused("wrong_user").await);
            }
            identity::link(ctx, &row, user, &profile).await?;
            Ok(ExternalLoginOutcome::Linked {
                redirect_to: state.redirect_to,
                source: row.name,
            })
        }
        _ => {
            let result = identity::finish_sign_in(ctx, &row, &config.policy, profile).await;
            let resolved = match result {
                Ok(resolved) => resolved,
                Err(error) => {
                    let reason = match &error {
                        Error::Forbidden => "disabled",
                        Error::Conflict { code } => code,
                        _ => "error",
                    };
                    security_log::record(
                        ctx,
                        &Actor::Anonymous,
                        NewEntry::new(kinds::SIGN_IN)
                            .outcome(Outcome::Failed)
                            .detail("reason", reason)
                            .detail("step", "external")
                            .detail("source", row.id),
                    )
                    .await;
                    return Err(error);
                }
            };
            let authenticated = users::authenticated_for(ctx, resolved.user).await?;
            let step = sessions::external_step(
                ctx,
                authenticated,
                sessions::SignInKind::Provider,
                input.previous.as_deref(),
                input.client,
                input.user_agent.as_deref(),
                Some("provider"),
            )
            .await?;
            match step {
                SignInStep::Done(signed_in) => Ok(ExternalLoginOutcome::SignedIn {
                    signed_in,
                    redirect_to: state.redirect_to,
                    created: resolved.created,
                }),
                SignInStep::SecondFactor(pending) => Ok(ExternalLoginOutcome::SecondFactor {
                    pending,
                    redirect_to: state.redirect_to,
                }),
            }
        }
    }
}

// ---- Talking to the provider -----------------------------------------------------------------------------

/// Why a step with the provider failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The provider could not be reached or answered nonsense.
    Unavailable,
    /// The instance has no HTTP client.
    NoClient,
    /// The provider's answer does not pass the checks.
    Rejected(&'static str),
}

async fn send(ctx: &Ctx, request: HttpRequest) -> Result<HttpResponse, Failure> {
    let Some(http) = ctx.external_http() else {
        return Err(Failure::NoClient);
    };
    http.send(request).await.map_err(|error| {
        tracing::warn!(%error, "a request to an identity provider failed");
        Failure::Unavailable
    })
}

/// A discovery document, as far as the flow needs it.
#[derive(Clone, Debug)]
pub(crate) struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: Option<String>,
    pub jwks_uri: String,
    pub basic_auth_only: bool,
}

fn unavailable() -> Error {
    Error::conflict(codes::PROVIDER_UNAVAILABLE)
}

/// Fetches (or takes from the cache) the discovery document of the source and checks the issuer.
pub(crate) async fn discover(
    ctx: &Ctx,
    row: &SourceRow,
    endpoints: &Endpoints,
    fresh: bool,
) -> Result<Discovery, Error> {
    let key = format!("discovery:{}", row.id);
    let document = if let Some(cached) = (!fresh)
        .then(|| ctx.auth_caches().get(&key, ctx.now(), DISCOVERY_TTL))
        .flatten()
    {
        cached
    } else {
        let issuer = endpoints.issuer.as_deref().ok_or_else(unavailable)?;
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let response = send(ctx, HttpRequest::get(url)).await.map_err(into_error)?;
        if !response.ok() {
            tracing::warn!(status = response.status, "the discovery document was not served");
            return Err(unavailable());
        }
        let document = response.json().ok_or_else(unavailable)?;
        ctx.auth_caches().put(&key, ctx.now(), document.clone());
        document
    };
    let text = |name: &str| document.get(name).and_then(Value::as_str).map(str::to_owned);
    let issuer = text("issuer").ok_or_else(unavailable)?;
    let expected = endpoints
        .issuer
        .as_deref()
        .unwrap_or_default()
        .trim_end_matches('/');
    if issuer.trim_end_matches('/') != expected && !endpoints.issuer_is_template {
        tracing::warn!("the discovery document names another issuer than configured");
        return Err(unavailable());
    }
    let endpoint = |name: &str| {
        text(name)
            .filter(|url| super::config::http_url(url).is_some())
            .ok_or_else(unavailable)
    };
    let methods: Vec<&str> = document
        .get("token_endpoint_auth_methods_supported")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    Ok(Discovery {
        issuer,
        authorization_endpoint: endpoints
            .authorization_endpoint
            .clone()
            .map_or_else(|| endpoint("authorization_endpoint"), Ok)?,
        token_endpoint: endpoints
            .token_endpoint
            .clone()
            .map_or_else(|| endpoint("token_endpoint"), Ok)?,
        userinfo_endpoint: endpoints
            .userinfo_endpoint
            .clone()
            .or_else(|| text("userinfo_endpoint").filter(|u| super::config::http_url(u).is_some())),
        jwks_uri: endpoint("jwks_uri")?,
        basic_auth_only: methods.contains(&"client_secret_basic") && !methods.contains(&"client_secret_post"),
    })
}

fn into_error(failure: Failure) -> Error {
    match failure {
        Failure::NoClient => Error::conflict(codes::NO_HTTP_CLIENT),
        Failure::Unavailable | Failure::Rejected(_) => unavailable(),
    }
}

fn from_error(error: Error) -> Failure {
    match error {
        Error::Conflict { code } if code == codes::NO_HTTP_CLIENT => Failure::NoClient,
        _ => Failure::Unavailable,
    }
}

/// The key set of the source. `cached_only` keys the lookup on the cache's age: a fresh document is
/// returned from memory, a stale one fetched again.
pub(crate) async fn jwks(ctx: &Ctx, row: &SourceRow, uri: &str, max_age: Duration) -> Result<Value, Failure> {
    let key = format!("jwks:{}", row.id);
    if let Some(cached) = ctx.auth_caches().get(&key, ctx.now(), max_age) {
        return Ok(cached);
    }
    let response = send(ctx, HttpRequest::get(uri)).await?;
    if !response.ok() {
        return Err(Failure::Unavailable);
    }
    let document = response.json().ok_or(Failure::Unavailable)?;
    ctx.auth_caches().put(&key, ctx.now(), document.clone());
    Ok(document)
}

/// Whether the key set has at least one key a verifier can use.
pub(crate) fn usable_keys(document: &Value) -> usize {
    document
        .get("keys")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter(|k| key_algorithm(k).is_some()).count())
        .unwrap_or(0)
}

fn key_algorithm(jwk: &Value) -> Option<&'static str> {
    if jwk.get("use").and_then(Value::as_str).is_some_and(|u| u != "sig") {
        return None;
    }
    match jwk.get("kty").and_then(Value::as_str)? {
        "RSA" => Some("RS256"),
        "EC" if jwk.get("crv").and_then(Value::as_str) == Some("P-256") => Some("ES256"),
        _ => None,
    }
}

fn b64(value: &Value, name: &str) -> Option<Vec<u8>> {
    Base64UrlUnpadded::decode_vec(value.get(name)?.as_str()?.trim_end_matches('=')).ok()
}

/// Verifies `signature` over `message` with the key `jwk` for `alg` (`RS256` or `ES256`).
fn verify_signature(alg: &str, jwk: &Value, message: &[u8], signature_bytes: &[u8]) -> bool {
    match alg {
        "RS256" => {
            let (Some(n), Some(e)) = (b64(jwk, "n"), b64(jwk, "e")) else {
                return false;
            };
            RsaPublicKeyComponents { n, e }
                .verify(&signature::RSA_PKCS1_2048_8192_SHA256, message, signature_bytes)
                .is_ok()
        }
        "ES256" => {
            let (Some(x), Some(y)) = (b64(jwk, "x"), b64(jwk, "y")) else {
                return false;
            };
            if x.len() > 32 || y.len() > 32 || signature_bytes.len() != 64 {
                return false;
            }
            let mut point = vec![0u8; 65];
            point[0] = 4;
            point[1 + 32 - x.len()..33].copy_from_slice(&x);
            point[33 + 32 - y.len()..65].copy_from_slice(&y);
            UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
                .verify(message, signature_bytes)
                .is_ok()
        }
        _ => false,
    }
}

/// The keys of `document` that may have signed a token with `alg` and `kid`.
fn candidate_keys<'a>(document: &'a Value, alg: &str, kid: Option<&str>) -> Vec<&'a Value> {
    let Some(keys) = document.get("keys").and_then(Value::as_array) else {
        return Vec::new();
    };
    let matching: Vec<&Value> = keys
        .iter()
        .filter(|k| key_algorithm(k) == Some(alg))
        .filter(|k| k.get("alg").and_then(Value::as_str).is_none_or(|a| a == alg))
        .collect();
    match kid {
        Some(kid) => matching
            .into_iter()
            .filter(|k| k.get("kid").and_then(Value::as_str) == Some(kid))
            .collect(),
        None if matching.len() == 1 => matching,
        None => Vec::new(),
    }
}

/// The claims of an ID token after every check, or the reason it was refused.
async fn verify_id_token(
    ctx: &Ctx,
    row: &SourceRow,
    config: &OidcConfig,
    endpoints: &Endpoints,
    discovery: &Discovery,
    token: &str,
    nonce: &str,
) -> Result<Value, Failure> {
    let mut parts = token.split('.');
    let (Some(header_part), Some(payload_part), Some(signature_part), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Failure::Rejected("malformed_token"));
    };
    let decode =
        |part: &str| Base64UrlUnpadded::decode_vec(part).map_err(|_| Failure::Rejected("malformed_token"));
    let header: Value =
        serde_json::from_slice(&decode(header_part)?).map_err(|_| Failure::Rejected("malformed_token"))?;
    let claims: Value =
        serde_json::from_slice(&decode(payload_part)?).map_err(|_| Failure::Rejected("malformed_token"))?;
    let signature_bytes = decode(signature_part)?;
    // Only asymmetric algorithms the provider's keys can carry: never `none`, never HMAC with a public key.
    let alg = match header.get("alg").and_then(Value::as_str) {
        Some("RS256") => "RS256",
        Some("ES256") => "ES256",
        _ => return Err(Failure::Rejected("unsupported_algorithm")),
    };
    let kid = header.get("kid").and_then(Value::as_str);
    let message = format!("{header_part}.{payload_part}");

    let mut document = jwks(ctx, row, &discovery.jwks_uri, JWKS_TTL).await?;
    let mut keys = candidate_keys(&document, alg, kid);
    if keys.is_empty()
        && ctx
            .auth_caches()
            .get(&format!("jwks:{}", row.id), ctx.now(), JWKS_MIN_REFETCH)
            .is_none()
    {
        // A rotated key: the provider may have published a new one since the cache was filled.
        ctx.auth_caches().forget(&format!("jwks:{}", row.id));
        document = jwks(ctx, row, &discovery.jwks_uri, JWKS_TTL).await?;
        keys = candidate_keys(&document, alg, kid);
    }
    if keys.is_empty() {
        return Err(Failure::Rejected("unknown_key"));
    }
    if !keys
        .iter()
        .any(|key| verify_signature(alg, key, message.as_bytes(), &signature_bytes))
    {
        return Err(Failure::Rejected("bad_signature"));
    }

    let now = ctx.now().as_unix_millis() / 1000;
    let text = |name: &str| claims.get(name).and_then(Value::as_str);
    let number = |name: &str| claims.get(name).and_then(Value::as_i64);
    let expected_issuer = if endpoints.issuer_is_template {
        discovery.issuer.replace("{tenantid}", text("tid").unwrap_or("-"))
    } else {
        discovery.issuer.clone()
    };
    if text("iss").map(|i| i.trim_end_matches('/')) != Some(expected_issuer.trim_end_matches('/')) {
        return Err(Failure::Rejected("wrong_issuer"));
    }
    let audiences: Vec<&str> = match claims.get("aud") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !audiences.contains(&config.client_id.as_str()) {
        return Err(Failure::Rejected("wrong_audience"));
    }
    if audiences.len() > 1 && text("azp") != Some(config.client_id.as_str()) {
        return Err(Failure::Rejected("wrong_audience"));
    }
    let Some(expires) = number("exp") else {
        return Err(Failure::Rejected("no_expiry"));
    };
    if expires + LEEWAY_SECS < now {
        return Err(Failure::Rejected("expired"));
    }
    if number("iat").is_some_and(|issued| issued - LEEWAY_SECS > now)
        || number("nbf").is_some_and(|before| before - LEEWAY_SECS > now)
    {
        return Err(Failure::Rejected("not_yet_valid"));
    }
    if text("nonce") != Some(nonce) {
        return Err(Failure::Rejected("wrong_nonce"));
    }
    if text("sub").is_none_or(str::is_empty) {
        return Err(Failure::Rejected("no_subject"));
    }
    Ok(claims)
}

async fn exchange_code(
    ctx: &Ctx,
    config: &OidcConfig,
    token_endpoint: &str,
    basic_only: bool,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<Value, Failure> {
    let mut form = vec![
        ("grant_type".to_owned(), "authorization_code".to_owned()),
        ("code".to_owned(), code.to_owned()),
        ("redirect_uri".to_owned(), redirect_uri.to_owned()),
        ("code_verifier".to_owned(), verifier.to_owned()),
    ];
    let mut request = HttpRequest::post_form(token_endpoint, Vec::new()).header("Accept", "application/json");
    match config.client_secret.as_deref().filter(|s| !s.is_empty()) {
        Some(secret) if basic_only => {
            let enc = |text: &str| url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
            request.basic_auth = Some((enc(&config.client_id), enc(secret)));
        }
        Some(secret) => {
            form.push(("client_id".to_owned(), config.client_id.clone()));
            form.push(("client_secret".to_owned(), secret.to_owned()));
        }
        None => form.push(("client_id".to_owned(), config.client_id.clone())),
    }
    request.form = form;
    let response = send(ctx, request).await?;
    let body = response.json();
    if !response.ok() {
        tracing::info!(status = response.status, "the token endpoint refused the code");
        return Err(match response.status {
            400..=403 => Failure::Rejected("code_refused"),
            _ => Failure::Unavailable,
        });
    }
    let body = body.ok_or(Failure::Unavailable)?;
    // Some providers (GitHub) answer 200 with an `error` member.
    if body.get("error").is_some() {
        return Err(Failure::Rejected("code_refused"));
    }
    Ok(body)
}

fn claim<'a>(claims: &'a Value, path: &str) -> Option<&'a Value> {
    if let Some(value) = claims.get(path) {
        return Some(value);
    }
    let mut current = claims;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

fn claim_text(claims: &Value, path: &str) -> Option<String> {
    match claim(claims, path)? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
    .filter(|text| !text.is_empty())
}

fn claim_bool(claims: &Value, name: &str) -> Option<bool> {
    match claims.get(name)? {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => Some(text.eq_ignore_ascii_case("true")),
        _ => None,
    }
}

fn claim_groups(claims: &Value, path: &str) -> Option<Vec<String>> {
    match claim(claims, path)? {
        Value::Array(list) => Some(list.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
        Value::String(text) => Some(
            text.split([',', ' '])
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    }
}

async fn fetch_profile(
    ctx: &Ctx,
    row: &SourceRow,
    config: &OidcConfig,
    code: &str,
    verifier: &str,
    nonce: &str,
) -> Result<ExternalProfile, Failure> {
    let endpoints = config.resolve();
    let redirect_uri = format!("{}{}", ctx.base_url(), callback_path(row.id));
    if !endpoints.openid {
        let token_endpoint = endpoints.token_endpoint.clone().ok_or(Failure::Unavailable)?;
        let tokens =
            exchange_code(ctx, config, &token_endpoint, false, code, verifier, &redirect_uri).await?;
        let access = tokens
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or(Failure::Rejected("no_access_token"))?;
        return oauth2_profile(ctx, config, &endpoints, access).await;
    }

    let discovery = discover(ctx, row, &endpoints, false).await.map_err(from_error)?;
    let tokens = exchange_code(
        ctx,
        config,
        &discovery.token_endpoint,
        discovery.basic_auth_only,
        code,
        verifier,
        &redirect_uri,
    )
    .await?;
    let id_token = tokens
        .get("id_token")
        .and_then(Value::as_str)
        .ok_or(Failure::Rejected("no_id_token"))?;
    let mut claims = verify_id_token(ctx, row, config, &endpoints, &discovery, id_token, nonce).await?;

    // What the ID token does not carry may be at the userinfo endpoint (its subject must be the same).
    let policy = &config.policy;
    let wants_groups =
        !policy.group_mappings.is_empty() || policy.admin_group.is_some() || policy.required_group.is_some();
    let missing = claim_text(&claims, &endpoints.claim_email).is_none()
        || claim_text(&claims, &endpoints.claim_username).is_none()
        || (wants_groups && claim(&claims, &endpoints.claim_groups).is_none())
        || (policy.sync_avatar && claim_text(&claims, &endpoints.claim_picture).is_none());
    if missing
        && let (Some(userinfo), Some(access)) = (
            discovery.userinfo_endpoint.as_deref(),
            tokens.get("access_token").and_then(Value::as_str),
        )
    {
        let response = send(
            ctx,
            HttpRequest::get(userinfo)
                .bearer(access)
                .header("Accept", "application/json"),
        )
        .await?;
        if let (true, Some(info)) = (response.ok(), response.json())
            && info.get("sub") == claims.get("sub")
            && let (Some(target), Some(source)) = (claims.as_object_mut(), info.as_object())
        {
            for (key, value) in source {
                target.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    }

    Ok(ExternalProfile {
        subject: claim_text(&claims, "sub").ok_or(Failure::Rejected("no_subject"))?,
        username: claim_text(&claims, &endpoints.claim_username),
        email: claim_text(&claims, &endpoints.claim_email),
        email_verified: claim_bool(&claims, "email_verified"),
        display_name: claim_text(&claims, &endpoints.claim_name),
        picture: claim_text(&claims, &endpoints.claim_picture),
        groups: claim_groups(&claims, &endpoints.claim_groups).unwrap_or_default(),
        ..Default::default()
    })
}

/// GitHub and plain OAuth2: the profile comes from the user API with the access token.
async fn oauth2_profile(
    ctx: &Ctx,
    config: &OidcConfig,
    endpoints: &Endpoints,
    access: &str,
) -> Result<ExternalProfile, Failure> {
    let userinfo = endpoints.userinfo_endpoint.clone().ok_or(Failure::Unavailable)?;
    let github = config.provider == super::config::Provider::Github;
    let accept = if github {
        "application/vnd.github+json"
    } else {
        "application/json"
    };
    let response = send(
        ctx,
        HttpRequest::get(userinfo).bearer(access).header("Accept", accept),
    )
    .await?;
    let info = response
        .json()
        .filter(|_| response.ok())
        .ok_or(Failure::Rejected("userinfo_refused"))?;
    let subject = claim_text(&info, &endpoints.claim_subject)
        .or_else(|| claim_text(&info, "sub"))
        .ok_or(Failure::Rejected("no_subject"))?;
    let mut email = claim_text(&info, &endpoints.claim_email);
    let mut verified = claim_bool(&info, "email_verified");
    if github {
        // The profile's address is public and unverified-looking; the address list says which one is
        // primary and verified.
        email = None;
        verified = None;
        if let Some(url) = endpoints.emails_endpoint.clone() {
            let response = send(ctx, HttpRequest::get(url).bearer(access).header("Accept", accept)).await?;
            if let (true, Some(Value::Array(list))) = (response.ok(), response.json()) {
                let best = list
                    .iter()
                    .filter(|e| e.get("verified").and_then(Value::as_bool) == Some(true))
                    .find(|e| e.get("primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| {
                        list.iter()
                            .find(|e| e.get("verified").and_then(Value::as_bool) == Some(true))
                    });
                if let Some(best) = best {
                    email = claim_text(best, "email");
                    verified = Some(true);
                }
            }
        }
    }
    Ok(ExternalProfile {
        subject,
        username: claim_text(&info, &endpoints.claim_username),
        email,
        email_verified: verified,
        display_name: claim_text(&info, &endpoints.claim_name),
        picture: claim_text(&info, &endpoints.claim_picture),
        groups: claim_groups(&info, &endpoints.claim_groups).unwrap_or_default(),
        ..Default::default()
    })
}

/// Copies a picture into the account's avatar (best effort; failures are logged).
pub(crate) async fn sync_avatar(ctx: &Ctx, user: UserId, url: &str) {
    if super::config::http_url(url).is_none() {
        return;
    }
    let mut request = HttpRequest::get(url);
    request.max_bytes = PICTURE_MAX_BYTES;
    let Ok(response) = send(ctx, request).await else {
        return;
    };
    if !response.ok() || response.body.is_empty() {
        return;
    }
    if let Err(error) = users::set_avatar(ctx, &Actor::System, UserRef::Id(user), response.body).await {
        tracing::info!(%error, "the avatar of the provider could not be used");
    }
}
