//! Stars (E13.6): signed-in users star repositories they may read; the count is kept on the repository.
//!
//! | Function | Who may |
//! |---|---|
//! | [`star_repository`], [`unstar_repository`] | a signed-in user who may read the repository; a token needs `write:user` (the stars are part of the account) and, to read the repository, `read:repository` or more. `System`, anonymous actors and deploy keys cannot star. Both are idempotent: the second call changes nothing and publishes nothing |
//! | [`get_star_state`] | whoever may read the repository: the count and whether the actor starred it |
//! | [`list_stargazers`] | whoever may read the repository, so the stars of a private repository are as invisible as the repository |
//! | [`list_starred_repositories`] | whoever may list repositories (`read:repository` for a token): the repositories **the viewer may read** among the user's stars, newest star first. A star on a repository the viewer cannot read is not shown, so private stars are private, and a user who loses access to a repository no longer sees it in their own list (the star stays and shows again when the access returns) |
//!
//! The count is the column `repositories.star_count`, changed in the same transaction as the star row
//! and only when the row changed (`cove_store::stars`), so concurrent stars are counted exactly (the
//! writer is serialized) and a list of repositories sorts by it
//! ([`Sort::Stars`](crate::discovery::Sort::Stars)) without counting rows. Deleting a repository drops
//! its stars; deleting an account takes the user's stars back off the counters.
//!
//! Lists are cursor-paginated, newest star first; the cursor holds the time and id of the last item.

use cove_store::Timestamp;
use cove_store::ids::{RepoId, UserId};
use cove_store::stars::{self as store, ListStarred};
use serde::Serialize;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, RepositoryStarred, RepositoryUnstarred};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{self, RepoRef, Repository};
use crate::users::UserRef;

const STARGAZERS_LIST: &str = "stargazers";
const STARRED_LIST: &str = "starred_repositories";

/// A repository's stars as an actor sees them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct StarState {
    /// The repository.
    pub repository: RepoId,
    /// How many users starred it.
    pub star_count: u64,
    /// The acting user starred it (always `false` for actors that are no user).
    pub starred: bool,
}

/// A user who starred a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Stargazer {
    /// The user's id.
    pub id: UserId,
    /// The user's name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// When they starred.
    pub starred_at: Timestamp,
}

/// A repository a user starred.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct StarredRepository {
    /// The repository, as the viewer sees it.
    pub repository: Repository,
    /// When the user starred it.
    pub starred_at: Timestamp,
}

/// Stars a repository the actor may read. Starring again changes nothing.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (`System`, a deploy key, a token without
/// `write:user` or read-only), `NotFound` (no such repository, or the actor may not read it).
/// Publishes [`Event::RepositoryStarred`] when the star is new.
pub async fn star_repository(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<StarState, Error> {
    change(ctx, actor, repo, true).await
}

/// Takes the star back. Unstarring a repository that is not starred changes nothing.
///
/// Errors: as [`star_repository`]. Publishes [`Event::RepositoryUnstarred`] when a star was removed.
pub async fn unstar_repository(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<StarState, Error> {
    change(ctx, actor, repo, false).await
}

async fn change(ctx: &Ctx, actor: &Actor, repo: RepoRef, star: bool) -> Result<StarState, Error> {
    let user = access::star(actor)?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::REPOSITORY)
        .await?;
    let id = granted.row().id;
    let now = uow.now();
    let changed = if star {
        store::insert(uow.tx(), id, user, now).await?
    } else {
        store::delete(uow.tx(), id, user).await?
    };
    if changed {
        uow.publish(if star {
            Event::RepositoryStarred(RepositoryStarred::new(id, user))
        } else {
            Event::RepositoryUnstarred(RepositoryUnstarred::new(id, user))
        });
    }
    let count = store::count(uow.tx(), id).await?;
    uow.commit().await?;
    Ok(StarState {
        repository: id,
        star_count: u64::try_from(count).unwrap_or(0),
        starred: star,
    })
}

/// The star count of a repository and whether the actor starred it.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the repository.
pub async fn get_star_state(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<StarState, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let row = granted.row();
    let starred = match access::acting_user(actor) {
        Some(user) => store::is_starred(ctx.store().reader(), row.id, user).await?,
        None => false,
    };
    Ok(StarState {
        repository: row.id,
        star_count: u64::try_from(row.star_count).unwrap_or(0),
        starred,
    })
}

/// Whether the acting user starred the repository with this id: one query, for pages that already loaded
/// the repository through a checked service (the repository header). Only the actor's own star is
/// revealed; actors that are no user have none.
pub async fn is_starred(ctx: &Ctx, actor: &Actor, repo: RepoId) -> Result<bool, Error> {
    match access::acting_user(actor) {
        Some(user) => Ok(store::is_starred(ctx.store().reader(), repo, user).await?),
        None => Ok(false),
    }
}

/// The users who starred a repository, newest star first. Needs read access to the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the repository; `Invalid` on `cursor`.
pub async fn list_stargazers(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<Stargazer>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let after = decode(&page, STARGAZERS_LIST)?;
    let limit = page.limit();
    let rows = store::list_stargazers(ctx.store().reader(), granted.row().id, after, limit + 1).await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let key = (row.starred_at.as_unix_millis(), row.user_id.get());
            let item = Stargazer {
                id: row.user_id,
                name: row.user_name,
                display_name: row.display_name,
                starred_at: row.starred_at,
            };
            (key, item)
        })
        .collect::<Vec<_>>();
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(STARGAZERS_LIST, key),
        |(_, item)| item,
    ))
}

/// The repositories a user starred that the actor may read, newest star first.
///
/// Errors: `Unauthenticated` (anonymous on an instance that requires signing in), `Forbidden` (a token
/// without `read:repository`), `NotFound` (no such user, or an account only administrators see);
/// `Invalid` on `cursor`.
pub async fn list_starred_repositories(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    page: PageRequest,
) -> Result<Page<StarredRepository>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let target = crate::users::visible_user_id(ctx, actor, &user).await?;
    let after = decode(&page, STARRED_LIST)?;
    let limit = page.limit();
    let rows = store::list_starred(
        ctx.store().reader(),
        &ListStarred {
            user: target,
            visible: listing.visible,
            only: listing.only.as_deref(),
            viewer: resolver.viewer(),
            after,
            limit: limit + 1,
        },
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for found in rows {
        let key = (found.starred_at.as_unix_millis(), found.repo.row.id.get());
        let starred_at = found.starred_at;
        let row = resolver.remember(found.repo)?;
        let id = row.id;
        // The filter in SQL and the check agree (tested); the check runs on every row all the same.
        match resolver
            .authorize(Db::Reader(ctx.store()), Some(row), Wanted::REPOSITORY)
            .await
        {
            Ok(granted) => items.push((
                key,
                StarredRepository {
                    repository: repos::output(ctx, &granted)?,
                    starred_at,
                },
            )),
            Err(_) => tracing::error!(repo = %id, "the star filter showed a repository the check refuses"),
        }
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(STARRED_LIST, key),
        |(_, item)| item,
    ))
}

/// The position a cursor holds, as the store's.
fn decode(page: &PageRequest, list: &'static str) -> Result<Option<store::After>, Error> {
    let key: Option<(i64, i64)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(list))
        .transpose()?;
    Ok(key.map(|(millis, id)| (Timestamp::from_unix_millis(millis), id)))
}
