//! Transfers of repositories to another owner (E05.13), as in Gitea.
//!
//! - **Start** ([`start_transfer`]): those who own the repository: its owning user, the owners of its
//!   owning organization, administrators and `System` (Gitea's `reqOwner`; an admin collaborator may not
//!   give the repository away). When the actor may create repositories for the new owner as well
//!   (it is themselves, an organization they own, or they are an administrator), the transfer happens at
//!   once; otherwise it waits for the new owner. At most one transfer per repository is pending.
//! - **Accept** or **decline** ([`accept_transfer`], [`decline_transfer`]): those who may create
//!   repositories for the new owner (the user themselves, owners of the organization, administrators).
//!   They see the pending transfer even if they cannot read the repository yet.
//! - **Cancel** ([`cancel_transfer`]): the user who started it, or anyone who may start one.
//!
//! On a transfer the repository keeps its id, name, storage (paths are by id: nothing moves), issues,
//! tokens restricted to it (they name its id) and collaborators, except those whose access comes from the
//! new owner now: the new owner itself and, for an organization, its members (those in one of its teams).
//! The repository leaves the repository lists of the old organization's teams. The old location `<old owner>/<name>` leads to the repository through a redirect until the
//! old owner creates or renames a repository to that name. The name must be free at the new owner when
//! the transfer starts and again when it is accepted.
//!
//! Unlike Gitea, a pending transfer to a user does not make them a collaborator to read the repository
//! first: the transfer shows them its name and description only.
//!
//! Behaviour from Gitea (MIT), v1.27.3, `services/repository/transfer.go` (`StartRepositoryTransfer`,
//! `AcceptTransferOwnership`, `RejectRepositoryTransfer`, `CancelRepositoryTransfer`) and
//! `models/repo/transfer.go`, see THIRD-PARTY-NOTICES.md.

use cove_store::Timestamp;
use cove_store::ids::{RepoId, UserId};
use cove_store::orgs as org_store;
use cove_store::repos as store;
use cove_store::transfers::{self as transfer_store, IncomingTransfers, TransferRow};
use serde::{Deserialize, Serialize};

use super::access::{self, Db, NewOwner, Wanted};
use super::{OwnerKind, RepoRef, Repository, Role, load_owner, output};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{CollaboratorRemoved, Event, RepositoryTransferRequest, RepositoryTransferred};
use crate::page::{Cursor, Page, PageRequest};
use crate::uow::UnitOfWork;
use crate::users::{UserRef, UserState};

/// The list name inside the cursors of [`list_incoming_transfers`].
const INCOMING_LIST: &str = "incoming_transfers";

/// A user or an organization taking part in a transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TransferParty {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
}

/// A pending transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryTransfer {
    /// The repository.
    pub repository: RepoId,
    /// Its name.
    pub name: String,
    /// Its description (user-written).
    pub description: String,
    /// Its owner now.
    pub owner: TransferParty,
    /// The new owner it is offered to.
    pub recipient: TransferParty,
    /// A user or an organization.
    pub recipient_kind: OwnerKind,
    /// The user who started the transfer.
    pub doer: TransferParty,
    /// When it was started.
    pub created_at: Timestamp,
}

/// Input of [`start_transfer`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct StartTransfer {
    /// The repository.
    pub repo: RepoRef,
    /// The new owner: a user or an organization.
    pub new_owner: UserRef,
}

/// Output of [`start_transfer`]: the transfer happened at once, or it waits for the new owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TransferStarted {
    /// The repository has its new owner (as the actor sees it now).
    Completed {
        /// The repository.
        repository: Box<Repository>,
    },
    /// The new owner has to accept.
    Pending {
        /// The pending transfer.
        transfer: RepositoryTransfer,
    },
}

/// Starts a transfer of a repository to another user or an organization; it happens at once when the
/// actor may create repositories for the new owner (see the module documentation).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (not owning the repository; a token without
/// `write:repository`); `Invalid` on `new_owner` (`unknown`: also an organization the actor may not see,
/// `disabled`, [`codes::IS_OWNER`]: the current owner); `Conflict` with [`codes::TRANSFER_PENDING`] or
/// [`codes::NAME_TAKEN`] (the new owner has a repository of that name). Publishes
/// [`Event::RepositoryTransferStarted`], or [`Event::RepositoryTransferred`] and
/// [`Event::CollaboratorRemoved`] for each collaborator the new owner's access replaces.
pub async fn start_transfer(
    ctx: &Ctx,
    actor: &Actor,
    input: StartTransfer,
) -> Result<TransferStarted, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    if !granted.owns() {
        return Err(Error::Forbidden);
    }
    let (new_owner, recipient) = load_owner(&mut uow, actor, &input.new_owner, "new_owner").await?;
    let repo = granted.row();
    if recipient.id == repo.owner_id {
        return Err(Error::invalid("new_owner", codes::IS_OWNER));
    }
    if UserState::from_db(&recipient.state)? == UserState::Disabled {
        return Err(Error::invalid("new_owner", codes::DISABLED));
    }
    if transfer_store::get(uow.tx(), repo.id).await?.is_some() {
        return Err(Error::conflict(codes::TRANSFER_PENDING));
    }
    if store::name_taken(uow.tx(), recipient.id, &repo.lower_name, None).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    let (id, owner, name) = (repo.id, repo.owner_id, repo.name.clone());
    if access::create(actor, Some(new_owner)).is_ok() {
        move_repository(&mut uow, id, owner, &repo.lower_name, &name, recipient.id).await?;
        uow.commit().await?;
        let repository = read_back(ctx, actor, id).await?;
        return Ok(TransferStarted::Completed {
            repository: Box::new(repository),
        });
    }
    let doer = actor.user_id().ok_or(Error::Internal)?;
    let now = uow.now();
    transfer_store::insert(uow.tx(), id, doer, recipient.id, now).await?;
    uow.publish(Event::RepositoryTransferStarted(RepositoryTransferRequest::new(
        id,
        owner,
        &name,
        recipient.id,
    )));
    let row = transfer_store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(TransferStarted::Pending {
        transfer: transfer_output(row)?,
    })
}

/// Accepts the pending transfer of a repository: it belongs to the new owner from now on.
///
/// Errors: `NotFound` (no such repository, or none the actor may read without a transfer it may accept;
/// also when nothing is pending), `Unauthenticated`, `Forbidden` (the actor sees the repository but may not
/// accept for the new owner); `Conflict` with [`codes::NAME_TAKEN`] (the new owner has a repository of
/// that name by now). Publishes [`Event::RepositoryTransferred`] and [`Event::CollaboratorRemoved`] for
/// each collaborator the new owner's access replaces.
pub async fn accept_transfer(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Repository, Error> {
    access::create(actor, None)?;
    let mut uow = ctx.write(actor).await?;
    let pending = load_for_recipient(&mut uow, ctx, actor, &repo).await?;
    let lower_name = super::rules::lower_name(&pending.repository_name);
    if store::name_taken(uow.tx(), pending.recipient_id, &lower_name, None).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    move_repository(
        &mut uow,
        pending.repository_id,
        pending.owner_id,
        &lower_name,
        &pending.repository_name,
        pending.recipient_id,
    )
    .await?;
    uow.commit().await?;
    read_back(ctx, actor, pending.repository_id).await
}

/// Declines the pending transfer of a repository: it stays with its owner.
///
/// Errors: as [`accept_transfer`], without the conflict. Publishes [`Event::RepositoryTransferDeclined`].
pub async fn decline_transfer(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<(), Error> {
    access::create(actor, None)?;
    let mut uow = ctx.write(actor).await?;
    let pending = load_for_recipient(&mut uow, ctx, actor, &repo).await?;
    transfer_store::delete(uow.tx(), pending.repository_id).await?;
    uow.publish(Event::RepositoryTransferDeclined(request(&pending)));
    uow.commit().await?;
    Ok(())
}

/// [`decline_transfer`] that answers the repository, which stays with its owner: the new owner is told what
/// they declined even when the repository is private (the pending transfer showed them its name already).
/// The `permission` of the answer is `read`.
///
/// Errors: as [`decline_transfer`].
pub async fn decline_transfer_returning(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<Repository, Error> {
    access::create(actor, None)?;
    let mut uow = ctx.write(actor).await?;
    let pending = load_for_recipient(&mut uow, ctx, actor, &repo).await?;
    transfer_store::delete(uow.tx(), pending.repository_id).await?;
    uow.publish(Event::RepositoryTransferDeclined(request(&pending)));
    uow.commit().await?;
    let mut repository = read_back(ctx, &Actor::System, pending.repository_id).await?;
    repository.permission = super::access::RepoAccess::Read;
    Ok(repository)
}

/// Cancels the pending transfer of a repository from its side: the user who started it (while they still
/// administer the repository), or those who may start one.
///
/// Errors: `NotFound` (also when nothing is pending), `Unauthenticated`, `Forbidden`. Publishes
/// [`Event::RepositoryTransferCancelled`].
pub async fn cancel_transfer(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let pending = transfer_store::get(uow.tx(), granted.row().id)
        .await?
        .ok_or(Error::NotFound)?;
    if !granted.owns() && actor.user_id() != Some(pending.doer_id) {
        return Err(Error::Forbidden);
    }
    transfer_store::delete(uow.tx(), pending.repository_id).await?;
    uow.publish(Event::RepositoryTransferCancelled(request(&pending)));
    uow.commit().await?;
    Ok(())
}

/// The pending transfer of a repository, for those who may read the repository or accept the transfer;
/// `None` when nothing is pending.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (a token without `read:repository`).
pub async fn get_transfer(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<Option<RepositoryTransfer>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let id = row.as_ref().map(|row| row.id);
    let readable = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await;
    let pending = match id {
        Some(id) => transfer_store::get(ctx.store().reader(), id).await?,
        None => None,
    };
    match (readable, pending) {
        (Ok(_), pending) => pending.map(transfer_output).transpose(),
        (Err(error), Some(pending)) => {
            if may_answer(ctx, actor, &pending).await? {
                transfer_output(pending).map(Some)
            } else {
                Err(error)
            }
        }
        (Err(error), None) => Err(error),
    }
}

/// The pending transfers the acting user may accept: to themselves or to an organization they own; oldest
/// first. `System` and administrators see only their own (an administrator accepts others' by name).
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (a token without `read:repository`); `Invalid` on
/// `cursor`.
pub async fn list_incoming_transfers(
    ctx: &Ctx,
    actor: &Actor,
    page: PageRequest,
) -> Result<Page<RepositoryTransfer>, Error> {
    let user = access::incoming_transfers(actor)?;
    let after: Option<(Timestamp, RepoId)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(INCOMING_LIST))
        .transpose()?;
    let Some(user) = user else {
        return Ok(Page {
            items: Vec::new(),
            next_cursor: None,
        });
    };
    let limit = page.limit();
    let rows = transfer_store::incoming(
        ctx.store().reader(),
        &IncomingTransfers {
            user,
            after,
            limit: limit + 1,
        },
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|row| Ok(((row.created_at, row.repository_id), transfer_output(row)?)))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(INCOMING_LIST, key),
        |(_, item)| item,
    ))
}

/// Gives the repository `id`, owned by `owner` and named `name`, to `recipient` in `uow`: the new owner,
/// the redirect from the old location, the collaborators the new owner's access replaces, the events.
async fn move_repository(
    uow: &mut UnitOfWork,
    id: RepoId,
    owner: UserId,
    lower_name: &str,
    name: &str,
    recipient: UserId,
) -> Result<(), Error> {
    let now = uow.now();
    transfer_store::delete(uow.tx(), id).await?;
    store::set_owner(uow.tx(), id, recipient, now).await?;
    // The name is the repository's at the new owner, the old location leads to it. Ported from Gitea
    // (MIT), services/repository/transfer.go (`transferOwnership`: `NewRedirect`), see
    // THIRD-PARTY-NOTICES.md.
    store::delete_redirect(uow.tx(), recipient, lower_name).await?;
    store::add_redirect(uow.tx(), owner, lower_name, id, now).await?;
    let removed = cove_store::collaborators::remove_owner_side(uow.tx(), id, recipient).await?;
    for (user, role) in removed {
        let role = Role::from_db(&role)?;
        uow.publish(Event::CollaboratorRemoved(CollaboratorRemoved::new(
            id, user, role, false,
        )));
    }
    uow.publish(Event::RepositoryTransferred(RepositoryTransferred::new(
        id, name, owner, recipient,
    )));
    Ok(())
}

/// The pending transfer of the repository `repo` names, if the actor may accept or decline it.
///
/// Errors: `NotFound` (no repository, nothing pending, or neither readable nor the actor's to accept),
/// `Unauthenticated`, `Forbidden`.
async fn load_for_recipient(
    uow: &mut UnitOfWork,
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
) -> Result<TransferRow, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), repo).await?;
    let id = row.as_ref().map(|row| row.id);
    let readable = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::REPOSITORY)
        .await
        .is_ok();
    let Some(id) = id else {
        return Err(Error::NotFound);
    };
    let Some(pending) = transfer_store::get(uow.tx(), id).await? else {
        return Err(Error::NotFound);
    };
    let recipient = recipient_of(uow, actor, &pending).await?;
    match access::create(actor, Some(recipient)) {
        Ok(()) => Ok(pending),
        Err(_) if !readable => Err(Error::NotFound),
        Err(error) => Err(error),
    }
}

/// The new owner of `pending` as the access check wants it.
async fn recipient_of(uow: &mut UnitOfWork, actor: &Actor, pending: &TransferRow) -> Result<NewOwner, Error> {
    match OwnerKind::from_db(&pending.recipient_kind)? {
        OwnerKind::User => Ok(NewOwner::User(pending.recipient_id)),
        OwnerKind::Organization => {
            let actor_may_create = match actor.user_id() {
                Some(user) => {
                    org_store::membership(uow.tx(), pending.recipient_id, user)
                        .await?
                        .may_create
                }
                None => false,
            };
            Ok(NewOwner::Organization {
                id: pending.recipient_id,
                actor_may_create,
            })
        }
    }
}

/// Whether the actor may accept `pending` (read side, for [`get_transfer`]).
async fn may_answer(ctx: &Ctx, actor: &Actor, pending: &TransferRow) -> Result<bool, Error> {
    let recipient = match OwnerKind::from_db(&pending.recipient_kind)? {
        OwnerKind::User => NewOwner::User(pending.recipient_id),
        OwnerKind::Organization => NewOwner::Organization {
            id: pending.recipient_id,
            actor_may_create: match actor.user_id() {
                Some(user) => {
                    org_store::membership(ctx.store().reader(), pending.recipient_id, user)
                        .await?
                        .may_create
                }
                None => false,
            },
        },
    };
    Ok(access::create(actor, Some(recipient)).is_ok())
}

/// The repository `id` after a transfer, as the actor sees it now (`NotFound` if they no longer may).
async fn read_back(ctx: &Ctx, actor: &Actor, id: RepoId) -> Result<Repository, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &RepoRef::Id(id)).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    output(ctx, &granted)
}

/// The event payload of a pending transfer.
fn request(pending: &TransferRow) -> RepositoryTransferRequest {
    RepositoryTransferRequest::new(
        pending.repository_id,
        pending.owner_id,
        &pending.repository_name,
        pending.recipient_id,
    )
}

fn transfer_output(row: TransferRow) -> Result<RepositoryTransfer, Error> {
    Ok(RepositoryTransfer {
        repository: row.repository_id,
        recipient_kind: OwnerKind::from_db(&row.recipient_kind)?,
        name: row.repository_name,
        description: row.repository_description,
        owner: TransferParty {
            id: row.owner_id,
            name: row.owner_name,
        },
        recipient: TransferParty {
            id: row.recipient_id,
            name: row.recipient_name,
        },
        doer: TransferParty {
            id: row.doer_id,
            name: row.doer_name,
        },
        created_at: row.created_at,
    })
}
