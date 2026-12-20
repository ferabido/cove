//! Two-factor authentication (E04.8, E04.9): TOTP codes, recovery codes, passkeys and security keys.
//!
//! # What counts as a second factor
//!
//! A user has two-factor authentication when a TOTP secret is confirmed or at least one WebAuthn credential
//! is registered ([`has_second_factor`]). Then
//!
//! - signing in with the password is not enough: [`sessions::begin_sign_in`](crate::sessions::begin_sign_in)
//!   answers [`SignInStep::SecondFactor`](crate::sessions::SignInStep) and the session starts only after
//!   [`sessions::complete_second_factor`](crate::sessions::complete_second_factor). The pending sign-in
//!   (`second_factor_challenges`) is the "pending second factor" state; it lives five minutes, allows five
//!   wrong answers, and no session exists before it ends well, so everything behind a session, the OAuth
//!   authorization endpoint included, needs the second factor too;
//! - the password no longer works for git over HTTP: the transport asks [`password_allowed_for_git`] and
//!   tells the user to use an access token;
//! - a passkey signs in on its own ([`sessions::sign_in_with_passkey`](crate::sessions::sign_in_with_passkey)):
//!   it is possession plus user verification, so no further step.
//!
//! # Codes
//!
//! A TOTP code (RFC 6238: HMAC-SHA1, six digits, 30 seconds) is accepted one step early or late and only
//! once: the newest accepted step is stored, a code of that step or an older one is refused (replay).
//! Recovery codes (ten, `xxxxx-xxxxx`, shown once, stored as SHA-256 hashes) work once each. Wrong answers
//! count against the account in the sign-in throttle, so a stolen password does not allow guessing codes.
//!
//! # WebAuthn
//!
//! The relying party is the instance: the id is the host of the base URL, the origin its origin. A
//! ceremony is started (a random challenge is stored for five minutes under a random token) and finished
//! with the authenticator's answer (the token proves which ceremony it belongs to; a challenge is single use).
//! Attestation is not checked. See the module `webauthn` for the details.
//!
//! # Policy
//!
//! The instance setting `require_two_factor` ([`InstanceSettings`](crate::instance::InstanceSettings)) makes
//! users without a second factor enrol one: [`enrolment_required`] tells the web interface, which sends them
//! to their security settings after sign-in. Whether both the user's own second factor and that policy also
//! apply to sign-ins through authentication sources is the setting `two_factor_external` ([`applies_to`]).

pub(crate) mod cbor;
mod policy;
pub(crate) mod totp;
pub(crate) mod webauthn;

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::Timestamp;
use cove_store::ids::UserId;
use cove_store::twofa::{self as store, NewCeremony, NewCredential};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::actor::Actor;
use crate::auth_sources::secrets as sealing;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, TwoFactorChange};
use crate::instance::TwoFactorExternal;
use crate::sessions::SignInKind;
use crate::users::{self, Password, UserRef};

/// A pending second-factor sign-in ends this long after the password was checked.
pub const CHALLENGE_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// A pending sign-in ends after this many wrong answers.
pub const MAX_CHALLENGE_FAILURES: i64 = 5;
/// A WebAuthn ceremony ends this long after it was started.
pub const CEREMONY_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// Recovery codes made at a time.
pub const RECOVERY_CODE_COUNT: usize = 10;
/// The most credentials one user can have.
pub const MAX_CREDENTIALS: usize = 20;
/// The longest name of a credential, in characters.
pub const CREDENTIAL_NAME_MAX: usize = 64;

const RANDOM_BYTES: usize = 32;
const CHALLENGE_BYTES: usize = 32;

/// What a registered credential is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// A discoverable credential that signs in without a password (user verification required).
    Passkey,
    /// A security key: a second factor.
    SecurityKey,
}

impl CredentialKind {
    /// The stored form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passkey => "passkey",
            Self::SecurityKey => "security_key",
        }
    }

    fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "passkey" => Ok(Self::Passkey),
            "security_key" => Ok(Self::SecurityKey),
            _ => {
                tracing::error!(kind = text, "unknown credential kind in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// A registered credential, without its key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Credential {
    /// The id (not the authenticator's credential id).
    pub id: i64,
    /// The name the user gave.
    pub name: String,
    /// Passkey or security key.
    pub kind: CredentialKind,
    /// When it was registered.
    pub created_at: Timestamp,
    /// When it last signed in.
    pub last_used_at: Option<Timestamp>,
}

fn credential_of(row: store::CredentialRow) -> Result<Credential, Error> {
    Ok(Credential {
        id: row.id,
        name: row.name,
        kind: CredentialKind::from_db(&row.kind)?,
        created_at: row.created_at,
        last_used_at: row.last_used_at,
    })
}

/// What a user has set up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TwoFactorStatus {
    /// A second factor is set up (a confirmed TOTP secret or a credential).
    pub enabled: bool,
    /// A TOTP secret is confirmed.
    pub totp_enabled: bool,
    /// An enrolment was started and waits for its first code.
    pub totp_pending: bool,
    /// Recovery codes not used yet.
    pub recovery_codes_left: u32,
    /// The registered credentials, oldest first.
    pub credentials: Vec<Credential>,
    /// The instance requires every user to have a second factor.
    pub required: bool,
}

/// A TOTP secret on its way to confirmation. `Debug` hides the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct TotpEnrolment {
    /// The secret in base32, for typing into an authenticator app.
    pub secret: String,
    /// The `otpauth://` URI the QR code carries.
    pub uri: String,
}

impl fmt::Debug for TotpEnrolment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TotpEnrolment(***)")
    }
}

/// Recovery codes, shown once. `Debug` hides them.
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryCodes(Vec<String>);

impl RecoveryCodes {
    /// The codes, `xxxxx-xxxxx`.
    pub fn expose(&self) -> &[String] {
        &self.0
    }
}

impl fmt::Debug for RecoveryCodes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryCodes(***)")
    }
}

/// A started WebAuthn ceremony: send `options` to the browser and the answer back with `token`.
#[derive(Clone, Debug, PartialEq)]
pub struct WebauthnChallenge {
    /// The token that names the ceremony (random, single use).
    pub token: String,
    /// The options for `navigator.credentials.create` or `.get`, as JSON.
    pub options: Value,
}

/// A registered credential and, when it is the user's first second factor, the recovery codes made for it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct NewCredentialResult {
    /// The credential.
    pub credential: Credential,
    /// Recovery codes, shown once; present when the user had none.
    pub recovery_codes: Option<RecoveryCodes>,
}

/// Input of [`disable_totp`].
#[derive(Clone, Debug)]
pub struct DisableTotp {
    /// The user's password.
    pub password: Password,
    /// A current TOTP code or a recovery code.
    pub code: String,
}

/// The answer to a pending sign-in.
#[derive(Clone, Debug)]
pub enum SecondFactorAnswer {
    /// A TOTP code or a recovery code.
    Code(String),
    /// A WebAuthn assertion for a ceremony from [`begin_second_factor_webauthn`].
    Webauthn {
        /// The ceremony token.
        token: String,
        /// The browser's answer.
        response: String,
    },
}

/// The second factors a pending sign-in can be answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Methods {
    /// A TOTP code or a recovery code (one field takes both).
    pub code: bool,
    /// A passkey or security key.
    pub webauthn: bool,
}

/// A pending sign-in's secret value, for the browser's cookie. `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct ChallengeSecret(String);

impl ChallengeSecret {
    /// The value, for the cookie.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ChallengeSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChallengeSecret(***)")
    }
}

/// A sign-in that waits for the second factor.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PendingSignIn {
    /// The secret value, for the cookie; never available again.
    pub secret: ChallengeSecret,
    /// The user whose password was right.
    pub user: UserId,
    /// How it can be answered.
    pub methods: Methods,
    /// When it ends.
    pub expires_at: Timestamp,
}

// ---------------------------------------------------------------------------------------------------
// Helpers

fn random_bytes<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no randomness for two-factor authentication");
        Error::Internal
    })?;
    Ok(bytes)
}

fn random_token() -> Result<String, Error> {
    Ok(Base64UrlUnpadded::encode_string(&random_bytes::<RANDOM_BYTES>()?))
}

fn hex_sha256(text: &str) -> String {
    use fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(text.as_bytes()).iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn well_formed_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn after(now: Timestamp, by: Duration) -> Result<Timestamp, Error> {
    now.checked_add(by).ok_or(Error::Internal)
}

/// The relying party: the origin and the id (the host) of the instance's base URL.
fn relying_party(ctx: &Ctx) -> Result<(String, String), Error> {
    let base = url::Url::parse(&ctx.base_url()).map_err(|_| {
        tracing::error!("the instance base URL is not a URL");
        Error::Internal
    })?;
    let host = base.host_str().ok_or(Error::Internal)?;
    let host = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    Ok((base.origin().ascii_serialization(), host))
}

fn throttle_key(user: UserId) -> String {
    format!("2fa:{user}")
}

fn throttle_check(ctx: &Ctx, user: UserId, client: Option<IpAddr>) -> Result<(), Error> {
    ctx.sign_ins()
        .check(&throttle_key(user), client, ctx.now())
        .map_err(|retry_after| Error::RateLimited { retry_after })
}

fn new_recovery_codes() -> Result<Vec<String>, Error> {
    // 31 characters without look-alikes; ten of them are 49 bits.
    const ALPHABET: &[u8; 31] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut codes: Vec<String> = Vec::with_capacity(RECOVERY_CODE_COUNT);
    while codes.len() < RECOVERY_CODE_COUNT {
        let mut chars = String::with_capacity(10);
        while chars.len() < 10 {
            for byte in random_bytes::<16>()? {
                let index = usize::from(byte & 31);
                // Rejection sampling: no bias towards the first characters.
                if index < ALPHABET.len() && chars.len() < 10 {
                    chars.push(char::from(ALPHABET[index]));
                }
            }
        }
        let code = format!("{}-{}", &chars[..5], &chars[5..]);
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    Ok(codes)
}

fn recovery_hash(code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_lowercase)
        .collect();
    hex_sha256(&normalized)
}

/// Makes and stores new recovery codes in `tx`.
async fn store_new_recovery_codes(
    tx: &mut cove_store::WriteTx,
    user: UserId,
    now: Timestamp,
) -> Result<RecoveryCodes, Error> {
    let codes = new_recovery_codes()?;
    let hashes: Vec<String> = codes.iter().map(|c| recovery_hash(c)).collect();
    store::replace_recovery_codes(tx, user, &hashes, now).await?;
    Ok(RecoveryCodes(codes))
}

/// What a sealed TOTP secret is bound to: a value sealed for another purpose does not open here.
const TOTP_AAD: &[u8] = b"ferabido-cove totp secret v1";

/// The stored form of a TOTP secret: sealed with the instance key as text (`enc:v1:...`).
fn seal_totp(key: &[u8; 32], secret: &[u8]) -> Result<Vec<u8>, Error> {
    let text = Base64UrlUnpadded::encode_string(secret);
    Ok(sealing::seal_for(key, TOTP_AAD, &text)?.into_bytes())
}

/// The secret of a stored row: opened when sealed; rows from before sealing hold the 20 raw bytes (they are
/// sealed at the next successful use). `None` when the value does not open (instance key changed).
pub(crate) fn open_totp(key: &[u8; 32], stored: &[u8]) -> Option<Vec<u8>> {
    match std::str::from_utf8(stored) {
        Ok(text) if sealing::is_sealed(text) => {
            let encoded = sealing::open_for(key, TOTP_AAD, text).ok()?;
            Base64UrlUnpadded::decode_vec(&encoded).ok()
        }
        _ => Some(stored.to_vec()),
    }
}

/// Whether a stored secret is in the legacy, unsealed form.
fn is_unsealed(stored: &[u8]) -> bool {
    !std::str::from_utf8(stored).is_ok_and(sealing::is_sealed)
}

/// Checks a TOTP or recovery code for `user` and, when it is good, uses it up (the TOTP step is recorded, the
/// recovery code marked) in `tx`. `false` for a wrong, replayed or used code. `key` is the instance key
/// (fetched before the transaction: making it needs the writer).
async fn consume_code(
    tx: &mut cove_store::WriteTx,
    key: &[u8; 32],
    user: UserId,
    code: &str,
    now: Timestamp,
) -> Result<bool, Error> {
    let code = totp::normalize(code);
    if totp::looks_like_code(&code) {
        let Some(row) = store::get_totp(&mut *tx, user).await? else {
            return Ok(false);
        };
        if row.confirmed_at.is_none() {
            return Ok(false);
        }
        let step = totp::step_of(now.as_unix_millis());
        let Some(secret) = open_totp(key, &row.secret) else {
            return Ok(false);
        };
        let Some(accepted) = totp::matching_step(&secret, &code, step, row.last_step) else {
            return Ok(false);
        };
        let fresh = store::advance_totp_step(tx, user, accepted).await?;
        if fresh && is_unsealed(&row.secret) {
            store::replace_totp_secret(tx, user, &seal_totp(key, &secret)?).await?;
        }
        return Ok(fresh);
    }
    if code.len() == 10 && code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(store::use_recovery_code(tx, user, &recovery_hash(&code), now).await?);
    }
    Ok(false)
}

// ---------------------------------------------------------------------------------------------------
// Queries

/// Whether the user has a second factor: a confirmed TOTP secret or a registered credential.
///
/// Errors: only internal ones.
pub async fn has_second_factor(ctx: &Ctx, user: UserId) -> Result<bool, Error> {
    Ok(store::has_second_factor(ctx.store().reader(), user).await?)
}

/// Whether the user may sign in with the password for git over HTTP: not when a second factor is set up
/// (they use an access token). For the transport; `System`, the user themself and administrators may ask.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn password_allowed_for_git(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<bool, Error> {
    let id = users::get_user(ctx, &Actor::System, user).await?.id;
    policy::about(actor, id)?;
    Ok(!has_second_factor(ctx, id).await?)
}

/// Whether the second factor (the user's own, and `require_two_factor`) applies to a sign-in of `kind`
/// (E04.17): always to local sign-ins; to those through authentication sources as the instance setting
/// `two_factor_external` says (`password`: password sources only; `all`; `none`).
pub fn applies_to(ctx: &Ctx, kind: SignInKind) -> bool {
    match kind {
        SignInKind::Local => true,
        SignInKind::PasswordSource => ctx.instance().two_factor_external != TwoFactorExternal::None,
        SignInKind::Provider | SignInKind::ReverseProxy => {
            ctx.instance().two_factor_external == TwoFactorExternal::All
        }
    }
}

/// Whether the instance requires a second factor and the user has none: the web interface then sends the
/// user to the security settings after signing in.
///
/// Errors: only internal ones.
pub async fn enrolment_required(ctx: &Ctx, user: UserId, kind: SignInKind) -> Result<bool, Error> {
    if !ctx.instance().require_two_factor || !applies_to(ctx, kind) {
        return Ok(false);
    }
    Ok(!has_second_factor(ctx, user).await?)
}

/// What the user has set up.
///
/// Errors: `Unauthenticated`, `Forbidden` (tokens and `System` have no account of their own).
pub async fn status(ctx: &Ctx, actor: &Actor) -> Result<TwoFactorStatus, Error> {
    let user = policy::own(actor)?;
    let reader = ctx.store().reader();
    let totp = store::get_totp(reader, user).await?;
    let credentials = store::list_credentials(reader, user)
        .await?
        .into_iter()
        .map(credential_of)
        .collect::<Result<Vec<_>, _>>()?;
    let totp_enabled = totp.as_ref().is_some_and(|row| row.confirmed_at.is_some());
    let left = store::count_unused_recovery_codes(reader, user).await?;
    Ok(TwoFactorStatus {
        enabled: totp_enabled || !credentials.is_empty(),
        totp_enabled,
        totp_pending: totp.is_some() && !totp_enabled,
        recovery_codes_left: u32::try_from(left).unwrap_or(0),
        credentials,
        required: ctx.instance().require_two_factor,
    })
}

// ---------------------------------------------------------------------------------------------------
// TOTP enrolment

/// The instance key, for sealing and opening TOTP secrets.
async fn totp_key(ctx: &Ctx) -> Result<[u8; 32], Error> {
    sealing::instance_key(ctx).await
}

async fn enrolment_of(ctx: &Ctx, user: UserId, secret: &[u8]) -> Result<TotpEnrolment, Error> {
    let account = users::get_user(ctx, &Actor::System, UserRef::Id(user)).await?;
    let label = account
        .private
        .as_ref()
        .map_or_else(|| account.name.clone(), |p| p.email.clone());
    Ok(TotpEnrolment {
        secret: totp::base32(secret),
        uri: totp::otpauth_uri(&ctx.instance_name(), &label, secret),
    })
}

/// Starts (or restarts) the enrolment of an authenticator app: a new secret that counts only after
/// [`confirm_totp`]. Users enrol for themselves.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Conflict` with [`codes::TOTP_ENABLED`] (disable it first).
pub async fn begin_totp(ctx: &Ctx, actor: &Actor) -> Result<TotpEnrolment, Error> {
    let user = policy::own(actor)?;
    let secret = random_bytes::<{ totp::SECRET_BYTES }>()?;
    let sealed = seal_totp(&totp_key(ctx).await?, &secret)?;
    let mut tx = ctx.store().write().await?;
    if !store::put_pending_totp(&mut tx, user, &sealed, ctx.now()).await? {
        return Err(Error::conflict(codes::TOTP_ENABLED));
    }
    tx.commit().await?;
    enrolment_of(ctx, user, &secret).await
}

/// The enrolment that was started and not confirmed, if any (so the page can be shown again).
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn pending_totp(ctx: &Ctx, actor: &Actor) -> Result<Option<TotpEnrolment>, Error> {
    let user = policy::own(actor)?;
    match store::get_totp(ctx.store().reader(), user).await? {
        Some(row) if row.confirmed_at.is_none() => {
            let secret = open_totp(&totp_key(ctx).await?, &row.secret).ok_or(Error::Internal)?;
            Ok(Some(enrolment_of(ctx, user, &secret).await?))
        }
        _ => Ok(None),
    }
}

/// Confirms the enrolment with the first code of the app. TOTP is on from now; ten recovery codes are made
/// (replacing older ones) and returned once.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no enrolment was started); `Invalid` on `code`
/// (`incorrect`).
pub async fn confirm_totp(ctx: &Ctx, actor: &Actor, code: &str) -> Result<RecoveryCodes, Error> {
    let user = policy::own(actor)?;
    throttle_check(ctx, user, None)?;
    let key = totp_key(ctx).await?;
    let mut uow = ctx.write(actor).await?;
    let row = store::get_totp(uow.tx(), user).await?.ok_or(Error::NotFound)?;
    if row.confirmed_at.is_some() {
        return Err(Error::conflict(codes::TOTP_ENABLED));
    }
    let now = ctx.now();
    let code = totp::normalize(code);
    let secret = open_totp(&key, &row.secret).ok_or(Error::Internal)?;
    let Some(step) = totp::matching_step(&secret, &code, totp::step_of(now.as_unix_millis()), 0) else {
        drop(uow);
        ctx.sign_ins().failed(&throttle_key(user), None, now);
        return Err(Error::invalid("code", codes::INCORRECT));
    };
    let had = store::has_second_factor(uow.tx(), user).await?;
    store::confirm_totp(uow.tx(), user, now, step).await?;
    let recovery = store_new_recovery_codes(uow.tx(), user, now).await?;
    if !had {
        uow.publish(Event::TwoFactorEnabled(TwoFactorChange::new(user)));
    }
    uow.commit().await?;
    ctx.sign_ins().succeeded(&throttle_key(user));
    tracing::info!(user = %user, "two-factor authentication with an authenticator app enabled");
    Ok(recovery)
}

async fn check_password_and_code(
    ctx: &Ctx,
    user: UserId,
    password: &Password,
    code: Option<&str>,
) -> Result<(), Error> {
    throttle_check(ctx, user, None)?;
    let password_ok = users::verify_password(ctx, user, password).await?;
    let mut code_ok = true;
    if let (Some(code), true) = (code, password_ok) {
        let key = totp_key(ctx).await?;
        let mut tx = ctx.store().write().await?;
        code_ok = consume_code(&mut tx, &key, user, code, ctx.now()).await?;
        if code_ok {
            tx.commit().await?;
        }
    }
    if !password_ok || !code_ok {
        ctx.sign_ins().failed(&throttle_key(user), None, ctx.now());
    }
    let mut v = Validation::new();
    v.check(
        "password",
        if password_ok {
            Ok(())
        } else {
            Err(codes::INCORRECT)
        },
    );
    v.check("code", if code_ok { Ok(()) } else { Err(codes::INCORRECT) });
    v.finish()
}

/// Turns the authenticator app off. Needs the password and a current code (or a recovery code, which is
/// used up). Recovery codes go with it unless a credential remains.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (not enabled), `RateLimited`; `Invalid` on `password`
/// and `code` (`incorrect`).
pub async fn disable_totp(ctx: &Ctx, actor: &Actor, input: DisableTotp) -> Result<(), Error> {
    let user = policy::own(actor)?;
    match store::get_totp(ctx.store().reader(), user).await? {
        Some(row) if row.confirmed_at.is_some() => {}
        _ => return Err(Error::NotFound),
    }
    check_password_and_code(ctx, user, &input.password, Some(&input.code)).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete_totp(uow.tx(), user).await?;
    if store::list_credentials(uow.tx(), user).await?.is_empty() {
        store::delete_recovery_codes(uow.tx(), user).await?;
    }
    if !store::has_second_factor(uow.tx(), user).await? {
        uow.publish(Event::TwoFactorDisabled(TwoFactorChange::new(user)));
    }
    uow.commit().await?;
    ctx.sign_ins().succeeded(&throttle_key(user));
    tracing::info!(user = %user, "authenticator app removed");
    Ok(())
}

/// Replaces the recovery codes by ten new ones, returned once. Needs the password and a second factor.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no second factor set up), `RateLimited`; `Invalid`
/// on `password` (`incorrect`).
pub async fn regenerate_recovery_codes(
    ctx: &Ctx,
    actor: &Actor,
    password: &Password,
) -> Result<RecoveryCodes, Error> {
    let user = policy::own(actor)?;
    if !has_second_factor(ctx, user).await? {
        return Err(Error::NotFound);
    }
    check_password_and_code(ctx, user, password, None).await?;
    let mut tx = ctx.store().write().await?;
    let codes = store_new_recovery_codes(&mut tx, user, ctx.now()).await?;
    tx.commit().await?;
    Ok(codes)
}

/// Removes every second factor of a user (lost device). Administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn reset_two_factor(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<(), Error> {
    policy::administer(actor)?;
    let id = users::get_user(ctx, &Actor::System, user).await?.id;
    let mut uow = ctx.write(&Actor::System).await?;
    let had = store::has_second_factor(uow.tx(), id).await?;
    store::delete_totp(uow.tx(), id).await?;
    store::delete_recovery_codes(uow.tx(), id).await?;
    for credential in store::list_credentials(uow.tx(), id).await? {
        store::delete_credential(uow.tx(), credential.id).await?;
    }
    if had {
        uow.publish(Event::TwoFactorDisabled(TwoFactorChange::new(id)));
    }
    uow.commit().await?;
    tracing::info!(user = %id, "two-factor authentication reset by an administrator");
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Pending sign-ins

/// Starts a pending sign-in for a user whose password was right.
pub(crate) async fn create_challenge(
    ctx: &Ctx,
    user: UserId,
    client: Option<IpAddr>,
) -> Result<PendingSignIn, Error> {
    throttle_check(ctx, user, client)?;
    let secret = ChallengeSecret(random_token()?);
    let now = ctx.now();
    let expires_at = after(now, CHALLENGE_LIFETIME)?;
    let mut tx = ctx.store().write().await?;
    store::delete_expired(&mut tx, now).await?;
    store::insert_challenge(&mut tx, &hex_sha256(secret.expose()), user, now, expires_at).await?;
    tx.commit().await?;
    let methods = methods_of(ctx, user).await?;
    Ok(PendingSignIn {
        secret,
        user,
        methods,
        expires_at,
    })
}

async fn methods_of(ctx: &Ctx, user: UserId) -> Result<Methods, Error> {
    let reader = ctx.store().reader();
    let totp = store::get_totp(reader, user)
        .await?
        .is_some_and(|row| row.confirmed_at.is_some());
    let credentials = !store::list_credentials(reader, user).await?.is_empty();
    let recovery = store::count_unused_recovery_codes(reader, user).await? > 0;
    Ok(Methods {
        code: totp || recovery,
        webauthn: credentials,
    })
}

/// Looks up a pending sign-in by its cookie value: who it is for and how it can be answered.
///
/// Errors: `Unauthenticated` (unknown, ended or malformed).
pub async fn pending_sign_in(ctx: &Ctx, token: &str) -> Result<(UserId, Methods), Error> {
    if !well_formed_token(token) {
        return Err(Error::Unauthenticated);
    }
    let row = store::find_challenge(ctx.store().reader(), &hex_sha256(token))
        .await?
        .filter(|row| row.expires_at > ctx.now())
        .ok_or(Error::Unauthenticated)?;
    Ok((row.user_id, methods_of(ctx, row.user_id).await?))
}

/// Answers a pending sign-in. Returns the user on success and ends the pending sign-in; a wrong answer is
/// counted (five end it, and the account's throttle sees all of them).
pub(crate) async fn answer_challenge(
    ctx: &Ctx,
    token: &str,
    answer: SecondFactorAnswer,
    client: Option<IpAddr>,
) -> Result<UserId, Error> {
    if !well_formed_token(token) {
        return Err(Error::Unauthenticated);
    }
    let hash = hex_sha256(token);
    let row = store::find_challenge(ctx.store().reader(), &hash)
        .await?
        .ok_or(Error::Unauthenticated)?;
    let now = ctx.now();
    if row.expires_at <= now {
        let mut tx = ctx.store().write().await?;
        store::delete_challenge(&mut tx, row.id).await?;
        tx.commit().await?;
        return Err(Error::Unauthenticated);
    }
    let user = row.user_id;
    throttle_check(ctx, user, client)?;
    let accepted = match &answer {
        SecondFactorAnswer::Code(code) => {
            let key = totp_key(ctx).await?;
            let mut tx = ctx.store().write().await?;
            let ok = consume_code(&mut tx, &key, user, code, now).await?;
            if ok {
                store::delete_challenge(&mut tx, row.id).await?;
                tx.commit().await?;
            }
            ok
        }
        SecondFactorAnswer::Webauthn { token, response } => {
            let verified = finish_assertion(ctx, token, response, Some(user), false).await;
            match verified {
                Ok(_) => {
                    let mut tx = ctx.store().write().await?;
                    store::delete_challenge(&mut tx, row.id).await?;
                    tx.commit().await?;
                    true
                }
                Err(Error::Unauthenticated) => false,
                Err(other) => return Err(other),
            }
        }
    };
    if accepted {
        ctx.sign_ins().succeeded(&throttle_key(user));
        return Ok(user);
    }
    ctx.sign_ins().failed(&throttle_key(user), client, now);
    let mut tx = ctx.store().write().await?;
    let failures = store::add_challenge_failure(&mut tx, row.id).await?;
    if failures >= MAX_CHALLENGE_FAILURES {
        store::delete_challenge(&mut tx, row.id).await?;
    }
    tx.commit().await?;
    tracing::info!(user = %user, "second factor refused");
    Err(Error::Unauthenticated)
}

// ---------------------------------------------------------------------------------------------------
// WebAuthn

async fn start_ceremony(
    ctx: &Ctx,
    purpose: &str,
    user: Option<UserId>,
    kind: Option<CredentialKind>,
    challenge: &[u8],
) -> Result<String, Error> {
    let token = random_token()?;
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    store::delete_expired(&mut tx, now).await?;
    store::insert_ceremony(
        &mut tx,
        &NewCeremony {
            token_hash: &hex_sha256(&token),
            purpose,
            user_id: user,
            kind: kind.map(CredentialKind::as_str),
            challenge,
            now,
            expires_at: after(now, CEREMONY_LIFETIME)?,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(token)
}

/// Takes a ceremony of this token and purpose, if it exists and has not ended.
async fn take_ceremony(ctx: &Ctx, token: &str, purpose: &str) -> Result<store::CeremonyRow, Error> {
    if !well_formed_token(token) {
        return Err(Error::Unauthenticated);
    }
    let mut tx = ctx.store().write().await?;
    let row = store::take_ceremony(&mut tx, &hex_sha256(token)).await?;
    tx.commit().await?;
    row.filter(|row| row.purpose == purpose && row.expires_at > ctx.now())
        .ok_or(Error::Unauthenticated)
}

/// Starts the registration of a passkey or security key for the signed-in user.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `credentials` (`out_of_range`: too many).
pub async fn begin_credential_registration(
    ctx: &Ctx,
    actor: &Actor,
    kind: CredentialKind,
) -> Result<WebauthnChallenge, Error> {
    let user = policy::own(actor)?;
    let existing = store::list_credentials(ctx.store().reader(), user).await?;
    if existing.len() >= MAX_CREDENTIALS {
        return Err(Error::invalid("credentials", codes::OUT_OF_RANGE));
    }
    let (_, rp_id) = relying_party(ctx)?;
    let account = users::get_user(ctx, &Actor::System, UserRef::Id(user)).await?;
    let challenge = random_bytes::<CHALLENGE_BYTES>()?;
    let token = start_ceremony(ctx, "register", Some(user), Some(kind), &challenge).await?;
    let exclude: Vec<Vec<u8>> = existing.into_iter().map(|c| c.credential_id).collect();
    let display = if account.display_name.is_empty() {
        account.name.clone()
    } else {
        account.display_name.clone()
    };
    Ok(WebauthnChallenge {
        token,
        options: webauthn::creation_options(&webauthn::CreationOptions {
            rp_id: &rp_id,
            rp_name: &ctx.instance_name(),
            user_handle: &user_handle(user),
            user_name: &account.name,
            display_name: &display,
            challenge: &challenge,
            exclude: &exclude,
            passkey: kind == CredentialKind::Passkey,
        }),
    })
}

/// The user handle the authenticator stores with a passkey: the user id, eight bytes.
fn user_handle(user: UserId) -> [u8; 8] {
    i64::from(user).to_be_bytes()
}

/// Finishes the registration with the browser's answer. The first second factor of a user also makes
/// recovery codes.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `name` (`required`, `too_long`) and `response`
/// (`invalid`: the ceremony ended or the answer is wrong); `Conflict` with [`codes::ALREADY_EXISTS`] (the
/// authenticator is registered already).
pub async fn finish_credential_registration(
    ctx: &Ctx,
    actor: &Actor,
    token: &str,
    name: &str,
    response: &str,
) -> Result<NewCredentialResult, Error> {
    let user = policy::own(actor)?;
    let name = name.trim();
    let mut v = Validation::new();
    v.check(
        "name",
        if name.is_empty() {
            Err(codes::REQUIRED)
        } else if name.chars().count() > CREDENTIAL_NAME_MAX || name.chars().any(char::is_control) {
            Err(codes::TOO_LONG)
        } else {
            Ok(())
        },
    );
    v.finish()?;
    let invalid = || Error::invalid("response", codes::INVALID);
    let ceremony = take_ceremony(ctx, token, "register").await.map_err(|e| match e {
        Error::Unauthenticated => invalid(),
        other => other,
    })?;
    if ceremony.user_id != Some(user) {
        return Err(invalid());
    }
    let kind = ceremony
        .kind
        .as_deref()
        .map(CredentialKind::from_db)
        .transpose()?
        .ok_or_else(invalid)?;
    let (origin, rp_id) = relying_party(ctx)?;
    let registered = webauthn::verify_registration(
        response,
        &ceremony.challenge,
        &origin,
        &rp_id,
        kind == CredentialKind::Passkey,
    )
    .map_err(|failed| {
        tracing::debug!(reason = failed.0, "WebAuthn registration refused");
        invalid()
    })?;

    let now = ctx.now();
    let had_second_factor = has_second_factor(ctx, user).await?;
    let mut uow = ctx.write(actor).await?;
    if store::find_credential(uow.tx(), &registered.credential_id)
        .await?
        .is_some()
    {
        return Err(Error::conflict(codes::ALREADY_EXISTS));
    }
    let id = store::insert_credential(
        uow.tx(),
        &NewCredential {
            user_id: user,
            name,
            kind: kind.as_str(),
            credential_id: &registered.credential_id,
            public_key: &registered.public_key,
            algorithm: registered.algorithm,
            sign_count: i64::from(registered.sign_count),
            now,
        },
    )
    .await?;
    let recovery_codes =
        if !had_second_factor && store::count_unused_recovery_codes(uow.tx(), user).await? == 0 {
            Some(store_new_recovery_codes(uow.tx(), user, now).await?)
        } else {
            None
        };
    if !had_second_factor {
        uow.publish(Event::TwoFactorEnabled(TwoFactorChange::new(user)));
    }
    uow.commit().await?;
    tracing::info!(user = %user, kind = kind.as_str(), "credential registered");
    Ok(NewCredentialResult {
        credential: Credential {
            id,
            name: name.to_owned(),
            kind,
            created_at: now,
            last_used_at: None,
        },
        recovery_codes,
    })
}

/// The credentials of the signed-in user, oldest first.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn list_credentials(ctx: &Ctx, actor: &Actor) -> Result<Vec<Credential>, Error> {
    let user = policy::own(actor)?;
    store::list_credentials(ctx.store().reader(), user)
        .await?
        .into_iter()
        .map(credential_of)
        .collect()
}

/// Renames a credential of the signed-in user.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `name`.
pub async fn rename_credential(ctx: &Ctx, actor: &Actor, id: i64, name: &str) -> Result<(), Error> {
    let user = policy::own(actor)?;
    let name = name.trim();
    let mut v = Validation::new();
    v.check(
        "name",
        if name.is_empty() {
            Err(codes::REQUIRED)
        } else if name.chars().count() > CREDENTIAL_NAME_MAX || name.chars().any(char::is_control) {
            Err(codes::TOO_LONG)
        } else {
            Ok(())
        },
    );
    v.finish()?;
    let mut tx = ctx.store().write().await?;
    match store::get_credential(&mut tx, id).await? {
        Some(row) if row.user_id == user => {}
        _ => return Err(Error::NotFound),
    }
    store::rename_credential(&mut tx, id, name).await?;
    tx.commit().await?;
    Ok(())
}

/// Removes a credential of the signed-in user. Needs the password. Recovery codes go with the last second
/// factor.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`, `RateLimited`; `Invalid` on `password` (`incorrect`).
pub async fn delete_credential(ctx: &Ctx, actor: &Actor, id: i64, password: &Password) -> Result<(), Error> {
    let user = policy::own(actor)?;
    match store::get_credential(ctx.store().reader(), id).await? {
        Some(row) if row.user_id == user => {}
        _ => return Err(Error::NotFound),
    }
    check_password_and_code(ctx, user, password, None).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete_credential(uow.tx(), id).await?;
    let totp = store::get_totp(uow.tx(), user)
        .await?
        .is_some_and(|row| row.confirmed_at.is_some());
    if !totp && store::list_credentials(uow.tx(), user).await?.is_empty() {
        store::delete_recovery_codes(uow.tx(), user).await?;
    }
    if !store::has_second_factor(uow.tx(), user).await? {
        uow.publish(Event::TwoFactorDisabled(TwoFactorChange::new(user)));
    }
    uow.commit().await?;
    ctx.sign_ins().succeeded(&throttle_key(user));
    Ok(())
}

/// Starts a passkey sign-in (no user is known yet): any passkey of the site may answer.
///
/// Errors: only internal ones.
pub async fn begin_passkey_sign_in(ctx: &Ctx) -> Result<WebauthnChallenge, Error> {
    let (_, rp_id) = relying_party(ctx)?;
    let challenge = random_bytes::<CHALLENGE_BYTES>()?;
    let token = start_ceremony(ctx, "passkey", None, None, &challenge).await?;
    Ok(WebauthnChallenge {
        token,
        options: webauthn::request_options(&rp_id, &challenge, &[], true),
    })
}

/// Starts the WebAuthn answer of a pending sign-in: the options list the user's credentials.
///
/// Errors: `Unauthenticated` (no such pending sign-in), `NotFound` (the user has no credential).
pub async fn begin_second_factor_webauthn(
    ctx: &Ctx,
    challenge_token: &str,
) -> Result<WebauthnChallenge, Error> {
    let (user, _) = pending_sign_in(ctx, challenge_token).await?;
    let credentials = store::list_credentials(ctx.store().reader(), user).await?;
    if credentials.is_empty() {
        return Err(Error::NotFound);
    }
    let (_, rp_id) = relying_party(ctx)?;
    let challenge = random_bytes::<CHALLENGE_BYTES>()?;
    let token = start_ceremony(ctx, "second_factor", Some(user), None, &challenge).await?;
    let allow: Vec<Vec<u8>> = credentials.into_iter().map(|c| c.credential_id).collect();
    Ok(WebauthnChallenge {
        token,
        options: webauthn::request_options(&rp_id, &challenge, &allow, false),
    })
}

/// Checks an assertion. With `expected_user` (the second factor of a pending sign-in) the credential must be
/// theirs; without it (a passkey sign-in) the credential must be a passkey, user verification is required
/// and the credential says who signs in. Records the use. `Unauthenticated` for every refusal.
async fn finish_assertion(
    ctx: &Ctx,
    token: &str,
    response: &str,
    expected_user: Option<UserId>,
    passkey_sign_in: bool,
) -> Result<UserId, Error> {
    let purpose = if passkey_sign_in {
        "passkey"
    } else {
        "second_factor"
    };
    let ceremony = take_ceremony(ctx, token, purpose).await?;
    if ceremony.user_id != expected_user {
        return Err(Error::Unauthenticated);
    }
    let refused = |failed: webauthn::Failed| {
        tracing::debug!(reason = failed.0, "WebAuthn assertion refused");
        Error::Unauthenticated
    };
    let assertion = webauthn::parse_assertion(response).map_err(refused)?;
    let credential = store::find_credential(ctx.store().reader(), &assertion.credential_id)
        .await?
        .ok_or(Error::Unauthenticated)?;
    if expected_user.is_some_and(|user| user != credential.user_id) {
        return Err(Error::Unauthenticated);
    }
    if passkey_sign_in {
        if credential.kind != CredentialKind::Passkey.as_str() {
            return Err(Error::Unauthenticated);
        }
        // A passkey names its user: when the authenticator reports the handle it must be this user's.
        if let Some(handle) = &assertion.user_handle
            && handle.as_slice() != user_handle(credential.user_id)
        {
            return Err(Error::Unauthenticated);
        }
    }
    let (origin, rp_id) = relying_party(ctx)?;
    let count = webauthn::verify_assertion(
        &assertion,
        &ceremony.challenge,
        &origin,
        &rp_id,
        &credential.public_key,
        credential.algorithm,
        passkey_sign_in,
    )
    .map_err(refused)?;
    // The counter must grow when the authenticator has one; a counter that does not suggests a clone.
    let stored = u32::try_from(credential.sign_count).unwrap_or(u32::MAX);
    if (count != 0 || stored != 0) && count <= stored {
        tracing::warn!(user = %credential.user_id, "WebAuthn signature counter did not grow: possible cloned authenticator");
        return Err(Error::Unauthenticated);
    }
    let mut tx = ctx.store().write().await?;
    store::touch_credential(&mut tx, credential.id, i64::from(count), ctx.now()).await?;
    tx.commit().await?;
    Ok(credential.user_id)
}

/// Finishes a passkey sign-in: the user the passkey belongs to. The session is made by
/// [`sessions::sign_in_with_passkey`](crate::sessions::sign_in_with_passkey).
///
/// Errors: `Unauthenticated` for every refusal.
pub(crate) async fn finish_passkey_sign_in(ctx: &Ctx, token: &str, response: &str) -> Result<UserId, Error> {
    finish_assertion(ctx, token, response, None, true).await
}

/// Deletes pending sign-ins and ceremonies that ended, for a periodic job. `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn purge_expired(ctx: &Ctx, actor: &Actor) -> Result<u64, Error> {
    policy::system(actor)?;
    let mut tx = ctx.store().write().await?;
    let gone = store::delete_expired(&mut tx, ctx.now()).await?;
    tx.commit().await?;
    Ok(gone)
}

#[cfg(test)]
pub(crate) mod testing {
    //! A software authenticator for the tests: makes the answers a browser would send.

    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    use super::webauthn::b64;

    /// The unsealed secret of a stored TOTP row, for tests that compute the code an app would show.
    pub(crate) async fn totp_secret(ctx: &crate::ctx::Ctx, stored: &[u8]) -> Vec<u8> {
        let key = super::totp_key(ctx).await.unwrap();
        super::open_totp(&key, stored).unwrap()
    }

    pub(crate) struct Authenticator {
        key: EcdsaKeyPair,
        pub(crate) credential_id: Vec<u8>,
        pub(crate) counter: u32,
        pub(crate) user_handle: Option<Vec<u8>>,
    }

    impl Authenticator {
        pub(crate) fn new(seed: u8) -> Self {
            let rng = SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
            Self {
                key: EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap(),
                credential_id: vec![seed; 32],
                counter: 0,
                user_handle: None,
            }
        }

        fn cose_key(&self) -> Vec<u8> {
            let public = self.key.public_key().as_ref();
            let mut out = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01];
            out.extend_from_slice(&[0x21, 0x58, 0x20]);
            out.extend_from_slice(&public[1..33]);
            out.extend_from_slice(&[0x22, 0x58, 0x20]);
            out.extend_from_slice(&public[33..65]);
            out
        }

        fn client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
            json!({"type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false})
                .to_string()
                .into_bytes()
        }

        /// The registration answer for `options` (the JSON of a [`WebauthnChallenge`](super::WebauthnChallenge)).
        pub(crate) fn register(
            &mut self,
            options: &serde_json::Value,
            origin: &str,
            verified: bool,
        ) -> String {
            let challenge = options["challenge"].as_str().unwrap();
            let rp_id = options["rp"]["id"].as_str().unwrap();
            let mut auth = Sha256::digest(rp_id.as_bytes()).to_vec();
            auth.push(0x41 | if verified { 0x04 } else { 0 });
            auth.extend_from_slice(&self.counter.to_be_bytes());
            auth.extend_from_slice(&[0u8; 16]);
            auth.extend_from_slice(&(self.credential_id.len() as u16).to_be_bytes());
            auth.extend_from_slice(&self.credential_id);
            auth.extend_from_slice(&self.cose_key());
            // {"fmt": "none", "attStmt": {}, "authData": h'..'}
            let mut object = vec![0xa3, 0x63];
            object.extend_from_slice(b"fmt");
            object.extend_from_slice(&[0x64]);
            object.extend_from_slice(b"none");
            object.push(0x67);
            object.extend_from_slice(b"attStmt");
            object.push(0xa0);
            object.push(0x68);
            object.extend_from_slice(b"authData");
            object.extend_from_slice(&[0x59, (auth.len() >> 8) as u8, auth.len() as u8]);
            object.extend_from_slice(&auth);
            json!({
                "id": b64(&self.credential_id),
                "response": {
                    "clientDataJSON": b64(&Self::client_data("webauthn.create", challenge, origin)),
                    "attestationObject": b64(&object),
                }
            })
            .to_string()
        }

        /// The assertion for `options`.
        pub(crate) fn assert(&mut self, options: &serde_json::Value, origin: &str, verified: bool) -> String {
            let challenge = options["challenge"].as_str().unwrap();
            let rp_id = options["rpId"].as_str().unwrap();
            self.counter += 1;
            let mut auth = Sha256::digest(rp_id.as_bytes()).to_vec();
            auth.push(0x01 | if verified { 0x04 } else { 0 });
            auth.extend_from_slice(&self.counter.to_be_bytes());
            let client = Self::client_data("webauthn.get", challenge, origin);
            let mut message = auth.clone();
            message.extend_from_slice(&Sha256::digest(&client));
            let signature = self.key.sign(&SystemRandom::new(), &message).unwrap();
            json!({
                "id": b64(&self.credential_id),
                "response": {
                    "clientDataJSON": b64(&client),
                    "authenticatorData": b64(&auth),
                    "signature": b64(signature.as_ref()),
                    "userHandle": self.user_handle.as_ref().map(|h| b64(h)),
                }
            })
            .to_string()
        }
    }
}
