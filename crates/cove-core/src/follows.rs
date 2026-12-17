//! Following users (E17.7): signed-in users follow other users; the followers and the followed lists are
//! public like the profiles. Developer documentation: `docs/dev/activity.md`.
//!
//! | Function | Who may |
//! |---|---|
//! | [`follow_user`], [`unfollow_user`] | a signed-in user (a token needs `write:user`); idempotent; nobody follows themself (`Invalid`, `invalid`); only active users can be followed |
//! | [`get_follow_state`] | whoever may see the profile: the counts and whether the actor follows |
//! | [`list_followers`], [`list_following`] | whoever may see the profile; active accounts only, newest follow first |
//!
//! The dashboard feed (`activity::list_dashboard_activity`) includes what the followed users did, as far as
//! the viewer may see it.

use cove_store::Timestamp;
use cove_store::follows::{self as store};
use cove_store::ids::UserId;
use serde::Serialize;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access;
use crate::users::{self, UserRef};

const FOLLOWERS_LIST: &str = "followers";
const FOLLOWING_LIST: &str = "following";

/// A user's follows as an actor sees them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FollowState {
    /// The user.
    pub user: UserId,
    /// How many active users follow them.
    pub followers: u64,
    /// How many active users they follow.
    pub following: u64,
    /// The acting user follows them (always `false` for actors that are no user).
    pub followed_by_actor: bool,
}

/// A person in a follow list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Person {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// Since when the follow exists.
    pub since: Timestamp,
}

async fn state(ctx: &Ctx, actor: &Actor, target: UserId) -> Result<FollowState, Error> {
    let (followers, following) = store::counts(ctx.store().reader(), target).await?;
    let followed_by_actor = match access::acting_user(actor) {
        Some(me) => store::is_following(ctx.store().reader(), me, target).await?,
        None => false,
    };
    Ok(FollowState {
        user: target,
        followers: u64::try_from(followers).unwrap_or(0),
        following: u64::try_from(following).unwrap_or(0),
        followed_by_actor,
    })
}

/// Follows a user. Following again changes nothing.
///
/// Errors: `Unauthenticated`, `Forbidden` (`System`, a deploy key, a token without `write:user`),
/// `NotFound` (no such user, or not active), `Forbidden` (the user blocks the actor); `Invalid` on `user`
/// (`invalid`: oneself).
pub async fn follow_user(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<FollowState, Error> {
    change(ctx, actor, user, true).await
}

/// Stops following a user. Unfollowing somebody not followed changes nothing.
///
/// Errors: as [`follow_user`].
pub async fn unfollow_user(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<FollowState, Error> {
    change(ctx, actor, user, false).await
}

async fn change(ctx: &Ctx, actor: &Actor, user: UserRef, follow: bool) -> Result<FollowState, Error> {
    let me = access::star(actor)?;
    let target = users::get_user(ctx, actor, user).await?;
    if target.id == me {
        return Err(Error::invalid("user", codes::INVALID));
    }
    if follow {
        // A user who blocks somebody is not followed by them (E09.16).
        users::ensure_not_blocked(ctx, target.id, me).await?;
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    if follow {
        store::insert(uow.tx(), me, target.id, now).await?;
    } else {
        store::delete(uow.tx(), me, target.id).await?;
    }
    uow.commit().await?;
    state(ctx, actor, target.id).await
}

/// The counts of a user and whether the actor follows them.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the profile.
pub async fn get_follow_state(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<FollowState, Error> {
    let target = users::get_user(ctx, actor, user).await?;
    state(ctx, actor, target.id).await
}

/// The users who follow a user, newest first.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_followers(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    page: PageRequest,
) -> Result<Page<Person>, Error> {
    list(ctx, actor, user, page, true).await
}

/// The users a user follows, newest first.
///
/// Errors: as [`list_followers`].
pub async fn list_following(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    page: PageRequest,
) -> Result<Page<Person>, Error> {
    list(ctx, actor, user, page, false).await
}

async fn list(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    page: PageRequest,
    followers: bool,
) -> Result<Page<Person>, Error> {
    let name: &'static str = if followers { FOLLOWERS_LIST } else { FOLLOWING_LIST };
    let target = users::get_user(ctx, actor, user).await?;
    let after: Option<(i64, i64)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(name))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        target.id,
        followers,
        after.map(|(millis, id)| (Timestamp::from_unix_millis(millis), id)),
        limit + 1,
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let key = (row.followed_at.as_unix_millis(), row.user_id.get());
            (
                key,
                Person {
                    id: row.user_id,
                    name: row.name,
                    display_name: row.display_name,
                    since: row.followed_at,
                },
            )
        })
        .collect::<Vec<_>>();
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(name, key),
        |(_, item)| item,
    ))
}
