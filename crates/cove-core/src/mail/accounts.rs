//! Account e-mail (E13.5): the addresses of a user, their verification and the password reset.
//!
//! - A user has one **primary** address (`users.email`, the one sign-in and notifications use) and up to
//!   [`MAX_ADDRESSES`] in all. Every address has a state: verified or not. Addresses a user adds are
//!   unverified until the link mailed to them is followed; an administrator (or `System`) adds verified
//!   ones. Only a verified primary address receives notifications; only a verified address can become
//!   the primary one or receive a password reset link. An address belongs to one account at a time,
//!   verified or not.
//! - The links carry a random token (32 bytes); only its SHA-256 is stored. A token works **once** and
//!   until it expires ([`VERIFY_TTL`], [`RESET_TTL`]). What a link opens (`GET`) shows a page; the action
//!   is a `POST` (so a mail scanner that fetches the link does nothing).
//! - The **password reset** request never says whether the address belongs to an account: the answer is
//!   the same, and the work (a lookup) does not depend on it. It is limited per address and per client
//!   address. Following the reset link sets a new password, ends **every** session of the user (E04.10),
//!   makes all other reset links unusable and sends a notice to the address.
//!
//! Every step writes a security log entry (`user.email_*`, `user.password_reset*`).

use std::net::IpAddr;
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::ids::UserId;
use cove_store::mail as store;
use cove_store::{StoreError, Timestamp};
use ring::digest;
use serde::Serialize;

use super::{Content, Outgoing, queue_in};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::security_log::{NewEntry, Outcome, kinds};
use crate::sessions;
use crate::uow::UnitOfWork;
use crate::users::password::{self, Password};
use crate::users::{self, UserRef, policy, rules};

/// The most addresses one user can have.
pub const MAX_ADDRESSES: i64 = 10;
/// How long a verification link works.
pub const VERIFY_TTL: Duration = Duration::from_secs(3 * 24 * 3600);
/// How long a password reset link works.
pub const RESET_TTL: Duration = Duration::from_secs(3600);

const VERIFY: &str = "verify";
const RESET: &str = "reset";

/// One address of a user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EmailAddress {
    /// The id (for the other calls).
    pub id: i64,
    /// The address.
    pub email: String,
    /// The one notifications and the account use.
    pub primary: bool,
    /// Whether the owner proved the address.
    pub verified: bool,
    /// Whether others see it on the profile (only verified addresses are shown).
    pub public: bool,
    /// When it was added.
    pub created_at: Timestamp,
}

impl From<store::EmailRow> for EmailAddress {
    fn from(row: store::EmailRow) -> Self {
        Self {
            id: row.id,
            email: row.email,
            primary: row.is_primary,
            verified: row.verified_at.is_some(),
            public: row.public,
            created_at: row.created_at,
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Tokens

/// A fresh token and the hash that is stored for it.
fn new_token() -> Result<(String, String), Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no randomness for a mail token");
        Error::Internal
    })?;
    let value = Base64UrlUnpadded::encode_string(&bytes);
    let hash = hash_token(&value);
    Ok((value, hash))
}

fn hash_token(value: &str) -> String {
    let digest = digest::digest(&digest::SHA256, value.as_bytes());
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn expiry(now: Timestamp, ttl: Duration) -> Timestamp {
    Timestamp::from_unix_millis(now.as_unix_millis() + i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX))
}

/// Mails a verification link for the address `email_id` (inside the caller's change). Without
/// `mail.enabled` nothing is queued, and the address stays unverified.
pub(crate) async fn issue_verification(
    ctx: &Ctx,
    uow: &mut UnitOfWork,
    user: UserId,
    name: &str,
    email_id: i64,
    address: &str,
) -> Result<(), Error> {
    if !ctx.mail_enabled() {
        return Ok(());
    }
    let (value, hash) = new_token()?;
    let now = uow.now();
    store::insert_token(
        uow.tx(),
        VERIFY,
        user,
        Some(email_id),
        &hash,
        now,
        expiry(now, VERIFY_TTL),
    )
    .await?;
    let (language, form) = super::style_of(ctx, user).await;
    let content = Content::VerifyAddress {
        name: name.to_owned(),
        token: value,
        valid_hours: u32::try_from(VERIFY_TTL.as_secs() / 3600).unwrap_or(u32::MAX),
    };
    queue_in(
        ctx,
        uow,
        &Outgoing::new(address, language, content).with_form(form),
        None,
    )
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Addresses

async fn owner(ctx: &Ctx, actor: &Actor, user: &UserRef) -> Result<(UserId, String), Error> {
    policy::signed_in(actor)?;
    let row = users::load(ctx, user).await?;
    policy::update(actor, row.id)?;
    Ok((row.id, row.name))
}

/// The addresses of a user. The user themself and administrators see all, with their state; everyone else
/// only the verified addresses the user made public. (A token needs `read:user` for its own account.)
///
/// Errors: `NotFound`, `Forbidden` (a token without the scope).
pub async fn list_email_addresses(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
) -> Result<Vec<EmailAddress>, Error> {
    policy::read(actor)?;
    let row = users::load(ctx, &user).await?;
    let all = store::emails(ctx.store().reader(), row.id).await?;
    let full = policy::sees_private(actor, row.id);
    Ok(all
        .into_iter()
        .filter(|a| full || (a.public && a.verified_at.is_some()))
        .map(EmailAddress::from)
        .collect())
}

/// An address with its owner, as an administrator lists them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OwnedEmailAddress {
    /// The owner.
    pub user: UserId,
    /// The owner's name.
    pub user_name: String,
    /// The address.
    pub email: String,
    /// The primary address of the owner.
    pub primary: bool,
    /// The address is verified.
    pub verified: bool,
}

/// Every address of every user, by id, or those that contain `query` (without regard to case) in the
/// address or the owner's name. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_all_email_addresses(
    ctx: &Ctx,
    actor: &Actor,
    query: Option<&str>,
    page: PageRequest,
) -> Result<Page<OwnedEmailAddress>, Error> {
    policy::manage(actor)?;
    let needle = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let after: Option<i64> = page.cursor.as_ref().map(|c| c.decode("all_emails")).transpose()?;
    let limit = page.limit();
    let rows = store::all_emails(ctx.store().reader(), needle.as_deref(), after, limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode("all_emails", &row.id),
        |row| OwnedEmailAddress {
            user: row.user_id,
            user_name: row.name,
            email: row.email,
            primary: row.is_primary,
            verified: row.verified_at.is_some(),
        },
    ))
}

/// Adds an address to a user's account. The user's own is unverified and a verification link is mailed
/// to it (when mail is enabled); an administrator's or `System`'s is verified at once.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `email`; `Conflict`
/// [`codes::EMAIL_TAKEN`] (anyone has it) or [`codes::LIMIT_REACHED`] (too many addresses).
pub async fn add_email_address(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    email: &str,
) -> Result<EmailAddress, Error> {
    let (id, name) = owner(ctx, actor, &user).await?;
    let email = email.trim();
    let mut v = Validation::new();
    v.check("email", rules::check_email(email));
    v.finish()?;
    let lower = rules::lower_email(email);
    let by_self = actor.user_id() == Some(id);

    let mut uow = ctx.write(actor).await?;
    if store::email_by_lower(uow.tx(), &lower).await?.is_some() {
        return Err(Error::conflict(codes::EMAIL_TAKEN));
    }
    if store::email_count(uow.tx(), id).await? >= MAX_ADDRESSES {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = uow.now();
    let verified = (!by_self).then_some(now);
    let email_id = store::insert_email(uow.tx(), id, email, &lower, verified, now)
        .await
        .map_err(|e| match e {
            StoreError::Conflict { .. } => Error::conflict(codes::EMAIL_TAKEN),
            other => other.into(),
        })?;
    if verified.is_none() {
        issue_verification(ctx, &mut uow, id, &name, email_id, email).await?;
    }
    uow.audit(
        NewEntry::new(kinds::EMAIL_ADDED)
            .subject(id)
            .detail("verified", verified.is_some()),
    );
    let row = store::email(uow.tx(), email_id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(row.into())
}

async fn address_of(uow: &mut UnitOfWork, id: UserId, email: i64) -> Result<store::EmailRow, Error> {
    match store::email(uow.tx(), email).await? {
        Some(row) if row.user_id == id => Ok(row),
        _ => Err(Error::NotFound),
    }
}

/// Removes an address (not the primary one: make another primary first).
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` [`codes::PRIMARY_EMAIL`].
pub async fn remove_email_address(ctx: &Ctx, actor: &Actor, user: UserRef, email: i64) -> Result<(), Error> {
    let (id, _) = owner(ctx, actor, &user).await?;
    let mut uow = ctx.write(actor).await?;
    let row = address_of(&mut uow, id, email).await?;
    if row.is_primary {
        return Err(Error::conflict(codes::PRIMARY_EMAIL));
    }
    store::delete_email(uow.tx(), email).await?;
    let now = uow.now();
    cove_store::signing::bump_key_set_version(uow.tx(), now).await?;
    uow.audit(NewEntry::new(kinds::EMAIL_REMOVED).subject(id));
    uow.commit().await?;
    Ok(())
}

/// Makes a verified address the primary one: the account, sign-in by e-mail and notifications use it from
/// now on. The old primary address stays as an additional one.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` [`codes::UNVERIFIED_EMAIL`].
pub async fn set_primary_email_address(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    email: i64,
) -> Result<(), Error> {
    let (id, _) = owner(ctx, actor, &user).await?;
    let mut uow = ctx.write(actor).await?;
    let row = address_of(&mut uow, id, email).await?;
    if row.is_primary {
        return Ok(());
    }
    if row.verified_at.is_none() {
        return Err(Error::conflict(codes::UNVERIFIED_EMAIL));
    }
    let now = uow.now();
    store::make_primary(uow.tx(), id, email, now).await?;
    uow.audit(NewEntry::new(kinds::EMAIL_PRIMARY_CHANGED).subject(id));
    uow.commit().await?;
    Ok(())
}

/// Chooses whether others see a verified address on the profile.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn set_email_address_visibility(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    email: i64,
    public: bool,
) -> Result<(), Error> {
    let (id, _) = owner(ctx, actor, &user).await?;
    let mut uow = ctx.write(actor).await?;
    address_of(&mut uow, id, email).await?;
    store::set_email_public(uow.tx(), email, public).await?;
    uow.commit().await?;
    Ok(())
}

/// Mails a new verification link for an unverified address (the old links keep working until they
/// expire). Limited per address (see the password reset).
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` [`codes::MAIL_DISABLED`]; `RateLimited`.
pub async fn resend_verification(ctx: &Ctx, actor: &Actor, user: UserRef, email: i64) -> Result<(), Error> {
    let (id, name) = owner(ctx, actor, &user).await?;
    if !ctx.mail_enabled() {
        return Err(Error::conflict(codes::MAIL_DISABLED));
    }
    let mut uow = ctx.write(actor).await?;
    let row = address_of(&mut uow, id, email).await?;
    if row.verified_at.is_some() {
        return Ok(());
    }
    if !ctx.mail_throttle().admit(&row.lower_email, None, uow.now()) {
        return Err(Error::RateLimited {
            retry_after: super::throttle::WINDOW,
        });
    }
    issue_verification(ctx, &mut uow, id, &name, email, &row.email).await?;
    uow.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Verification links

/// What a mailed link is for, before anything happens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkInfo {
    /// The address the link concerns.
    pub email: String,
}

async fn usable_token(ctx: &Ctx, token: &str, purpose: &str) -> Result<store::TokenRow, Error> {
    if token.is_empty() || token.len() > 200 {
        return Err(Error::NotFound);
    }
    let row = store::token(ctx.store().reader(), &hash_token(token))
        .await?
        .ok_or(Error::NotFound)?;
    if row.purpose != purpose || row.used_at.is_some() || row.expires_at <= ctx.now() {
        return Err(Error::NotFound);
    }
    Ok(row)
}

/// Shows what a verification link would verify, without doing it.
///
/// Errors: `NotFound` (unknown, expired or used link).
pub async fn describe_verification(ctx: &Ctx, token: &str) -> Result<LinkInfo, Error> {
    let row = usable_token(ctx, token, VERIFY).await?;
    let address = store::email(ctx.store().reader(), row.email_id.ok_or(Error::NotFound)?)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(LinkInfo { email: address.email })
}

/// Verifies the address a link was mailed to. The link works once.
///
/// Errors: `NotFound` (unknown, expired or used link).
pub async fn verify_email_address(ctx: &Ctx, token: &str) -> Result<LinkInfo, Error> {
    let row = usable_token(ctx, token, VERIFY).await?;
    let email_id = row.email_id.ok_or(Error::NotFound)?;
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    if !store::use_token(uow.tx(), row.id, now).await? {
        return Err(Error::NotFound);
    }
    let address = store::email(uow.tx(), email_id).await?.ok_or(Error::NotFound)?;
    store::set_email_verified(uow.tx(), email_id, now).await?;
    cove_store::signing::bump_key_set_version(uow.tx(), now).await?;
    uow.audit(NewEntry::new(kinds::EMAIL_VERIFIED).subject(row.user_id));
    uow.commit().await?;
    Ok(LinkInfo { email: address.email })
}

// ---------------------------------------------------------------------------------------------------
// Password reset

/// Asks for a password reset link for `address`. The answer is `Ok` whether or not an account has the
/// address as a verified one (and for an address that is not even valid): the page says "if there is such
/// an account, a mail is on its way". Disabled accounts get none. Limited per address and per `source`.
///
/// Errors: `Conflict` [`codes::MAIL_DISABLED`] (the instance sends no mail); `RateLimited`.
pub async fn request_password_reset(
    ctx: &Ctx,
    actor: &Actor,
    address: &str,
    source: Option<IpAddr>,
) -> Result<(), Error> {
    let _ = actor;
    if !ctx.mail_enabled() {
        return Err(Error::conflict(codes::MAIL_DISABLED));
    }
    let address = address.trim();
    let lower = rules::lower_email(address);
    if !ctx.mail_throttle().admit(&lower, source, ctx.now()) {
        let mut uow = ctx.write(&Actor::System).await?;
        uow.audit(NewEntry::new(kinds::PASSWORD_RESET_REQUESTED).outcome(Outcome::Blocked));
        uow.commit().await?;
        return Err(Error::RateLimited {
            retry_after: super::throttle::WINDOW,
        });
    }
    if rules::check_email(address).is_err() {
        return Ok(());
    }
    let Some((user, email_id, email, state)) = store::verified_owner(ctx.store().reader(), &lower).await?
    else {
        return Ok(());
    };
    if state != "active" {
        return Ok(());
    }
    let name = users::load(ctx, &UserRef::Id(user)).await?.name;
    let (value, hash) = new_token()?;
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    // A new link replaces the earlier ones.
    store::expire_tokens(uow.tx(), user, RESET, now).await?;
    store::insert_token(
        uow.tx(),
        RESET,
        user,
        Some(email_id),
        &hash,
        now,
        expiry(now, RESET_TTL),
    )
    .await?;
    let (language, form) = super::style_of(ctx, user).await;
    let content = Content::PasswordReset {
        name,
        token: value,
        valid_minutes: u32::try_from(RESET_TTL.as_secs() / 60).unwrap_or(u32::MAX),
    };
    queue_in(
        ctx,
        &mut uow,
        &Outgoing::new(email, language, content).with_form(form),
        None,
    )
    .await?;
    uow.audit(NewEntry::new(kinds::PASSWORD_RESET_REQUESTED).subject(user));
    uow.commit().await?;
    Ok(())
}

/// Whether a reset link can still be used (to show the form or the "link expired" page).
///
/// Errors: `NotFound` (unknown, expired or used link).
pub async fn check_password_reset(ctx: &Ctx, token: &str) -> Result<(), Error> {
    usable_token(ctx, token, RESET).await.map(|_| ())
}

/// Sets a new password with a reset link. The link works once; all other links of the user stop working,
/// and every session of the user ends. A notice goes to the address of the link.
///
/// Errors: `NotFound` (unknown, expired or used link, or the account is gone or disabled); `Invalid` on
/// `new` (`too_short`, `too_long`, `too_common`).
pub async fn reset_password(ctx: &Ctx, actor: &Actor, token: &str, new: Password) -> Result<(), Error> {
    let _ = actor;
    let row = usable_token(ctx, token, RESET).await?;
    let mut v = Validation::new();
    v.check("new", password::check_password(&new));
    v.finish()?;
    let account = users::load(ctx, &UserRef::Id(row.user_id)).await?;
    if account.state != "active" {
        return Err(Error::NotFound);
    }
    let hash = ctx.passwords().hash(&new).await?;
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    if !store::use_token(uow.tx(), row.id, now).await? {
        return Err(Error::NotFound);
    }
    cove_store::users::set_password_hash(uow.tx(), row.user_id, Some(&hash), now).await?;
    store::expire_tokens(uow.tx(), row.user_id, RESET, now).await?;
    sessions::rotate_in(uow.tx(), row.user_id, None).await?;
    uow.audit(NewEntry::new(kinds::PASSWORD_RESET).subject(row.user_id));
    if let Some(address) = match row.email_id {
        Some(id) => store::email(uow.tx(), id).await?,
        None => None,
    } {
        let (language, form) = super::style_of(ctx, row.user_id).await;
        let content = Content::PasswordChanged { name: account.name };
        queue_in(
            ctx,
            &mut uow,
            &Outgoing::new(address.email, language, content).with_form(form),
            None,
        )
        .await?;
    }
    uow.commit().await?;
    Ok(())
}

/// Deletes the tokens that expired or were used more than a day ago. Returns how many.
pub async fn purge_mail_tokens(ctx: &Ctx, actor: &Actor) -> Result<u64, Error> {
    policy::manage(actor)?;
    let mut uow = ctx.write(actor).await?;
    let before = Timestamp::from_unix_millis(uow.now().as_unix_millis() - 24 * 3600 * 1000);
    let purged = store::purge_tokens(uow.tx(), before).await?;
    uow.commit().await?;
    Ok(purged)
}
