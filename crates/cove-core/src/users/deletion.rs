//! Deleting the own account (E04.11): blockers, the grace period, cancelling, and the purge job.
//!
//! # The flow
//!
//! 1. [`request_account_deletion`]: refused while the user owns repositories or is the only owner of an
//!    organization ([`account_deletion_blockers`] lists them). Otherwise the account is *disabled* (no
//!    sign-in, tokens and sessions stop working) and marked with the time the deletion is due: now plus
//!    the instance's grace period ([`account_deletion_grace_days`], default [`DEFAULT_GRACE_DAYS`]).
//! 2. During the grace period the user cancels by signing in with the password (see
//!    [`authenticate`](super::authenticate)); an administrator cancels with [`cancel_account_deletion`] or
//!    by enabling the account.
//! 3. [`purge_deleted_accounts`], a periodic job (`System` only), deletes the accounts that are due.
//!    Issues and comments the user wrote stay; their author becomes the "ghost" (the database sets the
//!    author columns to NULL, and the interfaces show a placeholder name), as Gitea does.
//!
//! Blockers are checked again at the purge: an account that gained a repository during the grace period
//! (a transfer, an administrator) is skipped and reported, not deleted.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::ids::{RepoId, UserId};
use cove_store::{account as store, meta};
use serde::Serialize;

use super::{Password, UserRef, UserState, load, load_in, policy, write_row};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{AccountChange, Event};
use crate::sessions;

/// The default grace period of an account deletion, in days.
pub const DEFAULT_GRACE_DAYS: u32 = 7;
/// The longest grace period an administrator may set, in days.
pub const MAX_GRACE_DAYS: u32 = 365;
/// The most blockers listed.
const BLOCKERS_MAX: u32 = 100;
/// The most accounts one run of the purge deletes.
const PURGE_BATCH: u32 = 100;

const GRACE_KEY: &str = "account.deletion_grace_days";

/// What stops an account from being deleted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DeletionBlockers {
    /// Repositories the user owns (transfer or delete them first), at most 100.
    pub repositories: Vec<OwnedRepository>,
    /// Organizations of which the user is the only owner (add another owner first), at most 100.
    pub organizations: Vec<SoleOwnedOrganization>,
}

impl DeletionBlockers {
    /// Whether nothing blocks the deletion.
    pub fn is_empty(&self) -> bool {
        self.repositories.is_empty() && self.organizations.is_empty()
    }
}

/// A repository that blocks a deletion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OwnedRepository {
    /// The id.
    pub id: RepoId,
    /// The repository's name (without owner).
    pub name: String,
}

/// An organization the user alone owns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SoleOwnedOrganization {
    /// The id.
    pub id: UserId,
    /// The organization's name.
    pub name: String,
}

/// Input of [`request_account_deletion`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RequestAccountDeletion {
    /// The account to delete.
    pub user: UserRef,
    /// The account's name, typed to confirm (without regard to case).
    pub confirm: String,
    /// The password, required when users (signed in with a session) delete their own account and have a
    /// password; not needed for tokens, administrators and `System`.
    pub password: Option<Password>,
}

impl RequestAccountDeletion {
    /// A request for `user`, confirmed with the name.
    pub fn new(user: impl Into<UserRef>, confirm: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            confirm: confirm.into(),
            password: None,
        }
    }

    /// The password of the account.
    pub fn password(mut self, password: Option<Password>) -> Self {
        self.password = password;
        self
    }
}

/// A scheduled deletion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ScheduledDeletion {
    /// The account.
    pub user: UserId,
    /// From when the purge job deletes the account.
    pub due_at: Timestamp,
}

/// The result of [`purge_deleted_accounts`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PurgeReport {
    /// The accounts deleted.
    pub purged: Vec<UserId>,
    /// Accounts that are due but own repositories or are the only owner of an organization now; they stay
    /// disabled until an administrator resolves it.
    pub blocked: Vec<UserId>,
}

/// The grace period of account deletions in days.
pub async fn account_deletion_grace_days(ctx: &Ctx) -> Result<u32, Error> {
    let stored = meta::get(ctx.store().reader(), GRACE_KEY).await?;
    Ok(stored
        .and_then(|text| text.parse::<u32>().ok())
        .map_or(DEFAULT_GRACE_DAYS, |days| days.min(MAX_GRACE_DAYS)))
}

/// Sets the grace period of account deletions, in days (0 to [`MAX_GRACE_DAYS`]; 0: the next run of the
/// purge job deletes). Applies to deletions requested afterwards. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `days` (`out_of_range`).
pub async fn set_account_deletion_grace_days(ctx: &Ctx, actor: &Actor, days: u32) -> Result<(), Error> {
    policy::manage(actor)?;
    if days > MAX_GRACE_DAYS {
        return Err(Error::invalid("days", codes::OUT_OF_RANGE));
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    meta::set(uow.tx(), GRACE_KEY, &days.to_string(), now).await?;
    uow.commit().await?;
    Ok(())
}

/// What stops the deletion of a user's account. The user themself, administrators and `System` ask.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn account_deletion_blockers(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
) -> Result<DeletionBlockers, Error> {
    policy::signed_in(actor)?;
    let row = load(ctx, &user).await?;
    policy::update(actor, row.id)?;
    blockers_read(ctx, row.id).await
}

fn to_blockers(
    repositories: Vec<store::RepositoryName>,
    organizations: Vec<store::OrganizationName>,
) -> DeletionBlockers {
    DeletionBlockers {
        repositories: repositories
            .into_iter()
            .map(|r| OwnedRepository {
                id: r.id,
                name: r.name,
            })
            .collect(),
        organizations: organizations
            .into_iter()
            .map(|o| SoleOwnedOrganization {
                id: o.id,
                name: o.name,
            })
            .collect(),
    }
}

async fn blockers_read(ctx: &Ctx, user: UserId) -> Result<DeletionBlockers, Error> {
    let reader = ctx.store().reader();
    Ok(to_blockers(
        store::owned_repositories(reader, user, BLOCKERS_MAX).await?,
        store::organizations_with_only_owner(reader, user, BLOCKERS_MAX).await?,
    ))
}

async fn blockers_in(uow: &mut crate::uow::UnitOfWork, user: UserId) -> Result<DeletionBlockers, Error> {
    let repositories = store::owned_repositories(uow.tx(), user, BLOCKERS_MAX).await?;
    let organizations = store::organizations_with_only_owner(uow.tx(), user, BLOCKERS_MAX).await?;
    Ok(to_blockers(repositories, organizations))
}

/// When the deletion of the account is due; `None` when none is pending. The user themself,
/// administrators and `System` ask.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn account_deletion_status(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
) -> Result<Option<Timestamp>, Error> {
    policy::signed_in(actor)?;
    let row = load(ctx, &user).await?;
    policy::update(actor, row.id)?;
    Ok(store::deletion_due(ctx.store().reader(), row.id).await?)
}

/// Asks for the deletion of an account: it is disabled now and deleted after the grace period unless the
/// user signs in again or an administrator cancels. Every session of the user ends. Users delete their
/// own account (with their password when they sign in with a session); administrators and `System`
/// anyone's. Asking again for an account whose deletion is pending changes nothing.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `confirm` (`incorrect`) and `password`
/// (`required`, `incorrect`); `Conflict` with [`codes::OWNS_REPOSITORIES`] (see
/// [`account_deletion_blockers`]), [`codes::LAST_OWNER`] (the only owner of an organization) or
/// [`codes::LAST_ADMIN`]. Publishes [`Event::AccountDeletionRequested`].
pub async fn request_account_deletion(
    ctx: &Ctx,
    actor: &Actor,
    input: RequestAccountDeletion,
) -> Result<ScheduledDeletion, Error> {
    policy::signed_in(actor)?;
    let row = load(ctx, &input.user).await?;
    policy::update(actor, row.id)?;
    if input.confirm.trim().to_lowercase() != row.lower_name {
        return Err(Error::invalid("confirm", codes::INCORRECT));
    }
    if matches!(actor, Actor::User(own) if own.id() == row.id) {
        // A stolen session must not be able to delete the account.
        let stored = cove_store::users::password_hash(ctx.store().reader(), row.id)
            .await?
            .ok_or(Error::NotFound)?;
        if stored.is_some() {
            let Some(password) = &input.password else {
                return Err(Error::invalid("password", codes::REQUIRED));
            };
            let outcome = ctx.passwords().verify(password, stored.as_deref()).await?;
            if !matches!(outcome, super::password::Verified::Match { .. }) {
                return Err(Error::invalid("password", codes::INCORRECT));
            }
        }
    }
    let grace = Duration::from_secs(u64::from(account_deletion_grace_days(ctx).await?) * 24 * 60 * 60);

    let mut uow = ctx.write(actor).await?;
    let mut row = load_in(&mut uow, &input.user).await?;
    if let Some(due_at) = store::deletion_due(uow.tx(), row.id).await? {
        return Ok(ScheduledDeletion { user: row.id, due_at });
    }
    let blockers = blockers_in(&mut uow, row.id).await?;
    if !blockers.repositories.is_empty() {
        return Err(Error::conflict(codes::OWNS_REPOSITORIES));
    }
    if !blockers.organizations.is_empty() {
        return Err(Error::conflict(codes::LAST_OWNER));
    }
    if row.is_admin && UserState::from_db(&row.state)? == UserState::Active {
        super::ensure_other_admin(&mut uow, row.id).await?;
    }
    let due_at = uow.now().checked_add(grace).ok_or(Error::Internal)?;
    row.state = UserState::Disabled.as_db().to_owned();
    row.updated_at = uow.now();
    write_row(&mut uow, &row).await?;
    store::set_deletion_due(uow.tx(), row.id, Some(due_at)).await?;
    sessions::rotate_in(uow.tx(), row.id, None).await?;
    uow.publish(Event::AccountDeletionRequested(AccountChange::new(
        row.id,
        row.name.clone(),
        Some(due_at),
    )));
    uow.commit().await?;
    Ok(ScheduledDeletion { user: row.id, due_at })
}

/// Cancels a pending deletion and enables the account again. Administrators and `System` only (users
/// cancel by signing in). Without a pending deletion nothing changes.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`. Publishes [`Event::AccountDeletionCancelled`].
pub async fn cancel_account_deletion(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<(), Error> {
    policy::manage(actor)?;
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &user).await?;
    cancel_in(&mut uow, row).await?;
    uow.commit().await?;
    Ok(())
}

/// Cancels the pending deletion of `row` inside a transaction, if there is one, and enables the account.
pub(super) async fn cancel_in(
    uow: &mut crate::uow::UnitOfWork,
    mut row: cove_store::users::UserRow,
) -> Result<bool, Error> {
    if store::deletion_due(uow.tx(), row.id).await?.is_none() {
        return Ok(false);
    }
    store::set_deletion_due(uow.tx(), row.id, None).await?;
    row.state = UserState::Active.as_db().to_owned();
    row.updated_at = uow.now();
    write_row(uow, &row).await?;
    uow.publish(Event::AccountDeletionCancelled(AccountChange::new(
        row.id, row.name, None,
    )));
    Ok(true)
}

/// Deletes the accounts whose grace period has passed (at most 100 per run), for a periodic job.
/// `System` only. Issues and comments of a deleted user stay and show the ghost as author.
///
/// Errors: `Unauthenticated`, `Forbidden`. Publishes [`Event::AccountDeleted`] per account.
pub async fn purge_deleted_accounts(ctx: &Ctx, actor: &Actor) -> Result<PurgeReport, Error> {
    match actor {
        Actor::System => {}
        Actor::Anonymous => return Err(Error::Unauthenticated),
        Actor::User(_) | Actor::Token(_) | Actor::DeployKey(_) => return Err(Error::Forbidden),
    }
    let due = store::due_for_deletion(ctx.store().reader(), ctx.now(), PURGE_BATCH).await?;
    let mut report = PurgeReport::default();
    for (id, name) in due {
        let mut uow = ctx.write(actor).await?;
        // Checked again inside the transaction: things changed during the grace period.
        if !blockers_in(&mut uow, id).await?.is_empty() {
            tracing::warn!(user = %id, "an account due for deletion owns repositories or an organization; skipped");
            report.blocked.push(id);
            continue;
        }
        if store::delete_user(uow.tx(), id).await? {
            uow.publish(Event::AccountDeleted(AccountChange::new(id, name, None)));
            uow.commit().await?;
            report.purged.push(id);
        }
    }
    Ok(report)
}
