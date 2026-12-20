//! Browser sessions (E03.16): sign in with a password, resolve a session value to its actor, sign out,
//! revoke one or all sessions of a user, and the CSRF tokens bound to a session.
//!
//! # Session values
//!
//! A session's value (its id as the browser knows it) is 256 bits from the system's random source, written
//! as 43 base64url characters ([`SessionSecret`]). It lives only in the browser's cookie: the database
//! keeps its SHA-256 hash, the value is never logged, stored or returned again. [`sign_in`] always creates
//! a new session with a new value and deletes the session the browser presented before, if any: a value
//! an attacker planted in a browser before the sign-in (session fixation) is never upgraded to a signed-in
//! session.
//!
//! # Expiry
//!
//! A session ends [`SESSION_LIFETIME`] after the sign-in, or when it was not used for [`SESSION_IDLE`].
//! Its use is recorded at most once a minute. A disabled user's sessions stop working at once; whether the
//! user is an administrator is read on every request, so a changed role applies at the next one.
//!
//! # CSRF tokens
//!
//! A form that changes state carries a token bound to the browser: [`csrf_token`] derives it from the
//! session value (a SHA-256 of a fixed label and the value, so a token reveals nothing about the value),
//! or, for a visitor not signed in (the sign-in form itself), from a random [`CsrfSeed`] the interface
//! keeps in its own cookie. [`csrf_valid`] checks a presented token in constant time. The token changes
//! with the session, so a token from before a sign-in is worthless after it.
//!
//! # Second factor
//!
//! Users with a second factor ([`crate::twofa`]) are signed in in two steps: [`begin_sign_in`] checks the
//! password and answers [`SignInStep::SecondFactor`], [`complete_second_factor`] checks the answer and only
//! then creates the session. Passkeys sign in on their own ([`sign_in_with_passkey`]).
//!
//! # Throttling
//!
//! Failed sign-ins are throttled per account and per client address ([`throttle`]); while blocked,
//! [`sign_in`] answers `RateLimited` without checking the password.
//!
//! # Devices and rotation (E04.10)
//!
//! A session remembers a short summary of the browser and operating system it was created with
//! ([`summarize_user_agent`]; the raw header is never stored) and the client address. [`list_sessions`]
//! shows them with the time of the last use; [`revoke_session`] and [`revoke_sessions_except`] end some.
//! When privileges change (sign-in, password change, second-factor change, administrator flag),
//! [`rotate_sessions_of`] ends the user's other sessions and gives the one that stays a new value. A sign-in
//! from a device no current session of the user has publishes [`Event::NewDeviceSignIn`] (a mail follows with
//! M26).
//!
//! Who may do what is decided in `policy.rs`.

mod policy;
pub mod throttle;

pub use throttle::SignInLimits;
pub(crate) use throttle::SignInThrottle;

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::Timestamp;
use cove_store::ids::{SessionId, UserId};
use cove_store::sessions::{self as store, NewSession};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::actor::{Actor, ActorRef, UserActor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, NewDeviceSignIn};
use crate::security_log::{self, NewEntry, Outcome, kinds};
use crate::twofa::{self, PendingSignIn, SecondFactorAnswer};
use crate::users::{self, Credentials, User, UserRef};

/// A session ends this long after the sign-in at the latest.
pub const SESSION_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A session ends when it was not used for this long.
pub const SESSION_IDLE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The most sessions a user keeps; a sign-in beyond it ends the least recently used.
pub const MAX_SESSIONS_PER_USER: u32 = 50;
/// The longest user agent header looked at for the device summary.
const USER_AGENT_MAX_BYTES: usize = 512;
/// A use is recorded at most this often per session.
const TOUCH_GAP_MILLIS: i64 = 60_000;
/// Random bytes of a session value and of a CSRF seed.
const RANDOM_BYTES: usize = 32;
/// Characters of their base64url form.
const VALUE_LEN: usize = 43;
/// The label in front of a value when a CSRF token is derived from it.
const CSRF_LABEL: &[u8] = b"ferabido-cove csrf v1\0";

/// The value of a session, as set in the browser's cookie. `Debug` prints `SessionSecret(***)`; it has no
/// `Display`, `Serialize` or `Deserialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionSecret(String);

impl SessionSecret {
    /// The value, for the cookie.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionSecret(***)")
    }
}

/// A random value a visitor who is not signed in keeps in a cookie, so the forms they see (the sign-in
/// form) carry a CSRF token bound to their browser. Made by [`new_csrf_seed`]; `Debug` prints
/// `CsrfSeed(***)`.
#[derive(Clone, PartialEq, Eq)]
pub struct CsrfSeed(String);

impl CsrfSeed {
    /// The value, for the cookie.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CsrfSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CsrfSeed(***)")
    }
}

/// How a session was started (E04.17). The instance setting `two_factor_external`
/// ([`TwoFactorExternal`](crate::instance::TwoFactorExternal)) decides per kind whether the second factor and
/// `require_two_factor` apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInKind {
    /// A local password or a passkey: the second factor always applies.
    #[default]
    Local,
    /// A password checked by an authentication source (LDAP, SMTP).
    PasswordSource,
    /// An OpenID Connect or OAuth2 provider vouched for the person.
    Provider,
    /// The trusted reverse proxy vouched for the person.
    ReverseProxy,
}

impl SignInKind {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::PasswordSource => "password_source",
            Self::Provider => "provider",
            Self::ReverseProxy => "reverse_proxy",
        }
    }

    /// Parses the stored name; an unknown one is a local sign-in (the strictest).
    pub fn from_stored(text: &str) -> Self {
        match text {
            "password_source" => Self::PasswordSource,
            "provider" => Self::Provider,
            "reverse_proxy" => Self::ReverseProxy,
            _ => Self::Local,
        }
    }
}

/// A session, without its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Session {
    /// How the user signed in.
    pub sign_in_kind: SignInKind,
    /// The id (not the value).
    pub id: SessionId,
    /// The signed-in user.
    pub user: UserId,
    /// When the user signed in.
    pub created_at: Timestamp,
    /// When the session was last used, to the minute.
    pub last_seen_at: Timestamp,
    /// When it ends at the latest; it ends earlier after [`SESSION_IDLE`] without use.
    pub expires_at: Timestamp,
    /// A short summary of the browser and system (`Firefox, Linux`); empty when unknown.
    pub device: String,
    /// The client address at sign-in; absent when unknown.
    pub address: Option<String>,
}

impl Session {
    fn from_row(row: store::SessionRow) -> Session {
        Session {
            id: row.id,
            user: row.user_id,
            created_at: row.created_at,
            last_seen_at: row.last_seen_at,
            expires_at: row.expires_at,
            device: row.device,
            address: (!row.address.is_empty()).then_some(row.address),
            sign_in_kind: SignInKind::from_stored(&row.sign_in_kind),
        }
    }
}

/// A resolved session and the actor it stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActiveSession {
    /// The session.
    pub session: Session,
    /// The signed-in user as an actor ([`Actor::User`]).
    pub actor: Actor,
}

/// The result of [`sign_in`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SignedIn {
    /// The new session.
    pub session: Session,
    /// Its value, for the cookie; never available again.
    pub secret: SessionSecret,
    /// The user, with the private fields.
    pub user: User,
    /// The signed-in user as an actor.
    pub actor: Actor,
}

/// Input of [`sign_in`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SignIn {
    /// The user's name or e-mail address and the password.
    pub credentials: Credentials,
    /// The client's address, for the throttle; `None` when unknown.
    pub client: Option<IpAddr>,
    /// The session value the browser presented, if any: that session is ended (rotation).
    pub previous: Option<String>,
    /// The `User-Agent` header of the request, summarised for the session's device; `None` when unknown.
    pub user_agent: Option<String>,
}

impl SignIn {
    /// A sign-in with `credentials` from `client`, without a previous session.
    pub fn new(credentials: Credentials, client: Option<IpAddr>) -> Self {
        Self {
            credentials,
            client,
            previous: None,
            user_agent: None,
        }
    }

    /// The `User-Agent` header of the request, for the device summary.
    pub fn user_agent(mut self, header: Option<&str>) -> Self {
        self.user_agent = header.map(str::to_owned);
        self
    }

    /// The session value the browser presented, ended by the sign-in.
    pub fn previous(mut self, value: Option<String>) -> Self {
        self.previous = value;
        self
    }
}

/// What the password step of a sign-in led to.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignInStep {
    /// The user has no second factor: signed in.
    Done(Box<SignedIn>),
    /// The password was right and the user has a second factor: answer it with
    /// [`complete_second_factor`] (the secret value goes into a cookie, see [`PendingSignIn`]).
    SecondFactor(PendingSignIn),
}

/// Signs a user in with a password and creates a new session, for users without a second factor. The
/// session the browser presented before, if any, is ended, so the value always changes on sign-in. The actor
/// asking does not matter (the credentials decide); pass the actor of the request.
///
/// Failed attempts are throttled per account and per client address; while blocked the password is not
/// checked. Unknown users, wrong passwords and users without a password are all `Unauthenticated` and
/// take the same time.
///
/// A user with a second factor ([`twofa`]) is not signed in by the password alone: this answers `Conflict`
/// with [`codes::SECOND_FACTOR_REQUIRED`]. Interfaces that can ask
/// for the second factor use [`begin_sign_in`].
///
/// Errors: `Unauthenticated`, `Forbidden` (a disabled user with the right password), `RateLimited`,
/// `Conflict` (second factor required).
pub async fn sign_in(ctx: &Ctx, actor: &Actor, input: SignIn) -> Result<SignedIn, Error> {
    match begin_sign_in(ctx, actor, input).await? {
        SignInStep::Done(signed) => Ok(*signed),
        SignInStep::SecondFactor(_) => Err(Error::conflict(codes::SECOND_FACTOR_REQUIRED)),
    }
}

/// The password step of a sign-in (the checks of [`sign_in`]): a user without a second factor is signed in
/// at once, one with a second factor gets a pending sign-in that [`complete_second_factor`] finishes.
///
/// Errors: as [`sign_in`], except `Conflict`.
pub async fn begin_sign_in(ctx: &Ctx, actor: &Actor, input: SignIn) -> Result<SignInStep, Error> {
    let account = input.credentials.login.to_lowercase();
    let throttle = ctx.sign_ins();
    if let Err(retry_after) = throttle.check(&account, input.client, ctx.now()) {
        tracing::info!("sign-in refused: too many failed attempts");
        security_log::record(
            ctx,
            &Actor::Anonymous,
            NewEntry::new(kinds::SIGN_IN).outcome(Outcome::Blocked),
        )
        .await;
        return Err(Error::RateLimited { retry_after });
    }
    let login_text = input.credentials.login.clone();
    let password_text = input.credentials.password.clone();
    let authenticated = match users::authenticate(ctx, actor, input.credentials).await {
        Ok(authenticated) => authenticated,
        Err(Error::Unauthenticated) => {
            // Local accounts did not accept the credentials: the password sources (LDAP, SMTP) may.
            if let Some(authenticated) =
                crate::auth_sources::password_sign_in(ctx, &login_text, &password_text).await?
            {
                throttle.succeeded(&account);
                return external_step(
                    ctx,
                    authenticated,
                    SignInKind::PasswordSource,
                    input.previous.as_deref(),
                    input.client,
                    input.user_agent.as_deref(),
                    None,
                )
                .await;
            }
            throttle.failed(&account, input.client, ctx.now());
            record_failed_sign_in(ctx, &account, "wrong_credentials").await;
            return Err(Error::Unauthenticated);
        }
        Err(Error::Forbidden) => {
            record_failed_sign_in(ctx, &account, "disabled").await;
            return Err(Error::Forbidden);
        }
        Err(other) => return Err(other),
    };
    if twofa::has_second_factor(ctx, authenticated.user.id).await? {
        // The account's failures are not forgotten before the second factor is answered: otherwise a
        // stolen password would allow endless guessing of codes.
        let pending = twofa::create_challenge(ctx, authenticated.user.id, input.client).await?;
        return Ok(SignInStep::SecondFactor(pending));
    }
    throttle.succeeded(&account);
    start_session(
        ctx,
        authenticated,
        input.previous.as_deref(),
        input.client,
        input.user_agent.as_deref(),
    )
    .await
    .map(|signed| SignInStep::Done(Box::new(signed)))
}

/// The step after a sign-in that an authentication source or the reverse proxy vouched for (E04.17): when
/// the setting `two_factor_external` applies to `kind` and the user has a second factor, a pending sign-in
/// that [`complete_second_factor`] finishes; otherwise the session starts at once.
pub(crate) async fn external_step(
    ctx: &Ctx,
    authenticated: users::Authenticated,
    kind: SignInKind,
    previous: Option<&str>,
    client: Option<IpAddr>,
    user_agent: Option<&str>,
    method: Option<&str>,
) -> Result<SignInStep, Error> {
    if twofa::applies_to(ctx, kind) && twofa::has_second_factor(ctx, authenticated.user.id).await? {
        let pending = twofa::create_challenge(ctx, authenticated.user.id, client).await?;
        return Ok(SignInStep::SecondFactor(pending));
    }
    start_session_by(ctx, authenticated, previous, client, user_agent, method, kind)
        .await
        .map(|signed| SignInStep::Done(Box::new(signed)))
}

/// Answers a pending sign-in with the second factor and signs in. `token` is the secret value of the
/// [`PendingSignIn`] (the browser's cookie); `previous` the session value the browser presented, ended like
/// in [`sign_in`].
///
/// Errors: `Unauthenticated` (a wrong answer, an unknown or ended pending sign-in; five wrong answers end
/// it), `RateLimited`, `Forbidden` (the account was disabled meanwhile).
pub async fn complete_second_factor(
    ctx: &Ctx,
    token: &str,
    answer: SecondFactorAnswer,
    client: Option<IpAddr>,
    user_agent: Option<&str>,
    previous: Option<&str>,
) -> Result<SignedIn, Error> {
    // The account's backoff and the limit of five answers per pending sign-in are in `twofa`; failures
    // are logged here.
    let user = match twofa::answer_challenge(ctx, token, answer, client).await {
        Ok(user) => user,
        Err(error @ (Error::Unauthenticated | Error::RateLimited { .. })) => {
            let (outcome, reason) = match error {
                Error::Unauthenticated => (Outcome::Failed, "wrong_answer"),
                _ => (Outcome::Blocked, "backoff"),
            };
            security_log::record(
                ctx,
                &Actor::Anonymous,
                NewEntry::new(kinds::SIGN_IN)
                    .outcome(outcome)
                    .detail("reason", reason)
                    .detail("step", "second_factor"),
            )
            .await;
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    let authenticated = users::authenticated_for(ctx, user).await?;
    start_session(ctx, authenticated, previous, client, user_agent).await
}

/// Runs a sign-in step that answers a secret (a passkey) under the sign-in backoff: after
/// repeated failures from one client address the step is refused with `RateLimited` without being tried,
/// every failure is written into the security log, and a success clears the failures. The throttle key is
/// the step's name plus the address, since the account is not known before the answer is right.
async fn guarded_step<T>(
    ctx: &Ctx,
    step: &str,
    client: Option<IpAddr>,
    attempt: impl std::future::Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let key = format!(
        "\u{1}{step}:{}",
        client.map(|c| c.to_string()).unwrap_or_default()
    );
    let throttle = ctx.sign_ins();
    if let Err(retry_after) = throttle.check(&key, client, ctx.now()) {
        security_log::record(
            ctx,
            &Actor::Anonymous,
            NewEntry::new(kinds::SIGN_IN)
                .outcome(Outcome::Blocked)
                .detail("step", step),
        )
        .await;
        return Err(Error::RateLimited { retry_after });
    }
    match attempt.await {
        Ok(value) => {
            throttle.succeeded(&key);
            Ok(value)
        }
        Err(Error::Unauthenticated) => {
            throttle.failed(&key, client, ctx.now());
            security_log::record(
                ctx,
                &Actor::Anonymous,
                NewEntry::new(kinds::SIGN_IN)
                    .outcome(Outcome::Failed)
                    .detail("reason", "wrong_answer")
                    .detail("step", step),
            )
            .await;
            Err(Error::Unauthenticated)
        }
        Err(other) => Err(other),
    }
}

/// Signs in with a passkey (no password, no further step): `ceremony` and `response` are the token and the
/// answer of a [`twofa::begin_passkey_sign_in`] ceremony.
///
/// Errors: `Unauthenticated` (every refusal), `Forbidden` (a disabled account).
pub async fn sign_in_with_passkey(
    ctx: &Ctx,
    ceremony: &str,
    response: &str,
    client: Option<IpAddr>,
    user_agent: Option<&str>,
    previous: Option<&str>,
) -> Result<SignedIn, Error> {
    let user = guarded_step(
        ctx,
        "passkey",
        client,
        twofa::finish_passkey_sign_in(ctx, ceremony, response),
    )
    .await?;
    let authenticated = users::authenticated_for(ctx, user).await?;
    start_session(ctx, authenticated, previous, client, user_agent).await
}

/// Creates the session of an authenticated user and ends the one the browser presented.
pub(crate) async fn start_session(
    ctx: &Ctx,
    authenticated: users::Authenticated,
    previous: Option<&str>,
    client: Option<IpAddr>,
    user_agent: Option<&str>,
) -> Result<SignedIn, Error> {
    start_session_by(
        ctx,
        authenticated,
        previous,
        client,
        user_agent,
        None,
        SignInKind::Local,
    )
    .await
}

/// [`start_session`] for a sign-in that is not a password sign-in; `method` goes into the security log.
pub(crate) async fn start_session_by(
    ctx: &Ctx,
    authenticated: users::Authenticated,
    previous: Option<&str>,
    client: Option<IpAddr>,
    user_agent: Option<&str>,
    method: Option<&str>,
    kind: SignInKind,
) -> Result<SignedIn, Error> {
    let secret = SessionSecret(random_value()?);
    let hash = hash_value(secret.expose());
    let user_id = authenticated.user.id;
    let mut uow = ctx.write(&authenticated.actor).await?;
    let now = uow.now();
    if let Some(previous) = previous.filter(|v| well_formed(v))
        && let Some(old) = store::find_by_hash(uow.tx(), &hash_value(previous)).await?
    {
        store::delete(uow.tx(), old.session.id).await?;
    }
    store::delete_ended(uow.tx(), now, idle_cutoff(now), Some(user_id)).await?;
    store::delete_beyond(uow.tx(), user_id, MAX_SESSIONS_PER_USER - 1).await?;
    let device = user_agent.map(summarize_user_agent).unwrap_or_default();
    let address = client.map(|ip| ip.to_string()).unwrap_or_default();
    let new_device = !store::has_device(uow.tx(), user_id, &device).await?;
    let mut entry = NewEntry::new(kinds::SIGN_IN).subject(user_id);
    if let Some(method) = method {
        entry = entry.detail("method", method);
    }
    uow.audit(entry);
    let expires_at = now.checked_add(SESSION_LIFETIME).ok_or(Error::Internal)?;
    let id = store::insert(
        uow.tx(),
        &NewSession {
            user_id,
            session_hash: &hash,
            now,
            expires_at,
            device: &device,
            address: &address,
            sign_in_kind: kind.as_str(),
        },
    )
    .await?;
    if new_device {
        uow.publish(Event::NewDeviceSignIn(NewDeviceSignIn::new(
            user_id,
            id,
            device.clone(),
            (!address.is_empty()).then(|| address.clone()),
        )));
    }
    uow.commit().await?;
    tracing::debug!(session = %id, user = %user_id, "signed in");
    Ok(SignedIn {
        session: Session {
            id,
            user: user_id,
            created_at: now,
            last_seen_at: now,
            expires_at,
            device,
            address: (!address.is_empty()).then_some(address),
            sign_in_kind: kind,
        },
        secret,
        user: authenticated.user,
        actor: authenticated.actor,
    })
}

/// Writes the failed sign-in into the security log. The login that was tried is not stored (people type
/// passwords into the name field); the account is, when the login names one.
async fn record_failed_sign_in(ctx: &Ctx, account: &str, reason: &str) {
    let mut entry = NewEntry::new(kinds::SIGN_IN)
        .outcome(Outcome::Failed)
        .detail("reason", reason);
    if let Ok(Some(found)) = cove_store::users::find_login(ctx.store().reader(), account).await {
        entry = entry.subject(found.user.id);
    }
    security_log::record(ctx, &Actor::Anonymous, entry).await;
}

/// Resolves a presented session value to its session and actor. An unknown, ended or malformed value and
/// the session of a disabled user are all `Unauthenticated`, not told apart. An ended session is deleted.
/// The use is recorded at most once a minute.
///
/// Errors: `Unauthenticated`.
pub async fn authenticate_session(ctx: &Ctx, value: &str) -> Result<ActiveSession, Error> {
    if !well_formed(value) {
        return Err(Error::Unauthenticated);
    }
    let found = store::find_by_hash(ctx.store().reader(), &hash_value(value))
        .await?
        .ok_or(Error::Unauthenticated)?;
    let now = ctx.now();
    let row = found.session;
    if row.expires_at <= now || row.last_seen_at <= idle_cutoff(now) {
        end(ctx, row.id).await;
        return Err(Error::Unauthenticated);
    }
    if found.owner_state != "active" {
        return Err(Error::Unauthenticated);
    }
    let mut last_seen_at = row.last_seen_at;
    if now.as_unix_millis() - row.last_seen_at.as_unix_millis() >= TOUCH_GAP_MILLIS {
        touch(ctx, row.id, now).await;
        last_seen_at = now;
    }
    let actor = Actor::User(UserActor::new(row.user_id, found.owner_is_admin));
    let mut session = Session::from_row(row);
    session.last_seen_at = last_seen_at;
    Ok(ActiveSession { actor, session })
}

/// Signs out: ends the session with this value. An unknown value is fine (nothing to end).
///
/// Errors: only internal ones.
pub async fn sign_out(ctx: &Ctx, value: &str) -> Result<(), Error> {
    if !well_formed(value) {
        return Ok(());
    }
    let mut tx = ctx.store().write().await?;
    if let Some(found) = store::find_by_hash(&mut tx, &hash_value(value)).await? {
        store::delete(&mut tx, found.session.id).await?;
        let user = found.session.user_id;
        security_log::insert(
            &mut tx,
            ActorRef::User { user },
            ctx.now(),
            NewEntry::new(kinds::SIGN_OUT).subject(user),
        )
        .await?;
        tracing::debug!(session = %found.session.id, user = %user, "signed out");
    }
    tx.commit().await?;
    Ok(())
}

/// Ends one session. Users end their own sessions; administrators and `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no such session, or not the actor's to know).
pub async fn revoke_session(ctx: &Ctx, actor: &Actor, session: SessionId) -> Result<(), Error> {
    policy::signed_in(actor)?;
    let mut uow = ctx.write(actor).await?;
    let row = store::get(uow.tx(), session).await?.ok_or(Error::NotFound)?;
    policy::access_existing(actor, row.user_id)?;
    store::delete(uow.tx(), session).await?;
    uow.audit(NewEntry::new(kinds::SESSION_REVOKED).subject(row.user_id));
    uow.commit().await?;
    tracing::debug!(session = %session, user = %row.user_id, "session revoked");
    Ok(())
}

/// Ends every session of a user and returns how many there were. Users end their own; administrators
/// and `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user).
pub async fn revoke_sessions(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<u64, Error> {
    policy::signed_in(actor)?;
    let owner = users::get_user(ctx, &Actor::System, user).await?.id;
    policy::access(actor, owner)?;
    let mut uow = ctx.write(actor).await?;
    let ended = store::delete_of_user(uow.tx(), owner).await?;
    uow.audit(
        NewEntry::new(kinds::SESSIONS_REVOKED)
            .subject(owner)
            .detail("ended", ended),
    );
    uow.commit().await?;
    tracing::debug!(user = %owner, ended, "all sessions of a user revoked");
    Ok(ended)
}

/// Lists the sessions of a user that have not ended, most recently used first (at most
/// [`MAX_SESSIONS_PER_USER`]). Users list their own (without `user`); administrators and `System` anyone's.
/// A token needs `read:user`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user); `Invalid` on `user` (`required` for
/// `System` without one).
pub async fn list_sessions(ctx: &Ctx, actor: &Actor, user: Option<UserRef>) -> Result<Vec<Session>, Error> {
    policy::signed_in(actor)?;
    let owner = owner_of(ctx, actor, user).await?;
    policy::access_read(actor, owner)?;
    let now = ctx.now();
    let rows = store::list_of_user(
        ctx.store().reader(),
        owner,
        now,
        idle_cutoff(now),
        MAX_SESSIONS_PER_USER,
    )
    .await?;
    Ok(rows.into_iter().map(Session::from_row).collect())
}

/// One session of the actor (or of anyone, for administrators and `System`); anyone else learns
/// `NotFound`. Does not return the value.
///
/// Errors: `Unauthenticated`, `NotFound`.
pub async fn get_session(ctx: &Ctx, actor: &Actor, session: SessionId) -> Result<Session, Error> {
    policy::signed_in(actor)?;
    let row = store::get(ctx.store().reader(), session)
        .await?
        .ok_or(Error::NotFound)?;
    policy::access_existing(actor, row.user_id)?;
    Ok(Session::from_row(row))
}

async fn owner_of(ctx: &Ctx, actor: &Actor, user: Option<UserRef>) -> Result<UserId, Error> {
    match (user, actor.user_id()) {
        (Some(user), _) => Ok(users::get_user(ctx, &Actor::System, user).await?.id),
        (None, Some(id)) => Ok(id),
        (None, None) => Err(Error::invalid("user", crate::error::codes::REQUIRED)),
    }
}

/// Ends every session of a user except `keep` and returns how many ended. Users end their own;
/// administrators and `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user).
pub async fn revoke_sessions_except(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    keep: Option<SessionId>,
) -> Result<u64, Error> {
    policy::signed_in(actor)?;
    let owner = users::get_user(ctx, &Actor::System, user).await?.id;
    policy::access(actor, owner)?;
    let mut uow = ctx.write(actor).await?;
    let ended = store::delete_of_user_except(uow.tx(), owner, keep).await?;
    uow.audit(
        NewEntry::new(kinds::SESSIONS_REVOKED)
            .subject(owner)
            .detail("ended", ended)
            .detail("kept_one", keep.is_some()),
    );
    uow.commit().await?;
    tracing::debug!(user = %owner, ended, "other sessions of a user revoked");
    Ok(ended)
}

/// The result of [`rotate_sessions_of`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Rotated {
    /// How many other sessions ended.
    pub ended: u64,
    /// The new value of the kept session, for the browser's cookie; `None` when no session was kept (or
    /// it no longer exists).
    pub secret: Option<SessionSecret>,
}

/// Rotation after a change of privileges (password, second factor, administrator flag): ends every
/// session of the user except `keep` and gives `keep` a new value, so a value an attacker saw before
/// the change is worthless. The interface sets the returned value as the browser's cookie. Without `keep`
/// every session ends. Users rotate their own; administrators and `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user).
pub async fn rotate_sessions_of(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    keep: Option<SessionId>,
) -> Result<Rotated, Error> {
    policy::signed_in(actor)?;
    let owner = users::get_user(ctx, &Actor::System, user).await?.id;
    policy::access(actor, owner)?;
    let mut uow = ctx.write(actor).await?;
    let rotated = rotate_in(uow.tx(), owner, keep).await?;
    uow.audit(
        NewEntry::new(kinds::SESSIONS_ROTATED)
            .subject(owner)
            .detail("ended", rotated.ended),
    );
    uow.commit().await?;
    Ok(rotated)
}

/// [`rotate_sessions_of`] inside a transaction of the caller, without a permission check: the caller
/// (a service that changed the user's privileges) decided already.
pub(crate) async fn rotate_in(
    tx: &mut cove_store::WriteTx,
    owner: UserId,
    keep: Option<SessionId>,
) -> Result<Rotated, Error> {
    let ended = store::delete_of_user_except(tx, owner, keep).await?;
    let mut secret = None;
    if let Some(keep) = keep {
        let fresh = SessionSecret(random_value()?);
        if store::get(&mut *tx, keep)
            .await?
            .is_some_and(|row| row.user_id == owner)
            && store::replace_hash(tx, keep, &hash_value(fresh.expose())).await?
        {
            secret = Some(fresh);
        }
    }
    tracing::debug!(user = %owner, ended, rotated = secret.is_some(), "sessions rotated");
    Ok(Rotated { ended, secret })
}

/// A short, language-neutral summary of a `User-Agent` header: `Firefox, Linux`, `Chrome, Windows`,
/// `Safari, iOS`. Only the browser family and the operating system family are kept, so the stored text
/// is not a fingerprint. Empty when neither is recognised.
pub fn summarize_user_agent(header: &str) -> String {
    let mut end = header.len().min(USER_AGENT_MAX_BYTES);
    while !header.is_char_boundary(end) {
        end -= 1;
    }
    let ua = &header[..end];
    let has = |needle: &str| ua.contains(needle);
    // Order matters: most browsers also claim to be Chrome or Safari.
    let browser = if has("Edg/") || has("Edge/") || has("EdgA/") || has("EdgiOS/") {
        Some("Edge")
    } else if has("OPR/") || has("Opera") {
        Some("Opera")
    } else if has("Firefox/") || has("FxiOS/") {
        Some("Firefox")
    } else if has("Chrome/") || has("CriOS/") || has("Chromium/") {
        Some("Chrome")
    } else if has("Safari/") && has("Version/") {
        Some("Safari")
    } else if has("curl/") {
        Some("curl")
    } else {
        None
    };
    let system = if has("Windows") {
        Some("Windows")
    } else if has("Android") {
        Some("Android")
    } else if has("iPhone") || has("iPad") || has("iPod") {
        Some("iOS")
    } else if has("Mac OS X") || has("Macintosh") {
        Some("macOS")
    } else if has("CrOS") {
        Some("ChromeOS")
    } else if has("Linux") || has("X11") {
        Some("Linux")
    } else {
        None
    };
    match (browser, system) {
        (Some(b), Some(s)) => format!("{b}, {s}"),
        (Some(only), None) | (None, Some(only)) => only.to_owned(),
        (None, None) => String::new(),
    }
}

/// Deletes the sessions that ended (expired or idle) of all users, for a periodic job. `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn purge_ended_sessions(ctx: &Ctx, actor: &Actor) -> Result<u64, Error> {
    policy::system(actor)?;
    let mut tx = ctx.store().write().await?;
    let now = ctx.now();
    let ended = store::delete_ended(&mut tx, now, idle_cutoff(now), None).await?;
    tx.commit().await?;
    Ok(ended)
}

/// A new random seed for the CSRF tokens of a visitor who is not signed in.
///
/// Errors: `Internal` (no randomness).
pub fn new_csrf_seed() -> Result<CsrfSeed, Error> {
    Ok(CsrfSeed(random_value()?))
}

/// The CSRF token bound to `binding`: a session value, or the [`CsrfSeed`] of a visitor not signed in.
/// `None` for a malformed binding (forms then cannot be sent until the browser has a proper one).
pub fn csrf_token(binding: &str) -> Option<String> {
    if !well_formed(binding) {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(CSRF_LABEL);
    hasher.update(binding.as_bytes());
    Some(Base64UrlUnpadded::encode_string(&hasher.finalize()))
}

/// Whether `presented` is the CSRF token bound to `binding`, compared in constant time. A malformed
/// binding admits nothing.
pub fn csrf_valid(binding: &str, presented: &str) -> bool {
    match csrf_token(binding) {
        Some(expected) => bool::from(expected.as_bytes().ct_eq(presented.as_bytes())),
        None => false,
    }
}

fn idle_cutoff(now: Timestamp) -> Timestamp {
    now.checked_sub(SESSION_IDLE)
        .unwrap_or(Timestamp::from_unix_millis(i64::MIN))
}

/// Ends a session that was found ended. A failure is logged; the caller answers `Unauthenticated` anyway.
async fn end(ctx: &Ctx, id: SessionId) {
    let result = async {
        let mut tx = ctx.store().write().await?;
        store::delete(&mut tx, id).await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(session = %id, %error, "could not delete an ended session");
    }
}

/// Records a use. A failure is logged; the authentication still succeeds.
async fn touch(ctx: &Ctx, id: SessionId, now: Timestamp) {
    let result = async {
        let mut tx = ctx.store().write().await?;
        store::touch(&mut tx, id, now, TOUCH_GAP_MILLIS).await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(session = %id, %error, "could not record the use of a session");
    }
}

fn random_value() -> Result<String, Error> {
    let mut bytes = [0u8; RANDOM_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no randomness for a session");
        Error::Internal
    })?;
    Ok(Base64UrlUnpadded::encode_string(&bytes))
}

/// 43 base64url characters.
fn well_formed(value: &str) -> bool {
    value.len() == VALUE_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Lowercase hex SHA-256 of the value.
fn hash_value(value: &str) -> String {
    use fmt::Write;
    let digest = Sha256::digest(value.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
