//! Badges of users (E09.16): administrators award a badge by its slug and take it back; everyone who may
//! see the account may read its badges. Developer documentation: `docs/dev/api.md`.
//!
//! A badge is identified by its slug (lower-case letters, digits, `-`, `_` and `.`, at most
//! [`SLUG_MAX_LEN`]). The description and the image address are not set through the API.

use cove_store::badges as store;
use cove_store::ids::UserId;
use serde::Serialize;

use super::{UserRef, load, load_in, policy};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::security_log::{NewEntry, kinds};

/// The longest slug.
pub const SLUG_MAX_LEN: usize = 64;
/// The most badges one request changes.
pub const BADGES_PER_REQUEST_MAX: usize = 50;
/// The most badges a user has.
pub const BADGES_PER_USER_MAX: i64 = 200;

/// A badge of a user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Badge {
    /// The id.
    pub id: i64,
    /// The slug.
    pub slug: String,
    /// What it stands for; empty for none.
    pub description: String,
    /// The address of its image; empty for none.
    pub image_url: String,
}

fn check_slug(slug: &str) -> Result<(), &'static str> {
    if slug.is_empty() {
        return Err(codes::REQUIRED);
    }
    if slug.len() > SLUG_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(codes::INVALID);
    }
    Ok(())
}

fn check_slugs(slugs: &[String]) -> Result<(), Error> {
    let mut v = Validation::new();
    if slugs.len() > BADGES_PER_REQUEST_MAX {
        v.check("badge_slugs", Err(codes::TOO_LONG));
    }
    for slug in slugs {
        v.check("badge_slugs", check_slug(slug));
    }
    v.finish()
}

/// The badges of a user, oldest first, for whoever may see the account.
///
/// Errors: `Forbidden` (a token without `read:user`), `NotFound`.
pub async fn list_badges(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<Vec<Badge>, Error> {
    policy::read(actor)?;
    let row = load(ctx, &user).await?;
    badges_of(ctx, row.id).await
}

async fn badges_of(ctx: &Ctx, user: UserId) -> Result<Vec<Badge>, Error> {
    Ok(store::list(ctx.store().reader(), user)
        .await?
        .into_iter()
        .map(|row| Badge {
            id: row.id,
            slug: row.slug,
            description: row.description,
            image_url: row.image_url,
        })
        .collect())
}

/// Awards badges by slug; a badge the user has is left as it is. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `badge_slugs` (`required`, `too_long`,
/// `invalid`); `Conflict` with [`codes::LIMIT_REACHED`] ([`BADGES_PER_USER_MAX`]).
pub async fn add_badges(ctx: &Ctx, actor: &Actor, user: UserRef, slugs: &[String]) -> Result<(), Error> {
    policy::manage(actor)?;
    check_slugs(slugs)?;
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &user).await?;
    let now = uow.now();
    for slug in slugs {
        store::insert(uow.tx(), row.id, slug, now).await?;
    }
    if store::count(uow.tx(), row.id).await? > BADGES_PER_USER_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    uow.audit(
        NewEntry::new(kinds::USER_UPDATED)
            .subject(row.id)
            .detail("badges_added", slugs.len()),
    );
    uow.commit().await?;
    Ok(())
}

/// Takes badges away by slug; a badge the user does not have is skipped. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `badge_slugs`.
pub async fn remove_badges(ctx: &Ctx, actor: &Actor, user: UserRef, slugs: &[String]) -> Result<(), Error> {
    policy::manage(actor)?;
    check_slugs(slugs)?;
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &user).await?;
    for slug in slugs {
        store::delete(uow.tx(), row.id, slug).await?;
    }
    uow.audit(
        NewEntry::new(kinds::USER_UPDATED)
            .subject(row.id)
            .detail("badges_removed", slugs.len()),
    );
    uow.commit().await?;
    Ok(())
}
