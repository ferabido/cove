//! What administrators do to accounts beyond the day-to-day commands (E09.16): renaming a user and deleting
//! one at once (the REST API's `/admin/users/{username}`).

use cove_store::ids::UserId;
use cove_store::{account as account_store, orgs as org_store, users as store};

use super::{UserRef, UserState, ensure_other_admin, load, load_in, policy, rules};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{AccountChange, Event};
use crate::repos::{self, RepoRef};
use crate::security_log::{NewEntry, kinds};
use crate::sessions;

/// Refuses everyone but administrators and `System`: the gate of the admin-only lists of the REST API.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub fn require_admin(actor: &Actor) -> Result<(), Error> {
    policy::manage(actor)
}

/// Gives a user a new name. The old name leads to the account (a redirect, as for organizations) until
/// somebody else takes it. Administrators and `System` only; the user's sessions end.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `new_name` (`required`, `too_long`,
/// `invalid`, `reserved`); `Conflict` with [`codes::NAME_TAKEN`].
pub async fn rename_user(ctx: &Ctx, actor: &Actor, user: UserRef, new_name: &str) -> Result<(), Error> {
    policy::manage(actor)?;
    rules::check_name(new_name).map_err(|code| Error::invalid("new_name", code))?;
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &user).await?;
    let lower_name = rules::lower_name(new_name);
    if lower_name == row.lower_name && new_name == row.name {
        return Ok(());
    }
    if store::name_taken(uow.tx(), &lower_name, Some(row.id)).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    let now = uow.now();
    if lower_name != row.lower_name {
        // The new name is this account's now; the old one leads to it. Ported from Gitea (MIT),
        // models/user/redirect.go (`NewUserRedirect`) and services/user/user.go (`RenameUser`), see
        // THIRD-PARTY-NOTICES.md. A change of case only leaves nothing behind.
        org_store::delete_owner_redirect(uow.tx(), &lower_name).await?;
        org_store::add_owner_redirect(uow.tx(), &row.lower_name, row.id, now).await?;
    }
    store::rename(uow.tx(), row.id, new_name, &lower_name, now).await?;
    sessions::rotate_in(uow.tx(), row.id, None).await?;
    uow.audit(
        NewEntry::new(kinds::USER_UPDATED)
            .subject(row.id)
            .detail("renamed_from", row.name.as_str()),
    );
    uow.commit().await?;
    Ok(())
}

/// Deletes an account at once, without the grace period of [`request_account_deletion`]. Administrators
/// and `System` only. A user who owns repositories is refused unless `purge` is set, which deletes the
/// repositories first; the sole owner of an organization is refused either way (hand the organization on
/// first). Issues and comments the user wrote stay with the ghost as author.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` with [`codes::OWNS_REPOSITORIES`],
/// [`codes::LAST_OWNER`] or [`codes::LAST_ADMIN`]. Publishes [`Event::AccountDeleted`].
///
/// [`request_account_deletion`]: super::request_account_deletion
pub async fn delete_user(ctx: &Ctx, actor: &Actor, user: UserRef, purge: bool) -> Result<(), Error> {
    policy::manage(actor)?;
    let row = load(ctx, &user).await?;
    let reader = ctx.store().reader();
    if !account_store::organizations_with_only_owner(reader, row.id, 1)
        .await?
        .is_empty()
    {
        return Err(Error::conflict(codes::LAST_OWNER));
    }
    let owned = account_store::owned_repositories(reader, row.id, 100).await?;
    if !owned.is_empty() {
        if !purge {
            return Err(Error::conflict(codes::OWNS_REPOSITORIES));
        }
        for repo in owned {
            repos::delete_repository(ctx, actor, RepoRef::Id(repo.id)).await?;
        }
    }
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &UserRef::Id(row.id)).await?;
    if row.is_admin && UserState::from_db(&row.state)? == UserState::Active {
        ensure_other_admin(&mut uow, row.id).await?;
    }
    if !account_store::owned_repositories(uow.tx(), row.id, 1)
        .await?
        .is_empty()
    {
        return Err(Error::conflict(codes::OWNS_REPOSITORIES));
    }
    let id: UserId = row.id;
    if account_store::delete_user(uow.tx(), id).await? {
        uow.publish(Event::AccountDeleted(AccountChange::new(id, row.name, None)));
        uow.commit().await?;
    }
    Ok(())
}
