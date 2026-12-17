//! Forks (E05.15, E05.16): a fork is a repository of its own that shares its objects with the fork network
//! of its parent through an object pool (docs/dev/forks.md).
//!
//! # Rules
//!
//! - Whoever may read a repository's code may fork it, into their own account or into an organization
//!   whose repositories they may create. The fork gets the parent's visibility, description, default branch
//!   and object format; its branches and tags are the parent's at the time of the fork.
//! - An empty repository cannot be forked (`empty_repository`). An owner has one fork of a repository
//!   (`fork_exists`), and nobody forks into the owner of the parent (`own_repository`).
//! - The first fork of a repository creates its fork network and the pool; the pool takes in the parent's
//!   objects (that is the one step that costs time and disk in proportion to the parent). Every later fork
//!   borrows from the pool and stores nothing of its own until it is pushed to.
//! - Deleting, privatizing or transferring the parent changes nothing for the forks: they borrow from the
//!   pool, not from the parent. Deleting the last member of a network removes its pool.
//!
//! # Order of database and disk work
//!
//! The pool takes the parent in **before** the unit of work (it may take long, no transaction is open then);
//! the row, the bare fork (fast: it borrows) and the commit follow as for any repository. A failed commit
//! moves the new directory to the trash.

use cove_store::forks as fork_store;
use cove_store::ids::RepoId;
use cove_store::repos::{self as store, ListRepos, NewRepo, PushRecord};
use serde::{Deserialize, Serialize};

use super::access::{self, Db, NewOwner, Wanted};
use super::{
    GIT_TIMEOUT, REPOS_LIST, RepoRef, Repository, Visibility, git_failed, load_owner, output, rules,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, RepositoryCreated, RepositoryForked};
use crate::page::{Cursor, Page, PageRequest};
use crate::users::UserRef;

/// Time the pool gets to take in a repository (the first fork of a large repository copies it once).
const POOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1800);

/// Codes of the fork services.
pub mod fork_codes {
    /// The repository is empty and cannot be forked.
    pub const EMPTY_REPOSITORY: &str = "empty_repository";
    /// The owner has a fork of the repository already.
    pub const FORK_EXISTS: &str = "fork_exists";
    /// Forking into the owner of the parent: the repository is theirs already.
    pub const OWN_REPOSITORY: &str = "own_repository";
    /// The repository is no fork.
    pub const NOT_A_FORK: &str = "not_a_fork";
    /// The parent of the fork is deleted, or the actor may not read it.
    pub const PARENT_GONE: &str = "parent_gone";
    /// The branch moved while it was brought up to date.
    pub const BRANCH_CHANGED: &str = "branch_changed";
}

pub(super) fn default_none<T>() -> Option<T> {
    None
}

/// Input of [`fork_repository`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ForkRepository {
    /// The repository to fork.
    pub repo: RepoRef,
    /// The owner of the fork, a user or an organization (by name or id); the acting user when `None`.
    #[serde(default = "default_none")]
    pub owner: Option<UserRef>,
    /// The name of the fork; the parent's name when `None`.
    #[serde(default = "default_none")]
    pub name: Option<String>,
}

/// What [`get_fork_info`] tells about a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ForkInfo {
    /// The repository is a fork.
    pub is_fork: bool,
    /// What it was forked from, when that exists and the actor may read it.
    pub parent: Option<Repository>,
    /// How many forks it has (all of them, also those the actor may not see).
    pub fork_count: u64,
}

/// Forks a repository. The new repository is returned as the actor sees it.
///
/// Errors: `NotFound` (also a private repository the actor may not read), `Unauthenticated`, `Forbidden`
/// (no right to create in the owner; a token without `write:repository`); `Invalid` on `owner` (`unknown`)
/// and `name` (the repository rules); `Conflict` `name_taken`, `empty_repository`, `fork_exists`,
/// `own_repository`. Publishes [`Event::RepositoryCreated`] and [`Event::RepositoryForked`].
pub async fn fork_repository(ctx: &Ctx, actor: &Actor, input: ForkRepository) -> Result<Repository, Error> {
    access::create(actor, None)?;
    if let Some(name) = &input.name {
        let mut v = Validation::new();
        v.check("name", rules::check_name(name));
        v.finish()?;
    }

    // The parent as the actor may see it.
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let parent = granted.into_row();
    if parent.is_empty {
        return Err(Error::conflict(fork_codes::EMPTY_REPOSITORY));
    }

    // The network exists from the first fork on.
    let network = match parent.fork_network_id {
        Some(network) => network,
        None => {
            let mut uow = ctx.write(actor).await?;
            let fresh = store::get(uow.tx(), parent.id).await?.ok_or(Error::NotFound)?;
            let network = match fresh.fork_network_id {
                Some(network) => network,
                None => {
                    let now = uow.now();
                    let network = fork_store::create_network(uow.tx(), now).await?;
                    fork_store::join_network(uow.tx(), parent.id, network).await?;
                    network
                }
            };
            uow.commit().await?;
            network
        }
    };

    // The slow part, outside any transaction: the pool takes in the parent's objects.
    ctx.repos()
        .pool_take_in(
            network,
            parent.id.get(),
            parent.id.get(),
            library_deadline(POOL_TIMEOUT),
        )
        .await
        .map_err(|e| git_failed("take into a pool", parent.id, &e))?;

    let mut uow = ctx.write(actor).await?;
    let new_owner = match &input.owner {
        Some(owner) => load_owner(&mut uow, actor, owner, "owner").await?.0,
        None => NewOwner::User(
            actor
                .user_id()
                .ok_or_else(|| Error::invalid("owner", codes::REQUIRED))?,
        ),
    };
    access::create(actor, Some(new_owner))?;
    let owner = match new_owner {
        NewOwner::User(id) | NewOwner::Organization { id, .. } => id,
    };
    // The parent again, inside the transaction.
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &RepoRef::Id(parent.id)).await?;
    let parent = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::REPOSITORY)
        .await?
        .into_row();
    if owner == parent.owner_id {
        return Err(Error::conflict(fork_codes::OWN_REPOSITORY));
    }
    if fork_store::fork_of_owner(uow.tx(), parent.id, owner)
        .await?
        .is_some()
    {
        return Err(Error::conflict(fork_codes::FORK_EXISTS));
    }
    let name = input.name.clone().unwrap_or_else(|| parent.name.clone());
    let lower_name = rules::lower_name(&name);
    if store::name_taken(uow.tx(), owner, &lower_name, None).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    store::delete_redirect(uow.tx(), owner, &lower_name).await?;
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &NewRepo {
            owner_id: owner,
            name: &name,
            lower_name: &lower_name,
            description: &parent.description,
            visibility: &parent.visibility,
            default_branch: &parent.default_branch,
            object_format: &parent.object_format,
            now,
        },
    )
    .await?;
    fork_store::mark_fork(uow.tx(), id, parent.id, network).await?;
    // The fork holds the parent's Git LFS objects (E19.4): its pointers resolve as the parent's do.
    cove_store::lfs::copy_all(uow.tx(), parent.id, id, now).await?;
    if !parent.languages.is_empty() {
        store::set_languages(uow.tx(), id, &parent.languages).await?;
    }
    if let (NewOwner::Organization { .. }, Some(creator)) = (new_owner, actor.user_id()) {
        cove_store::teams::add_to_creating_teams(uow.tx(), owner, creator, id, now).await?;
    }
    ctx.repos()
        .create_fork(
            network,
            parent.id.get(),
            parent.id.get(),
            id.get(),
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_failed("fork", id, &e))?;
    let facts = ctx
        .repos()
        .facts(id.get(), library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_failed("read", id, &e))?;
    store::record_push(
        uow.tx(),
        id,
        &PushRecord {
            is_empty: facts.empty,
            git_size: i64::try_from(facts.size_bytes).unwrap_or(i64::MAX),
            default_branch: facts.head_branch.as_deref(),
            now,
        },
    )
    .await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver
        .load(Db::Tx(uow.tx()), &RepoRef::Id(id))
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::RepositoryCreated(RepositoryCreated::new(
        id,
        owner,
        &name,
        Visibility::from_db(&parent.visibility)?,
    )));
    uow.publish(Event::RepositoryForked(RepositoryForked::new(
        id, parent.id, owner,
    )));
    if let Err(error) = uow.commit().await {
        if let Err(e) = ctx
            .repos()
            .trash(id.get(), now.to_system_time(), GIT_TIMEOUT)
            .await
        {
            tracing::error!(repo = %id, error = %e, "cannot move the directory of an uncommitted fork to the trash");
        }
        return Err(error.into());
    }
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), Some(row), Wanted::REPOSITORY)
        .await?;
    output(ctx, &granted)
}

/// Whether the repository is a fork, what it was forked from and how many forks it has.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_fork_info(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<ForkInfo, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let row = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?
        .into_row();
    let parent = match row.fork_parent_id {
        Some(parent) => super::get_repository(ctx, actor, RepoRef::Id(parent)).await.ok(),
        None => None,
    };
    let count = fork_store::fork_count(ctx.store().reader(), row.id).await?;
    Ok(ForkInfo {
        is_fork: row.is_fork,
        parent,
        fork_count: u64::try_from(count).unwrap_or(0),
    })
}

/// The direct forks of a repository the actor may see, by name, one page at a time.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_forks(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<Repository>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let parent = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?
        .into_row();
    let listing = resolver.listing()?;
    let after: Option<(String, RepoId)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(REPOS_LIST))
        .transpose()?;
    let limit = page.limit();
    let filter = ListRepos {
        visible: listing.visible,
        only: listing.only.as_deref(),
        viewer: resolver.viewer(),
        owner_lower_name: None,
        visibility: None,
        lower_name_prefix: None,
        after: after.as_ref().map(|(name, id)| (name.as_str(), *id)),
        limit: limit + 1,
    };
    let rows = store::list_forks(ctx.store().reader(), parent.id, &filter).await?;
    let mut items = Vec::with_capacity(rows.len());
    for found in rows {
        let row = resolver.remember(found)?;
        let key = (row.lower_name.clone(), row.id);
        match resolver
            .authorize(Db::Reader(ctx.store()), Some(row), Wanted::REPOSITORY)
            .await
        {
            Ok(granted) => items.push((key, output(ctx, &granted)?)),
            Err(_) => tracing::error!(repo = %key.1, "the list filter showed a fork the check refuses"),
        }
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(REPOS_LIST, key),
        |(_, item)| item,
    ))
}
