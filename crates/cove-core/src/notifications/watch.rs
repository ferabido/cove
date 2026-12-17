//! Watching repositories and subscribing to issues (E13.1).
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`set_repository_watch`] | `all`, `participating` (the default) or `ignoring` | a signed-in user who may read the repository |
//! | [`get_repository_watch`] | the user's level and how many watch everything | the same |
//! | [`list_watched_repositories`] | the repositories the user has chosen a level for | the user, for what they may still read |
//! | [`set_issue_subscription`] | follow or mute one issue | a signed-in user who may read it |
//! | [`get_issue_subscription`] | the state and whether a comment would notify | the same |
//!
//! Automatic subscription happens in the fan-out (`fanout.rs`): the author, a commenter, a mentioned and an
//! assigned user follow the thread unless they muted it. The owner of a new repository and a new
//! collaborator start with the level `all`, as in Gitea; that is a stored choice they can change.

use cove_store::ids::{IssueId, RepoId, UserId};
use cove_store::watching as store;
use serde::Serialize;

use super::rules::{self, Cause, Interest};
use super::{WatchLevel, member};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::{IssueRef, load_issue, read_issue};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// A user's level on a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WatchStatus {
    /// The repository.
    pub repository: RepoId,
    /// The owner's name.
    pub owner: String,
    /// The repository's name.
    pub name: String,
    /// The user's level.
    pub level: WatchLevel,
    /// How many users watch all activity of the repository.
    pub watchers: i64,
}

/// A repository a user chose a level for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WatchedRepository {
    /// The repository.
    pub repository: RepoId,
    /// The owner's name.
    pub owner: String,
    /// The repository's name.
    pub name: String,
    /// `all` or `ignoring` (the default level has no row).
    pub level: WatchLevel,
    /// When the user chose it.
    pub since: cove_store::Timestamp,
}

/// Sets the actor's level on a repository. `participating` returns to the default. Setting the level they
/// have changes nothing.
///
/// Errors: `NotFound` (the repository may not be seen), `Unauthenticated`, `Forbidden`.
pub async fn set_repository_watch(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    level: WatchLevel,
) -> Result<WatchStatus, Error> {
    let user = member(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::REPOSITORY)
        .await?;
    let row = granted.into_row();
    let now = uow.now();
    store::set_watch(uow.tx(), row.id, user, level.stored(), now).await?;
    let watchers = store::count_watchers(uow.tx(), row.id).await?;
    uow.commit().await?;
    Ok(WatchStatus {
        repository: row.id,
        owner: row.owner_name,
        name: row.name,
        level,
        watchers,
    })
}

/// The actor's level on a repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_repository_watch(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<WatchStatus, Error> {
    let user = member(actor, Access::Read)?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let row = granted.into_row();
    let level = WatchLevel::from_stored(
        store::watch_level(ctx.store().reader(), row.id, user)
            .await?
            .as_deref(),
    )?;
    let watchers = store::count_watchers(ctx.store().reader(), row.id).await?;
    Ok(WatchStatus {
        repository: row.id,
        owner: row.owner_name,
        name: row.name,
        level,
        watchers,
    })
}

/// The repositories the actor chose a level for (`all` or `ignoring`), by repository id, only those they
/// may still read. `level` narrows the list.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `level` for `participating` (it is the default and
/// has no list) and on `cursor`.
pub async fn list_watched_repositories(
    ctx: &Ctx,
    actor: &Actor,
    level: Option<WatchLevel>,
    page: PageRequest,
) -> Result<Page<WatchedRepository>, Error> {
    let user = member(actor, Access::Read)?;
    list_watched_of(ctx, actor, user, level, page).await
}

/// The repositories another user watches (`all` or `ignoring`), only those the actor may read. Whoever
/// may see the user's profile.
///
/// Errors: `NotFound` (no such user), `Forbidden`; `Invalid` on `level` and `cursor`.
pub async fn list_watched_repositories_of(
    ctx: &Ctx,
    actor: &Actor,
    user: crate::users::UserRef,
    level: Option<WatchLevel>,
    page: PageRequest,
) -> Result<Page<WatchedRepository>, Error> {
    let target = crate::users::get_user(ctx, actor, user).await?.id;
    list_watched_of(ctx, actor, target, level, page).await
}

async fn list_watched_of(
    ctx: &Ctx,
    actor: &Actor,
    user: UserId,
    level: Option<WatchLevel>,
    page: PageRequest,
) -> Result<Page<WatchedRepository>, Error> {
    let level = match level {
        Some(WatchLevel::Participating) => {
            return Err(Error::invalid("level", crate::codes::INVALID));
        }
        other => other.and_then(WatchLevel::stored),
    };
    let after: Option<RepoId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode::<i64>("watched").map(RepoId::new))
        .transpose()?;
    let resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let limit = page.limit();
    let rows = store::list_watches(
        ctx.store().reader(),
        user,
        listing.visible,
        listing.only.as_deref(),
        level,
        after,
        limit + 1,
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push((
            row.repository_id,
            WatchedRepository {
                repository: row.repository_id,
                owner: row.owner_name,
                name: row.name,
                level: WatchLevel::from_stored(Some(&row.level))?,
                since: row.created_at,
            },
        ));
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(id, _)| Cursor::encode("watched", &id.get()),
        |(_, item)| item,
    ))
}

/// Whether a user follows an issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionState {
    /// Following: comments, closes and reopens notify.
    Following,
    /// Muted: only a mention or an assignment of the user notifies.
    Muted,
    /// No subscription: the repository level decides.
    NotFollowing,
}

/// A user's subscription to one issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueSubscription {
    /// The repository.
    pub repository: RepoId,
    /// The number of the issue.
    pub number: i64,
    /// The state.
    pub state: SubscriptionState,
    /// Why the subscription exists: `manual`, `author`, `commenter`, `mentioned`, `assigned`, `reviewer`.
    pub source: Option<String>,
    /// The user's level on the repository.
    pub watch: WatchLevel,
    /// Whether a comment by somebody else would notify the user now.
    pub notified: bool,
}

/// Follows (`subscribed`) or mutes an issue. A muted issue stays muted when the user comments or is
/// assigned later by their own doing; a mention or an assignment by somebody else follows again.
///
/// Errors: `NotFound` (the issue may not be seen), `Unauthenticated`, `Forbidden`.
pub async fn set_issue_subscription(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    subscribed: bool,
) -> Result<IssueSubscription, Error> {
    let user = member(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    let now = uow.now();
    store::set_subscription(uow.tx(), row.id, user, subscribed, "manual", now).await?;
    let choice = store::thread_choice(uow.tx(), row.repository_id, row.id, user).await?;
    uow.commit().await?;
    assemble(user, row.repository_id, row.number, choice)
}

/// The actor's subscription to an issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_issue_subscription(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
) -> Result<IssueSubscription, Error> {
    let user = member(actor, Access::Read)?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let choice = store::thread_choice(ctx.store().reader(), row.repository_id, row.id, user).await?;
    assemble(user, row.repository_id, row.number, choice)
}

/// The actor's level on a repository, in one query, for a page that has authorized the repository already
/// (the repository header). It reads only the actor's own stored choice and decides nothing.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn get_watch_level(ctx: &Ctx, actor: &Actor, repo: RepoId) -> Result<WatchLevel, Error> {
    let user = member(actor, Access::Read)?;
    WatchLevel::from_stored(
        store::watch_level(ctx.store().reader(), repo, user)
            .await?
            .as_deref(),
    )
}

/// The actor's subscription to a thread a page has authorized already (the issue page): one query. Like
/// [`get_watch_level`] it reads only the actor's own choices.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn get_thread_subscription(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    issue: IssueId,
    number: i64,
) -> Result<IssueSubscription, Error> {
    let user = member(actor, Access::Read)?;
    let choice = store::thread_choice(ctx.store().reader(), repo, issue, user).await?;
    assemble(user, repo, number, choice)
}

fn assemble(
    user: UserId,
    repo: RepoId,
    number: i64,
    choice: store::ThreadChoice,
) -> Result<IssueSubscription, Error> {
    let watch = WatchLevel::from_stored(choice.level.as_deref())?;
    let following = choice.subscribed;
    // Would a comment by somebody else notify this user?
    let stranger = UserId::new(0);
    let interest = Interest {
        user,
        watch,
        subscription: following,
    };
    let notified = rules::decide(Cause::Commented, Some(stranger), &interest).is_some();
    Ok(IssueSubscription {
        repository: repo,
        number,
        state: match following {
            Some(true) => SubscriptionState::Following,
            Some(false) => SubscriptionState::Muted,
            None => SubscriptionState::NotFollowing,
        },
        source: choice.source,
        watch,
        notified,
    })
}
