//! Collaborators (E05.5): the users who may work on a repository besides its owner, each with a
//! [`Role`] (read, write or admin) that gives them that level on the repository (the model is in the
//! documentation of `repos/access.rs`).
//!
//! | Function | Who may |
//! |---|---|
//! | [`add_collaborator`], [`set_collaborator_role`], [`remove_collaborator`], [`list_collaborators`] | admins of the repository: the owner, admin collaborators, administrators, `System` (a token needs `write:repository`; `read:repository` will do for the list) |
//! | [`leave_repository`] | the collaborator themself (a token needs `write:repository`, not read-only) |
//!
//! The owner is never a collaborator of their own repository, and only active users become
//! collaborators. Who may do what is decided in `repos/access.rs`; every public function here calls it
//! (the scan in `tests/repos_access.rs` covers this file too). Deleting the repository removes its
//! collaborators.

use cove_store::collaborators::{self as store, CollaboratorRow, ListCollaborators};
use cove_store::ids::{RepoId, UserId};
use cove_store::users::{self as user_store, UserRow};
use cove_store::{StoreError, Timestamp};
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{CollaboratorAdded, CollaboratorChanged, CollaboratorRemoved, Event};
use crate::page::{Cursor, Page, PageRequest};
pub use crate::repos::Role;
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::uow::UnitOfWork;
use crate::users::{UserRef, UserState};

/// The list name inside the cursors of [`list_collaborators`].
const COLLABORATORS_LIST: &str = "collaborators";

/// A collaborator of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Collaborator {
    /// The repository.
    pub repository: RepoId,
    /// The user.
    pub user: CollaboratorUser,
    /// Their role.
    pub role: Role,
    /// When they were added.
    pub created_at: Timestamp,
    /// When their role last changed.
    pub updated_at: Timestamp,
}

/// The user of a [`Collaborator`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CollaboratorUser {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
}

/// Input of [`add_collaborator`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AddCollaborator {
    /// The repository.
    pub repo: RepoRef,
    /// The user to add: an active user other than the owner.
    pub user: UserRef,
    /// Their role.
    pub role: Role,
}

/// Input of [`set_collaborator_role`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SetCollaboratorRole {
    /// The repository.
    pub repo: RepoRef,
    /// The collaborator.
    pub user: UserRef,
    /// The new role.
    pub role: Role,
}

/// Input of [`remove_collaborator`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RemoveCollaborator {
    /// The repository.
    pub repo: RepoRef,
    /// The collaborator.
    pub user: UserRef,
}

/// Makes a user a collaborator of a repository with a role. Needs admin access to the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository); `Invalid` on `user`
/// (`unknown`, `disabled`, [`codes::IS_OWNER`]); `Conflict` with [`codes::COLLABORATOR_EXISTS`].
/// Publishes [`Event::CollaboratorAdded`].
pub async fn add_collaborator(
    ctx: &Ctx,
    actor: &Actor,
    input: AddCollaborator,
) -> Result<Collaborator, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repo = granted.row();
    let user = load_user(&mut uow, &input.user).await?;
    if user.id == repo.owner_id {
        return Err(Error::invalid("user", codes::IS_OWNER));
    }
    if UserState::from_db(&user.state)? == UserState::Disabled {
        return Err(Error::invalid("user", codes::DISABLED));
    }
    let now = uow.now();
    match store::insert(uow.tx(), repo.id, user.id, input.role.as_db(), now).await {
        Ok(()) => {}
        // The only unique key: the user and the repository.
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::COLLABORATOR_EXISTS)),
        Err(error) => return Err(error.into()),
    }
    uow.publish(Event::CollaboratorAdded(CollaboratorAdded::new(
        repo.id, user.id, input.role,
    )));
    let added = Collaborator {
        repository: repo.id,
        user: CollaboratorUser {
            id: user.id,
            name: user.name,
            display_name: user.display_name,
        },
        role: input.role,
        created_at: now,
        updated_at: now,
    };
    uow.commit().await?;
    Ok(added)
}

/// Changes the role of a collaborator. Needs admin access to the repository; an admin collaborator may
/// change their own role too. The same role again changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository); `Invalid` on `user`
/// (`unknown`); `Conflict` with [`codes::NOT_COLLABORATOR`]. Publishes [`Event::CollaboratorChanged`]
/// when the role changed.
pub async fn set_collaborator_role(
    ctx: &Ctx,
    actor: &Actor,
    input: SetCollaboratorRole,
) -> Result<Collaborator, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repo = granted.row().id;
    let user = load_user(&mut uow, &input.user).await?;
    let current = store::get(uow.tx(), repo, user.id)
        .await?
        .ok_or(Error::conflict(codes::NOT_COLLABORATOR))?;
    let previous = Role::from_db(&current.role)?;
    if previous == input.role {
        return collaborator_from_row(current);
    }
    let now = uow.now();
    store::set_role(uow.tx(), repo, user.id, input.role.as_db(), now).await?;
    uow.publish(Event::CollaboratorChanged(CollaboratorChanged::new(
        repo, user.id, input.role, previous,
    )));
    uow.commit().await?;
    Ok(Collaborator {
        role: input.role,
        updated_at: now,
        ..collaborator_from_row(current)?
    })
}

/// Removes a collaborator. Needs admin access to the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository); `Invalid` on `user`
/// (`unknown`); `Conflict` with [`codes::NOT_COLLABORATOR`]. Publishes [`Event::CollaboratorRemoved`].
pub async fn remove_collaborator(ctx: &Ctx, actor: &Actor, input: RemoveCollaborator) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repo = granted.row().id;
    let user = load_user(&mut uow, &input.user).await?;
    remove(uow, repo, user.id, false).await
}

/// Lists the collaborators of a repository, ordered by name (without regard to case), then id; one page
/// at a time. Needs admin access to the repository (the collaborators are part of its settings).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository); `Invalid` on `cursor`.
pub async fn list_collaborators(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<Collaborator>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Settings))
        .await?;
    let after: Option<(String, UserId)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(COLLABORATORS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        &ListCollaborators {
            repository_id: granted.row().id,
            after: after.as_ref().map(|(name, id)| (name.as_str(), *id)),
            limit: limit + 1,
        },
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let key = (row.user_lower_name.clone(), row.user_id);
            collaborator_from_row(row).map(|item| (key, item))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(COLLABORATORS_LIST, key),
        |(_, item)| item,
    ))
}

/// The acting user stops being a collaborator of a repository they may see.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (`System`, a token without `write:repository` or
/// read-only), `NotFound` (of the repository); `Conflict` with [`codes::NOT_COLLABORATOR`] (also for the
/// owner). Publishes [`Event::CollaboratorRemoved`] with `left`.
pub async fn leave_repository(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<(), Error> {
    let user = access::leave(actor)?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::REPOSITORY)
        .await?;
    let repo = granted.row().id;
    remove(uow, repo, user, true).await
}

/// Deletes the collaborator row of `user` and publishes the event, inside the checked command.
async fn remove(mut uow: UnitOfWork, repo: RepoId, user: UserId, left: bool) -> Result<(), Error> {
    let role = store::role_of(uow.tx(), repo, user)
        .await?
        .ok_or(Error::conflict(codes::NOT_COLLABORATOR))?;
    let role = Role::from_db(&role)?;
    store::delete(uow.tx(), repo, user).await?;
    uow.publish(Event::CollaboratorRemoved(CollaboratorRemoved::new(
        repo, user, role, left,
    )));
    uow.commit().await?;
    Ok(())
}

/// The user a [`UserRef`] names, inside a command's transaction; `Invalid { user: unknown }` when there
/// is none.
async fn load_user(uow: &mut UnitOfWork, user: &UserRef) -> Result<UserRow, Error> {
    let row = match user {
        UserRef::Id(id) => user_store::get(uow.tx(), *id).await?,
        UserRef::Name(name) => user_store::get_by_lower_name(uow.tx(), &name.to_ascii_lowercase()).await?,
    };
    row.ok_or_else(|| Error::invalid("user", codes::UNKNOWN))
}

fn collaborator_from_row(row: CollaboratorRow) -> Result<Collaborator, Error> {
    Ok(Collaborator {
        repository: row.repository_id,
        user: CollaboratorUser {
            id: row.user_id,
            name: row.user_name,
            display_name: row.display_name,
        },
        role: Role::from_db(&row.role)?,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}
