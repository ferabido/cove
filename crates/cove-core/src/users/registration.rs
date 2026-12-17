//! Registration and the sign-up policy (E04.6).
//!
//! The policy is a setting of the instance, stored in the `meta` table (`registration.policy`,
//! `registration.email_domains`); the policy is also kept in memory with the other instance settings (the
//! sign-in page reads it on every view), the domains are read when somebody registers:
//!
//! | Policy | A sign-up |
//! |---|---|
//! | `closed` (default) | is refused (`Forbidden`) |
//! | `open` | creates an active account |
//! | `approval` | creates a disabled account that waits for [`approve_user`] |
//!
//! An optional allow-list of e-mail domains applies to every policy but `closed`: when it is not empty
//! the address must end in one of the domains (compared without regard to case, exact match, no
//! sub-domains). The accounts are the same as those of [`create_user`](super::create_user); a sign-up
//! never makes an administrator.

use crate::security_log::{NewEntry, kinds};
use cove_store::meta;
use cove_store::registration as store;
use cove_store::users as users_store;
use serde::{Deserialize, Serialize};

use super::{
    CreateUser, Password, User, UserRef, UserState, UserSummary, insert_user, load_in, policy, prepare_user,
    rules, summary_from_row, user_from_row,
};
use crate::actor::{Actor, UserActor};
use crate::ctx::Ctx;
use crate::error::{Error, FieldError, codes};

pub(crate) const REGISTRATION_POLICY_KEY: &str = "registration.policy";
const DOMAINS_KEY: &str = "registration.email_domains";

/// The most domains in the allow-list.
pub const EMAIL_DOMAINS_MAX: usize = 100;
/// The most users [`list_pending_users`] returns.
const PENDING_LIST_MAX: u32 = 200;

/// Who may register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationPolicy {
    /// Nobody: accounts are created by administrators. The default.
    #[default]
    Closed,
    /// Anyone (within the allow-list): the account is active at once.
    Open,
    /// Anyone (within the allow-list): the account waits until an administrator approves it.
    Approval,
}

impl RegistrationPolicy {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::Approval => "approval",
        }
    }

    pub(crate) fn from_stored(text: &str) -> Result<Self, Error> {
        match text {
            "closed" => Ok(Self::Closed),
            "open" => Ok(Self::Open),
            "approval" => Ok(Self::Approval),
            other => {
                tracing::error!(policy = other, "unknown registration policy in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// The registration settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RegistrationSettings {
    /// Who may register.
    pub policy: RegistrationPolicy,
    /// The e-mail domains that may register, lowercase and sorted; empty: any domain.
    pub email_domains: Vec<String>,
}

/// Input of [`update_registration_settings`]: fields left `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UpdateRegistrationSettings {
    /// The new policy.
    #[serde(default)]
    pub policy: Option<RegistrationPolicy>,
    /// The new allow-list (empty: any domain). Domains are lowercase host names such as `example.com`;
    /// case and spaces around them are ignored, duplicates removed, at most [`EMAIL_DOMAINS_MAX`].
    #[serde(default)]
    pub email_domains: Option<Vec<String>>,
}

/// Input of [`register`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Register {
    /// The name, with the rules of [`CreateUser::name`].
    pub name: String,
    /// The e-mail address.
    pub email: String,
    /// The display name (optional).
    #[serde(default)]
    pub display_name: Option<String>,
    /// The password.
    pub password: Password,
}

/// The result of [`register`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Registered {
    /// The new account, with its private fields (it is the registering person's own).
    pub user: User,
    /// The account waits for an administrator's approval and cannot sign in yet.
    pub pending_approval: bool,
}

pub(super) async fn load_settings(ctx: &Ctx) -> Result<RegistrationSettings, Error> {
    let reader = ctx.store().reader();
    let policy = registration_policy(ctx);
    let email_domains = meta::get(reader, DOMAINS_KEY)
        .await?
        .map(|text| {
            text.split(',')
                .filter(|d| !d.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok(RegistrationSettings {
        policy,
        email_domains,
    })
}

/// The policy alone. Not a secret: the sign-in page needs it to show or hide the link to the sign-up
/// page. Everyone may ask.
///
/// Kept in memory with the other instance settings, so it costs no query.
pub fn registration_policy(ctx: &Ctx) -> RegistrationPolicy {
    ctx.instance().registration
}

/// The registration settings. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn get_registration_settings(ctx: &Ctx, actor: &Actor) -> Result<RegistrationSettings, Error> {
    policy::manage(actor)?;
    load_settings(ctx).await
}

/// Changes the registration settings. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `email_domains` (`invalid`: a domain of the wrong
/// form, `too_long`: more than [`EMAIL_DOMAINS_MAX`]).
pub async fn update_registration_settings(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateRegistrationSettings,
) -> Result<RegistrationSettings, Error> {
    policy::manage(actor)?;
    let domains = match &input.email_domains {
        Some(list) => Some(normalize_domains(list)?),
        None => None,
    };
    let settings = ctx.settings();
    let _changing = settings.lock().await;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    if let Some(policy) = input.policy {
        meta::set(uow.tx(), REGISTRATION_POLICY_KEY, policy.as_str(), now).await?;
    }
    if let Some(domains) = &domains {
        meta::set(uow.tx(), DOMAINS_KEY, &domains.join(","), now).await?;
    }
    uow.audit(NewEntry::new(kinds::REGISTRATION_UPDATED).detail("policy", input.policy.map(|p| p.as_str())));
    uow.commit().await?;
    if let Some(policy) = input.policy {
        settings.set_registration(policy);
        ctx.announce(crate::invalidation::SETTINGS).await;
    }
    load_settings(ctx).await
}

fn normalize_domains(list: &[String]) -> Result<Vec<String>, Error> {
    let mut domains: Vec<String> = list
        .iter()
        .map(|d| d.trim().to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    domains.sort();
    domains.dedup();
    if domains.len() > EMAIL_DOMAINS_MAX {
        return Err(Error::invalid("email_domains", codes::TOO_LONG));
    }
    let valid = |domain: &String| {
        domain.len() <= 253
            && domain.contains('.')
            && domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    if domains.iter().all(valid) {
        Ok(domains)
    } else {
        Err(Error::invalid("email_domains", codes::INVALID))
    }
}

/// Whether the address belongs to a domain of the allow-list (an empty list allows every domain).
pub(super) fn domain_allowed(domains: &[String], email: &str) -> bool {
    if domains.is_empty() {
        return true;
    }
    email
        .rsplit_once('@')
        .is_some_and(|(_, domain)| domains.iter().any(|d| d.eq_ignore_ascii_case(domain)))
}

/// Registers a new account under the instance's policy. The acting actor does not matter (usually
/// anonymous). The account is never an administrator. Publishes
/// [`Event::UserCreated`](crate::Event::UserCreated).
///
/// Errors: `Forbidden` (the policy is `closed`); `Invalid` on `name`, `email` (also `not_allowed`: the
/// domain is not on the allow-list), `display_name`, `password`; `Conflict` with [`codes::NAME_TAKEN`] or
/// [`codes::EMAIL_TAKEN`].
pub async fn register(ctx: &Ctx, actor: &Actor, input: Register) -> Result<Registered, Error> {
    let _ = actor;
    let settings = load_settings(ctx).await?;
    if settings.policy == RegistrationPolicy::Closed {
        return Err(Error::Forbidden);
    }
    let blocked = !domain_allowed(&settings.email_domains, &input.email);
    let prepared = prepare_user(
        ctx,
        CreateUser {
            name: input.name,
            email: input.email,
            display_name: input.display_name,
            is_admin: false,
            password: Some(input.password),
        },
    )
    .await;
    let new = match prepared {
        Ok(new) if !blocked => new,
        Ok(_) => return Err(Error::invalid("email", codes::NOT_ALLOWED)),
        Err(Error::Invalid { mut fields }) if blocked && !fields.iter().any(|f| f.field == "email") => {
            fields.push(FieldError::new("email", codes::NOT_ALLOWED));
            return Err(Error::Invalid { fields });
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
    // A sign-up proves nothing about its address: it is verified when the link mailed to it is followed.
    cove_store::mail::unverify_primary(uow.tx(), row.id).await?;
    if let Some(address) = cove_store::mail::emails(uow.tx(), row.id)
        .await?
        .into_iter()
        .find(|a| a.is_primary)
    {
        crate::mail::accounts::issue_verification(
            ctx,
            &mut uow,
            row.id,
            &row.name,
            address.id,
            &address.email,
        )
        .await?;
    }
    if pending {
        let now = uow.now();
        store::add_pending(uow.tx(), row.id, now).await?;
    }
    uow.commit().await?;
    let own = Actor::User(UserActor::new(row.id, false));
    Ok(Registered {
        user: user_from_row(row, &own)?,
        pending_approval: pending,
    })
}

/// What an external sign-in (E04.12) needs to know about registration: the policy and the allow-list.
pub(crate) async fn external_registration_rules(
    ctx: &Ctx,
) -> Result<(RegistrationPolicy, Vec<String>), Error> {
    let settings = load_settings(ctx).await?;
    Ok((settings.policy, settings.email_domains))
}

/// Whether `email` is in the allow-list (an empty list allows everything).
pub(crate) fn email_domain_allowed(domains: &[String], email: &str) -> bool {
    domain_allowed(domains, email)
}

/// Creates the account of a first sign-in through an authentication source, inside the caller's
/// transaction: no password, never an administrator. The first free name of `candidates` is used.
/// `pending` makes it a disabled account that waits for approval; `verified` says whether the source
/// vouched for the address. Errors: `Conflict` [`codes::EMAIL_TAKEN`], [`codes::NAME_TAKEN`] (every
/// candidate is taken), `Invalid`.
pub(crate) async fn create_external_account(
    ctx: &Ctx,
    uow: &mut crate::uow::UnitOfWork,
    candidates: &[String],
    email: &str,
    display_name: &str,
    pending: bool,
    verified: bool,
) -> Result<users_store::UserRow, Error> {
    let lower_email = rules::lower_email(email);
    let mut chosen = None;
    for candidate in candidates {
        let taken = users_store::taken(uow.tx(), &rules::lower_name(candidate), &lower_email, None).await?;
        if taken.email {
            return Err(Error::conflict(codes::EMAIL_TAKEN));
        }
        if !taken.name {
            chosen = Some(candidate.clone());
            break;
        }
    }
    let name = chosen.ok_or(Error::conflict(codes::NAME_TAKEN))?;
    let new = prepare_user(
        ctx,
        CreateUser {
            name,
            email: email.to_owned(),
            display_name: Some(display_name.to_owned()),
            is_admin: false,
            password: None,
        },
    )
    .await?;
    let state = if pending {
        UserState::Disabled
    } else {
        UserState::Active
    };
    let row = insert_user(uow, new, state).await?;
    if !verified {
        cove_store::mail::unverify_primary(uow.tx(), row.id).await?;
    }
    if pending {
        let now = uow.now();
        store::add_pending(uow.tx(), row.id, now).await?;
    }
    Ok(row)
}

/// Approves a sign-up that waits for it: the account becomes active. Approving an account that does not
/// wait changes nothing. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn approve_user(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<User, Error> {
    policy::manage(actor)?;
    let mut uow = ctx.write(actor).await?;
    let mut row = load_in(&mut uow, &user).await?;
    if store::remove_pending(uow.tx(), row.id).await? {
        row.state = UserState::Active.as_db().to_owned();
        row.updated_at = uow.now();
        super::write_row(&mut uow, &row).await?;
        uow.audit(NewEntry::new(kinds::USER_APPROVED).subject(row.id));
    }
    uow.commit().await?;
    user_from_row(row, actor)
}

/// Whether the user's account waits for approval. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn is_pending_approval(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<bool, Error> {
    policy::manage(actor)?;
    let id = match user {
        UserRef::Id(id) => id,
        UserRef::Name(name) => {
            users_store::get_by_lower_name(ctx.store().reader(), &rules::lower_name(&name))
                .await?
                .ok_or(Error::NotFound)?
                .id
        }
    };
    Ok(store::is_pending(ctx.store().reader(), id).await?)
}

/// The sign-ups that wait for approval, oldest first (at most 200). Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn list_pending_users(ctx: &Ctx, actor: &Actor) -> Result<Vec<UserSummary>, Error> {
    policy::manage(actor)?;
    let ids = store::list_pending(ctx.store().reader(), PENDING_LIST_MAX).await?;
    let mut users = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(row) = users_store::get(ctx.store().reader(), id).await? {
            users.push(summary_from_row(row, actor)?);
        }
    }
    Ok(users)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_are_normalized_and_checked() {
        let list = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            normalize_domains(&list(&[" Example.COM ", "example.com", "b.org", ""])).unwrap(),
            ["b.org", "example.com"]
        );
        assert!(normalize_domains(&list(&["nodot"])).is_err());
        assert!(normalize_domains(&list(&["a b.com"])).is_err());
        assert!(normalize_domains(&list(&["-a.com"])).is_err());
        assert!(normalize_domains(&[]).unwrap().is_empty());
    }

    #[test]
    fn the_allow_list_matches_the_exact_domain() {
        let domains = vec!["example.com".to_owned()];
        assert!(domain_allowed(&domains, "a@Example.com"));
        assert!(!domain_allowed(&domains, "a@sub.example.com"));
        assert!(!domain_allowed(&domains, "a@example.com.evil.org"));
        assert!(!domain_allowed(&domains, "a@b@evil.org"));
        assert!(domain_allowed(&[], "a@anything.org"));
    }
}
