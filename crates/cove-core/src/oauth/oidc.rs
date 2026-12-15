//! OpenID Connect (E04.4): so third-party applications (CI servers, wikis) can sign users in with this
//! instance. It builds on the OAuth 2.1 authorization server of [`crate::oauth`].
//!
//! # What is offered
//!
//! - **Discovery** ([`discovery_document`]) at [`OPENID_CONFIGURATION_PATH`]: the RFC 8414 metadata plus the
//!   OpenID Connect fields.
//! - **Keys** ([`published_jwks`]) at [`JWKS_PATH`]: ID tokens are signed with **ES256** (ECDSA on P-256 with
//!   SHA-256, pure Rust). The instance generates its keys. One is active; after [`rotate_signing_key`] the
//!   previous one stays published for [`KEY_OVERLAP`], so tokens signed with it stay verifiable. Rotation
//!   is an administrator action ([`list_signing_keys`], [`rotate_signing_key`]). The key id is the RFC 7638
//!   thumbprint of the public key. The private keys are stored in the database (the instance has no secret
//!   to encrypt them with, so they are as protected as the database file); they are never part of a
//!   response, an error or a log line.
//! - **ID tokens** ([`IdToken`]): issued with the access token when the request asked for `openid`. Claims:
//!   `iss`, `sub` (the stable user id, as text), `aud` (the client id), `exp`, `iat`, `auth_time`, `nonce`
//!   (when the request had one) and `at_hash`; by scope `profile` (`name`, `preferred_username`,
//!   `picture`, `profile`, `updated_at`), `email` (`email`, `email_verified`) and `groups` (`org` and
//!   `org:team` of the user's team memberships).
//! - **Userinfo** ([`userinfo`]) at [`USERINFO_PATH`]: the same claims for an access token whose grant
//!   includes `openid`.
//!
//! `email_verified` is `true` for every active account: an account becomes active only after its address was
//! confirmed (registration) or an administrator created it.
//!
//! # Scopes
//!
//! `openid`, `profile`, `email` and `groups` ([`IdentityScopes`]) are asked for in the `scope` parameter
//! next to the API scopes (or alone: the access token then opens nothing but the userinfo endpoint). They
//! belong to the grant. A refresh may not narrow them.

use crate::security_log::{NewEntry, kinds};
use std::fmt;
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::Timestamp;
use cove_store::ids::UserId;
use cove_store::oidc::{self as store, KeyRow, NewKey};
use cove_store::{oauth as oauth_store, profiles, users as user_store};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{ACCESS_TOKEN_LIFETIME, metadata};
use crate::actor::{Access, Actor, ScopeCategory};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::tokens;

/// The path of the OpenID Connect discovery document.
pub const OPENID_CONFIGURATION_PATH: &str = "/.well-known/openid-configuration";
/// The path of the key set (Gitea's).
pub const JWKS_PATH: &str = "/login/oauth/keys";
/// The path of the userinfo endpoint (Gitea's).
pub const USERINFO_PATH: &str = "/login/oauth/userinfo";
/// An ID token is valid this long.
pub const ID_TOKEN_LIFETIME: Duration = ACCESS_TOKEN_LIFETIME;
/// A replaced key stays published this long: longer than an ID token lives, and long enough for clients
/// that cache the key set.
pub const KEY_OVERLAP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The longest `nonce` accepted, in bytes.
pub const NONCE_MAX_LEN: usize = 512;

const ALGORITHM: &str = "ES256";

// ---- Identity scopes -----------------------------------------------------------------------------------

/// The OpenID Connect scopes of a request or a grant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdentityScopes {
    /// `openid`: an ID token, and access to the userinfo endpoint.
    pub openid: bool,
    /// `profile`: name, user name, picture.
    pub profile: bool,
    /// `email`: the address.
    pub email: bool,
    /// `groups`: organizations and teams.
    pub groups: bool,
}

impl IdentityScopes {
    /// No identity scope.
    pub const NONE: IdentityScopes = IdentityScopes {
        openid: false,
        profile: false,
        email: false,
        groups: false,
    };

    /// The names, in the order they are written.
    pub const NAMES: [&'static str; 4] = ["openid", "profile", "email", "groups"];

    /// Adds the scope called `name`; `false` when it is no identity scope.
    pub(crate) fn insert(&mut self, name: &str) -> bool {
        match name {
            "openid" => self.openid = true,
            "profile" => self.profile = true,
            "email" => self.email = true,
            "groups" => self.groups = true,
            _ => return false,
        }
        true
    }

    /// Whether no scope is set.
    pub fn is_empty(&self) -> bool {
        *self == Self::NONE
    }

    /// Whether every scope of `other` is set here.
    pub fn contains(&self, other: IdentityScopes) -> bool {
        (self.openid || !other.openid)
            && (self.profile || !other.profile)
            && (self.email || !other.email)
            && (self.groups || !other.groups)
    }

    /// The scope names in their order.
    pub fn names(&self) -> Vec<&'static str> {
        [self.openid, self.profile, self.email, self.groups]
            .into_iter()
            .zip(Self::NAMES)
            .filter_map(|(set, name)| set.then_some(name))
            .collect()
    }

    /// Reads the stored form (space-separated); unknown names are ignored.
    pub(crate) fn parse_stored(text: &str) -> IdentityScopes {
        let mut scopes = Self::NONE;
        for name in text.split(' ') {
            scopes.insert(name);
        }
        scopes
    }
}

impl fmt::Display for IdentityScopes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.names().join(" "))
    }
}

// ---- Keys --------------------------------------------------------------------------------------------

/// A signing key as shown to administrators: never the private part.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyInfo {
    /// The key id (`kid` of ID tokens and of the key set).
    pub kid: String,
    /// The JWS algorithm.
    pub algorithm: String,
    /// When the key was made.
    pub created_at: Timestamp,
    /// When it was replaced; `None` for the active key.
    pub retired_at: Option<Timestamp>,
    /// Whether the key set still publishes it.
    pub published: bool,
}

fn key_info(row: &KeyRow, now: Timestamp) -> KeyInfo {
    KeyInfo {
        kid: row.kid.clone(),
        algorithm: row.algorithm.clone(),
        created_at: row.created_at,
        retired_at: row.retired_at,
        published: row.retired_at.is_none_or(|at| at > overlap_cutoff(now)),
    }
}

/// Retired keys older than this are no longer published.
fn overlap_cutoff(now: Timestamp) -> Timestamp {
    let overlap = i64::try_from(KEY_OVERLAP.as_millis()).unwrap_or(i64::MAX);
    Timestamp::from_unix_millis(now.as_unix_millis().saturating_sub(overlap))
}

fn b64(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

/// A new key: the JWK of the public part, its thumbprint and the private key (PKCS#8 DER).
struct Generated {
    kid: String,
    public_jwk: String,
    secret: Vec<u8>,
}

fn generate_key() -> Result<Generated, Error> {
    let rng = SystemRandom::new();
    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).map_err(|_| Error::Internal)?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| Error::Internal)?;
    // The public key is the uncompressed point 0x04 || x || y.
    let point = pair.public_key().as_ref();
    if point.len() != 65 || point[0] != 4 {
        return Err(Error::Internal);
    }
    let (x, y) = (b64(&point[1..33]), b64(&point[33..]));
    // RFC 7638: the members in lexicographic order, without whitespace.
    let thumbprint = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
    let kid = b64(&Sha256::digest(thumbprint.as_bytes()));
    let public_jwk = json!({
        "kty": "EC", "crv": "P-256", "x": x, "y": y, "use": "sig", "alg": ALGORITHM, "kid": kid,
    })
    .to_string();
    Ok(Generated {
        kid,
        public_jwk,
        secret: pkcs8.as_ref().to_vec(),
    })
}

async fn active_key(ctx: &Ctx) -> Result<KeyRow, Error> {
    if let Some(row) = store::active_key(ctx.store().reader(), ALGORITHM).await? {
        return Ok(row);
    }
    let mut uow = ctx.write(&Actor::System).await?;
    // Someone else may have made it while we waited for the writer.
    if let Some(row) = store::active_key(uow.tx(), ALGORITHM).await? {
        return Ok(row);
    }
    let key = generate_key()?;
    let now = uow.now();
    store::insert_key(
        uow.tx(),
        &NewKey {
            kid: &key.kid,
            algorithm: ALGORITHM,
            public_jwk: &key.public_jwk,
            private_key: &key.secret,
            now,
        },
    )
    .await?;
    uow.commit().await?;
    tracing::info!(kid = %key.kid, "OpenID Connect signing key generated");
    store::active_key(ctx.store().reader(), ALGORITHM)
        .await?
        .ok_or(Error::Internal)
}

/// The key set (RFC 7517) of the instance: the active key and the keys replaced within [`KEY_OVERLAP`].
/// Public keys only. The active key exists afterwards (it is made when the first client asks).
pub async fn published_jwks(ctx: &Ctx) -> Result<Value, Error> {
    active_key(ctx).await?;
    let rows = store::published_keys(ctx.store().reader(), overlap_cutoff(ctx.now())).await?;
    let keys = rows
        .iter()
        .map(|row| serde_json::from_str::<Value>(&row.public_jwk).map_err(|_| Error::Internal))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "keys": keys }))
}

fn require_admin(actor: &Actor, access: Access) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.is_admin() => Ok(()),
        Actor::Token(token) if token.is_admin() && token.permits(ScopeCategory::Admin, access) => Ok(()),
        _ => Err(Error::Forbidden),
    }
}

/// The signing keys, the active one first. Administrators only.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn list_signing_keys(ctx: &Ctx, actor: &Actor) -> Result<Vec<KeyInfo>, Error> {
    require_admin(actor, Access::Read)?;
    active_key(ctx).await?;
    let now = ctx.now();
    let rows = store::list_keys(ctx.store().reader()).await?;
    Ok(rows.iter().map(|row| key_info(row, now)).collect())
}

/// Replaces the signing key with a new one. The old key stays published for [`KEY_OVERLAP`], so ID tokens
/// signed with it stay verifiable; keys replaced longer ago are deleted. Administrators only. Returns the
/// new key.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn rotate_signing_key(ctx: &Ctx, actor: &Actor) -> Result<KeyInfo, Error> {
    require_admin(actor, Access::Write)?;
    let key = generate_key()?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::retire_active_key(uow.tx(), ALGORITHM, now).await?;
    store::delete_retired_keys(uow.tx(), overlap_cutoff(now)).await?;
    store::insert_key(
        uow.tx(),
        &NewKey {
            kid: &key.kid,
            algorithm: ALGORITHM,
            public_jwk: &key.public_jwk,
            private_key: &key.secret,
            now,
        },
    )
    .await?;
    uow.audit(NewEntry::new(kinds::SIGNING_KEY_ROTATED).detail("kid", key.kid.clone()));
    uow.commit().await?;
    tracing::info!(kid = %key.kid, "OpenID Connect signing key rotated");
    Ok(KeyInfo {
        kid: key.kid,
        algorithm: ALGORITHM.to_owned(),
        created_at: now,
        retired_at: None,
        published: true,
    })
}

// ---- Discovery -----------------------------------------------------------------------------------------

/// The scope names of the discovery document: the identity scopes, then the API scopes.
fn discovery_scopes() -> Vec<String> {
    IdentityScopes::NAMES
        .iter()
        .map(|name| (*name).to_owned())
        .chain(metadata::supported_scopes())
        .collect()
}

/// [`discovery_document`] of this instance with what depends on its configuration: the
/// `registration_endpoint` and `client_id_metadata_document_supported` of
/// [`authorization_server_metadata_for`](metadata::authorization_server_metadata_for).
pub fn discovery_document_for(ctx: &crate::Ctx) -> Value {
    let mut document = discovery_document(&ctx.base_url());
    let configured = metadata::authorization_server_metadata_for(ctx);
    if let (Some(map), Some(extra)) = (document.as_object_mut(), configured.as_object()) {
        for key in ["registration_endpoint", "client_id_metadata_document_supported"] {
            if let Some(value) = extra.get(key) {
                map.insert(key.into(), value.clone());
            }
        }
    }
    document
}

/// The OpenID Connect discovery document: the authorization server metadata (RFC 8414) with the fields of
/// OpenID Connect Discovery 1.0 added.
pub fn discovery_document(base_url: &str) -> Value {
    let mut document = metadata::authorization_server_metadata(base_url);
    let issuer = metadata::issuer(base_url);
    if let Some(map) = document.as_object_mut() {
        map.insert("jwks_uri".into(), json!(format!("{issuer}{JWKS_PATH}")));
        map.insert(
            "userinfo_endpoint".into(),
            json!(format!("{issuer}{USERINFO_PATH}")),
        );
        map.insert("scopes_supported".into(), json!(discovery_scopes()));
        map.insert("subject_types_supported".into(), json!(["public"]));
        map.insert("id_token_signing_alg_values_supported".into(), json!([ALGORITHM]));
        map.insert(
            "claims_supported".into(),
            json!([
                "iss",
                "sub",
                "aud",
                "exp",
                "iat",
                "auth_time",
                "nonce",
                "at_hash",
                "name",
                "preferred_username",
                "picture",
                "profile",
                "updated_at",
                "email",
                "email_verified",
                "groups"
            ]),
        );
    }
    document
}

// ---- Claims --------------------------------------------------------------------------------------------

/// The user's claims for `scopes`: `sub` always, the rest by scope.
async fn claims_of(ctx: &Ctx, user: UserId, scopes: IdentityScopes) -> Result<Map<String, Value>, Error> {
    let row = user_store::get(ctx.store().reader(), user)
        .await?
        .ok_or(Error::Unauthenticated)?;
    if row.state != "active" {
        return Err(Error::Unauthenticated);
    }
    let base = metadata::issuer(&ctx.base_url());
    let mut claims = Map::new();
    claims.insert("sub".into(), json!(user.get().to_string()));
    if scopes.profile {
        let name = if row.display_name.is_empty() {
            &row.name
        } else {
            &row.display_name
        };
        claims.insert("name".into(), json!(name));
        claims.insert("preferred_username".into(), json!(row.name));
        // The avatar route of the web interface (`/-/avatar/{name}`); `v` changes with the picture.
        let picture = match profiles::avatar_version(ctx.store().reader(), user).await? {
            Some(version) => format!("{base}/-/avatar/{}?v={}", row.name, version.as_unix_millis()),
            None => format!("{base}/-/avatar/{}", row.name),
        };
        claims.insert("picture".into(), json!(picture));
        claims.insert("profile".into(), json!(format!("{base}/{}", row.name)));
        claims.insert(
            "updated_at".into(),
            json!(row.updated_at.as_unix_millis().div_euclid(1000)),
        );
    }
    if scopes.email {
        claims.insert("email".into(), json!(row.email));
        claims.insert("email_verified".into(), json!(true));
    }
    if scopes.groups {
        let mut groups: Vec<String> = Vec::new();
        for (organization, team) in store::memberships(ctx.store().reader(), user).await? {
            if !groups.contains(&organization) {
                groups.push(organization.clone());
            }
            groups.push(format!("{organization}:{team}"));
        }
        claims.insert("groups".into(), json!(groups));
    }
    Ok(claims)
}

// ---- ID tokens -----------------------------------------------------------------------------------------

/// A signed ID token (a compact JWS). Treated like a credential: not printed by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct IdToken(String);

impl IdToken {
    /// The token as it goes into the token response.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for IdToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IdToken(***)")
    }
}

/// What an ID token is made of.
pub(crate) struct IdTokenInput<'a> {
    pub(crate) user: UserId,
    pub(crate) client_id: &'a str,
    pub(crate) scopes: IdentityScopes,
    pub(crate) nonce: Option<&'a str>,
    pub(crate) auth_time: Option<Timestamp>,
    /// The access token issued with it (for `at_hash`).
    pub(crate) access_token: &'a str,
}

/// Makes and signs the ID token for a token response.
pub(crate) async fn issue_id_token(ctx: &Ctx, input: IdTokenInput<'_>) -> Result<IdToken, Error> {
    let key = active_key(ctx).await?;
    let rng = SystemRandom::new();
    let signing = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &key.private_key, &rng)
        .map_err(|_| Error::Internal)?;
    let now = ctx.now();
    let seconds = |t: Timestamp| t.as_unix_millis().div_euclid(1000);
    let lifetime = i64::try_from(ID_TOKEN_LIFETIME.as_secs()).unwrap_or(i64::MAX);
    let mut claims = claims_of(ctx, input.user, input.scopes).await?;
    claims.insert("iss".into(), json!(metadata::issuer(&ctx.base_url())));
    claims.insert("aud".into(), json!(input.client_id));
    claims.insert("iat".into(), json!(seconds(now)));
    claims.insert("exp".into(), json!(seconds(now).saturating_add(lifetime)));
    claims.insert("auth_time".into(), json!(seconds(input.auth_time.unwrap_or(now))));
    if let Some(nonce) = input.nonce {
        claims.insert("nonce".into(), json!(nonce));
    }
    // OpenID Connect Core 3.1.3.6: the left half of the SHA-256 of the access token, base64url.
    let digest = Sha256::digest(input.access_token.as_bytes());
    claims.insert("at_hash".into(), json!(b64(&digest[..16])));

    let header = json!({"alg": ALGORITHM, "typ": "JWT", "kid": key.kid});
    let signing_input = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(Value::Object(claims).to_string().as_bytes())
    );
    let signature = signing
        .sign(&rng, signing_input.as_bytes())
        .map_err(|_| Error::Internal)?;
    Ok(IdToken(format!("{signing_input}.{}", b64(signature.as_ref()))))
}

// ---- Userinfo --------------------------------------------------------------------------------------------

/// Why the userinfo endpoint refused (RFC 6750 section 3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserinfoError {
    /// The access token is unknown, expired, revoked or of a disabled user: `invalid_token` (401).
    InvalidToken,
    /// The token is valid but its grant does not include `openid`: `insufficient_scope` (403).
    InsufficientScope,
    /// A fault on the server (500).
    Server,
}

impl From<Error> for UserinfoError {
    fn from(error: Error) -> Self {
        match error {
            Error::Unauthenticated => Self::InvalidToken,
            _ => Self::Server,
        }
    }
}

impl From<cove_store::StoreError> for UserinfoError {
    fn from(_: cove_store::StoreError) -> Self {
        Self::Server
    }
}

/// The userinfo response for the access token `bearer`: the claims the grant's scopes allow. A token the
/// user made by hand has no grant and is refused, like one whose grant lacks `openid`.
pub async fn userinfo(ctx: &Ctx, bearer: &str) -> Result<Value, UserinfoError> {
    let Actor::Token(actor) = tokens::authenticate_token(ctx, bearer).await? else {
        return Err(UserinfoError::InvalidToken);
    };
    let grant = oauth_store::grant_of_token(ctx.store().reader(), actor.token())
        .await?
        .ok_or(UserinfoError::InsufficientScope)?
        .0;
    let grant = oauth_store::get_grant(ctx.store().reader(), grant)
        .await?
        .ok_or(UserinfoError::InvalidToken)?;
    let scopes = IdentityScopes::parse_stored(&grant.identity_scopes);
    if !scopes.openid {
        return Err(UserinfoError::InsufficientScope);
    }
    Ok(Value::Object(claims_of(ctx, actor.user(), scopes).await?))
}

/// Whether a `nonce` is acceptable: not too long, no control characters.
pub(crate) fn valid_nonce(nonce: &str) -> bool {
    !nonce.is_empty() && nonce.len() <= NONCE_MAX_LEN && !nonce.chars().any(char::is_control)
}
