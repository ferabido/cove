//! Reverse-proxy authentication (E04.14): the rules after an interface has seen a trusted proxy's header.
//!
//! The interface decides *whether* the header is believed (the request came from a configured proxy
//! address); this module decides what it means. [`sign_in`] takes the identity the proxy vouched for and
//!
//! - finds the account by name (without regard to case); a disabled account, and one that waits for an
//!   administrator's approval, is refused (`Forbidden`);
//! - for an unknown name creates the account when [`ProxyOptions::auto_create`] is set **and** the
//!   registration policy ([`RegistrationPolicy`]) is not `closed` and the e-mail address passes the domain
//!   allow-list. Policy `open` gives an active account, `approval` a disabled one that waits for
//!   [`approve_user`](super::approve_user). The account has no password and is never an administrator;
//! - otherwise starts a session like a password sign-in does, unless the request already has a session of
//!   that user.
//!
//! No second factor is asked: the proxy has authenticated the person. Every sign-in, every account creation
//! and every refusal is written to the security log (kinds `auth.sign_in` with `method=reverse_proxy`,
//! `auth.reverse_proxy_account_created`, `auth.reverse_proxy_refused`).
//!
//! Behaviour modelled on Gitea (MIT), `services/auth/reverseproxy.go`: the account is looked up by the
//! header name, created on demand with the e-mail and full name of the other headers, and an address is
//! made up when the proxy sends none. See THIRD-PARTY-NOTICES.md.

use std::net::IpAddr;

use cove_store::ids::UserId;
use cove_store::users as store;

use super::registration::{RegistrationPolicy, domain_allowed, load_settings};
use super::{CreateUser, UserState, insert_user, prepare_user, rules};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::security_log::{self, NewEntry, Outcome, kinds};
use crate::sessions::{self, SignedIn};

/// The domain of the e-mail address made up for an account whose proxy sent none. `.invalid` never
/// resolves (RFC 2606), so no mail leaves for it.
pub const PLACEHOLDER_EMAIL_DOMAIN: &str = "reverse-proxy.invalid";

/// Who the proxy says is making the request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProxyIdentity {
    /// The user name.
    pub name: String,
    /// The e-mail address, if the proxy sent one.
    pub email: Option<String>,
    /// The full name, if the proxy sent one.
    pub full_name: Option<String>,
}

impl ProxyIdentity {
    /// An identity with only a name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            email: None,
            full_name: None,
        }
    }

    /// With an e-mail address.
    pub fn email(mut self, email: impl Into<String>) -> Self {
        self.email = Some(email.into());
        self
    }

    /// With a full name.
    pub fn full_name(mut self, full_name: impl Into<String>) -> Self {
        self.full_name = Some(full_name.into());
        self
    }
}

/// The settings of the service.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProxyOptions {
    /// Create an account for an unknown name (still under the registration policy).
    pub auto_create: bool,
}

impl ProxyOptions {
    /// Options with `auto_create` as given.
    pub fn new(auto_create: bool) -> Self {
        Self { auto_create }
    }
}

/// The request the identity came with.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ProxyRequest {
    /// The user of the session the browser presented, if it resolved.
    pub current: Option<UserId>,
    /// The session value the browser presented, ended when a new session replaces it.
    pub previous: Option<String>,
    /// The client address, for the session list.
    pub client: Option<IpAddr>,
    /// The `User-Agent` header.
    pub user_agent: Option<String>,
}

impl ProxyRequest {
    /// A request without a session.
    pub fn new(client: Option<IpAddr>) -> Self {
        Self {
            client,
            ..Self::default()
        }
    }

    /// The session the browser presented: its user and its value.
    pub fn session(mut self, user: UserId, value: String) -> Self {
        self.current = Some(user);
        self.previous = Some(value);
        self
    }

    /// The `User-Agent` header.
    pub fn user_agent(mut self, header: Option<&str>) -> Self {
        self.user_agent = header.map(str::to_owned);
        self
    }
}

/// Signs in the user the proxy vouched for. `Ok(None)`: the request's session already belongs to that user,
/// nothing changes. `Ok(Some(_))`: a new session (the value goes into the cookie; an older session of the
/// browser ended).
///
/// Errors: `Forbidden` (the account is disabled or waits for approval), `Unauthenticated` (unknown name
/// that may not be created, an unusable name or address; the request stays anonymous).
pub async fn sign_in(
    ctx: &Ctx,
    identity: &ProxyIdentity,
    options: ProxyOptions,
    request: &ProxyRequest,
) -> Result<Option<SignedIn>, Error> {
    if rules::check_name(&identity.name).is_err() {
        refuse(ctx, None, "invalid_name").await;
        return Err(Error::Unauthenticated);
    }
    let lower = rules::lower_name(&identity.name);
    let user = match store::get_by_lower_name(ctx.store().reader(), &lower).await? {
        Some(row) => row,
        None => match create(ctx, identity, options).await {
            Ok(id) => return start(ctx, id, request).await.map(Some),
            Err(Error::Conflict { .. }) => {
                // Another request created it a moment ago.
                match store::get_by_lower_name(ctx.store().reader(), &lower).await? {
                    Some(row) => row,
                    None => return Err(Error::Unauthenticated),
                }
            }
            Err(error) => return Err(error),
        },
    };
    if UserState::from_db(&user.state)? == UserState::Disabled {
        refuse(ctx, Some(user.id), "disabled").await;
        return Err(Error::Forbidden);
    }
    if request.current == Some(user.id) {
        return Ok(None);
    }
    start(ctx, user.id, request).await.map(Some)
}

async fn start(ctx: &Ctx, user: UserId, request: &ProxyRequest) -> Result<SignedIn, Error> {
    let authenticated = super::authenticated_for(ctx, user).await?;
    match sessions::external_step(
        ctx,
        authenticated,
        sessions::SignInKind::ReverseProxy,
        request.previous.as_deref(),
        request.client,
        request.user_agent.as_deref(),
        Some("reverse_proxy"),
    )
    .await?
    {
        sessions::SignInStep::Done(signed) => Ok(*signed),
        // The pending sign-in made here is dropped; `pending_second_factor` makes the one the browser keeps.
        sessions::SignInStep::SecondFactor(_) => Err(Error::conflict(codes::SECOND_FACTOR_REQUIRED)),
    }
}

/// The pending sign-in for a person the proxy vouched for when [`sign_in`] answered `Conflict` with
/// [`codes::SECOND_FACTOR_REQUIRED`] (E04.17: `two_factor_external` is `all` and the user has a second
/// factor): the interface keeps its secret value in a cookie and sends the browser to the second-factor
/// page.
///
/// Errors: `Unauthenticated` (no such user), `Forbidden` (disabled).
pub async fn pending_second_factor(
    ctx: &Ctx,
    identity: &ProxyIdentity,
    client: Option<std::net::IpAddr>,
) -> Result<crate::twofa::PendingSignIn, Error> {
    let lower = rules::lower_name(&identity.name);
    let Some(user) = store::get_by_lower_name(ctx.store().reader(), &lower).await? else {
        return Err(Error::Unauthenticated);
    };
    if UserState::from_db(&user.state)? == UserState::Disabled {
        return Err(Error::Forbidden);
    }
    crate::twofa::create_challenge(ctx, user.id, client).await
}

/// Creates the account for an unknown name, under the registration policy; returns its id when it may sign
/// in at once.
async fn create(ctx: &Ctx, identity: &ProxyIdentity, options: ProxyOptions) -> Result<UserId, Error> {
    if !options.auto_create {
        refuse(ctx, None, "unknown_user").await;
        return Err(Error::Unauthenticated);
    }
    let settings = load_settings(ctx).await?;
    if settings.policy == RegistrationPolicy::Closed {
        refuse(ctx, None, "registration_closed").await;
        return Err(Error::Unauthenticated);
    }
    let supplied = identity
        .email
        .as_deref()
        .map(str::trim)
        .filter(|email| !email.is_empty());
    let email = supplied.map_or_else(
        || format!("{}@{PLACEHOLDER_EMAIL_DOMAIN}", identity.name),
        str::to_owned,
    );
    if !domain_allowed(&settings.email_domains, &email) {
        refuse(ctx, None, "email_not_allowed").await;
        return Err(Error::Unauthenticated);
    }
    let prepared = prepare_user(
        ctx,
        CreateUser {
            name: identity.name.clone(),
            email,
            display_name: identity.full_name.clone(),
            is_admin: false,
            password: None,
        },
    )
    .await;
    let new = match prepared {
        Ok(new) => new,
        Err(Error::Invalid { .. }) => {
            refuse(ctx, None, "invalid_identity").await;
            return Err(Error::Unauthenticated);
        }
        Err(error) => return Err(error),
    };
    let pending = settings.policy == RegistrationPolicy::Approval;
    let state = if pending {
        UserState::Disabled
    } else {
        UserState::Active
    };
    let mut uow = ctx.write(&Actor::System).await?;
    let row = insert_user(&mut uow, new, state).await?;
    if supplied.is_none() {
        // A made-up address proves nothing.
        cove_store::mail::unverify_primary(uow.tx(), row.id).await?;
    }
    if pending {
        let now = uow.now();
        cove_store::registration::add_pending(uow.tx(), row.id, now).await?;
    }
    uow.audit(
        NewEntry::new(kinds::PROXY_ACCOUNT_CREATED)
            .subject(row.id)
            .detail("pending_approval", pending),
    );
    uow.commit().await?;
    tracing::info!(user = %row.id, pending, "account created for a reverse-proxy sign-in");
    if pending {
        return Err(Error::Forbidden);
    }
    Ok(row.id)
}

async fn refuse(ctx: &Ctx, subject: Option<UserId>, reason: &str) {
    tracing::info!(reason, "reverse-proxy sign-in refused");
    let mut entry = NewEntry::new(kinds::PROXY_REFUSED)
        .outcome(Outcome::Failed)
        .detail("reason", reason);
    if let Some(subject) = subject {
        entry = entry.subject(subject);
    }
    security_log::record(ctx, &Actor::Anonymous, entry).await;
}
