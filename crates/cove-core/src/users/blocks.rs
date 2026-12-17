//! Blocking users (E09.16): a signed-in user, or an organization (its owners), blocks other users. A blocked
//! user cannot follow the blocker; blocking ends the follows in both directions. The block is a private
//! list: only the blocker (and administrators) read it, and the blocked user is not told.
//!
//! | Function | Who may |
//! |---|---|
//! | [`block_user`], [`unblock_user`], [`list_blocked_users`], [`is_blocking`] for [`BlockOwner::Me`] | a signed-in user (a token needs `write:user`, `read:user` to read) |
//! | the same for [`BlockOwner::Organization`] | the owners of the organization, administrators and `System`; a token needs `write:organization` |
//!
//! Gitea also keeps blocked users out of collaborations, stars and the like; here only following is
//! refused so far (`docs/dev/api.md`, "Blocks").

use cove_store::Timestamp;
use cove_store::blocks as store;
use cove_store::ids::UserId;
use serde::Serialize;

use super::{UserRef, load, load_in};
use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::orgs::OrgRef;
use crate::page::{Cursor, Page, PageRequest};

const LIST: &str = "blocks";
/// The longest note.
pub const NOTE_MAX_LEN: usize = 255;

/// Whose block list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockOwner {
    /// The acting user's own.
    Me,
    /// An organization's.
    Organization(OrgRef),
}

/// A blocked user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BlockedUser {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// The note the blocker wrote; empty for none.
    pub note: String,
    /// Since when.
    pub since: Timestamp,
}

/// The id of the owner of the list, after the permission check. `write` asks for changing the list.
async fn owner_id(ctx: &Ctx, actor: &Actor, owner: &BlockOwner, write: bool) -> Result<UserId, Error> {
    match owner {
        BlockOwner::Me => {
            let access = if write { Access::Write } else { Access::Read };
            match actor {
                Actor::Anonymous => Err(Error::Unauthenticated),
                Actor::DeployKey(_) | Actor::System => Err(Error::Forbidden),
                Actor::User(user) => Ok(user.id()),
                Actor::Token(token) => {
                    actor.require_scope(Scope::Category(access, ScopeCategory::User))?;
                    Ok(token.user())
                }
            }
        }
        BlockOwner::Organization(org) => crate::orgs::managed_org_id(ctx, actor, org).await,
    }
}

/// Blocks `user` for the owner. Blocking again keeps the first note. The follows between the two end.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no such user or organization); `Invalid` on `user`
/// (`invalid`: oneself or the organization itself) and `note` (`too_long`).
pub async fn block_user(
    ctx: &Ctx,
    actor: &Actor,
    owner: BlockOwner,
    user: UserRef,
    note: Option<&str>,
) -> Result<(), Error> {
    let note = note.unwrap_or("").trim();
    if note.chars().count() > NOTE_MAX_LEN {
        return Err(Error::invalid("note", codes::TOO_LONG));
    }
    let blocker = owner_id(ctx, actor, &owner, true).await?;
    let target = load(ctx, &user).await?;
    if target.id == blocker {
        return Err(Error::invalid("user", codes::INVALID));
    }
    let mut uow = ctx.write(actor).await?;
    let target = load_in(&mut uow, &UserRef::Id(target.id)).await?;
    let now = uow.now();
    store::insert(uow.tx(), blocker, target.id, note, now).await?;
    cove_store::follows::delete(uow.tx(), blocker, target.id).await?;
    cove_store::follows::delete(uow.tx(), target.id, blocker).await?;
    uow.commit().await?;
    Ok(())
}

/// Lifts the block on `user`. Without a block nothing changes.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn unblock_user(ctx: &Ctx, actor: &Actor, owner: BlockOwner, user: UserRef) -> Result<(), Error> {
    let blocker = owner_id(ctx, actor, &owner, true).await?;
    let target = load(ctx, &user).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete(uow.tx(), blocker, target.id).await?;
    uow.commit().await?;
    Ok(())
}

/// Whether the owner blocks `user`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn is_blocking(ctx: &Ctx, actor: &Actor, owner: BlockOwner, user: UserRef) -> Result<bool, Error> {
    let blocker = owner_id(ctx, actor, &owner, false).await?;
    let target = load(ctx, &user).await?;
    Ok(store::is_blocked(ctx.store().reader(), blocker, target.id).await?)
}

/// The users the owner blocks, newest first.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_blocked_users(
    ctx: &Ctx,
    actor: &Actor,
    owner: BlockOwner,
    page: PageRequest,
) -> Result<Page<BlockedUser>, Error> {
    let blocker = owner_id(ctx, actor, &owner, false).await?;
    let after: Option<(i64, i64)> = page.cursor.as_ref().map(|c| c.decode(LIST)).transpose()?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        blocker,
        after.map(|(millis, id)| (Timestamp::from_unix_millis(millis), id)),
        limit + 1,
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LIST, &(row.created_at.as_unix_millis(), row.user_id.get())),
        |row| BlockedUser {
            id: row.user_id,
            name: row.name,
            display_name: row.display_name,
            note: row.note,
            since: row.created_at,
        },
    ))
}

/// `Forbidden` when `blocker` blocks `blocked` (used by the services that need a willing counterpart).
pub(crate) async fn ensure_not_blocked(ctx: &Ctx, blocker: UserId, blocked: UserId) -> Result<(), Error> {
    if store::is_blocked(ctx.store().reader(), blocker, blocked).await? {
        return Err(Error::Forbidden);
    }
    Ok(())
}
