//! The avatar of a repository (E09.16): set, removed and read. Settings (admin) access changes it; whoever
//! may see the repository reads it. The upload is decoded, cropped to a square and re-encoded as PNG like
//! a user's avatar ([`crate::users::set_avatar`]).

use cove_store::Timestamp;
use cove_store::repo_surface as store;

use super::RepoRef;
use super::access::{self, Db, Wanted};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::users::{AVATAR_MAX_UPLOAD_BYTES, Avatar};

/// Replaces the avatar of a repository by the uploaded picture. Administrators of the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`; `Invalid` on
/// `avatar` (`required`, `too_long`, `invalid_image`).
pub async fn set_repository_avatar(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    upload: Vec<u8>,
) -> Result<Avatar, Error> {
    if upload.is_empty() {
        return Err(Error::invalid("avatar", codes::REQUIRED));
    }
    let limit = crate::limits::upload_limit_bytes(ctx).map_or(AVATAR_MAX_UPLOAD_BYTES, |bytes| {
        usize::try_from(bytes)
            .unwrap_or(usize::MAX)
            .min(AVATAR_MAX_UPLOAD_BYTES)
    });
    if upload.len() > limit {
        return Err(Error::invalid("avatar", codes::TOO_LONG));
    }
    let data = tokio::task::spawn_blocking(move || crate::users::profile::reencode(&upload))
        .await
        .map_err(|error| {
            tracing::error!(%error, "the repository avatar task failed");
            Error::Internal
        })??;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    if granted.row().archived {
        return Err(Error::conflict(codes::REPOSITORY_ARCHIVED));
    }
    let now = uow.now();
    let row = store::RepoAvatarRow {
        content_type: crate::users::profile::AVATAR_CONTENT_TYPE.to_owned(),
        data,
        updated_at: now,
    };
    store::set_repository_avatar(uow.tx(), granted.row().id, &row).await?;
    uow.commit().await?;
    Ok(Avatar {
        content_type: row.content_type,
        data: row.data,
        updated_at: now,
    })
}

/// Removes the avatar of a repository. Administrators of the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`.
pub async fn remove_repository_avatar(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    if granted.row().archived {
        return Err(Error::conflict(codes::REPOSITORY_ARCHIVED));
    }
    store::delete_repository_avatar(uow.tx(), granted.row().id).await?;
    uow.commit().await?;
    Ok(())
}

/// The avatar of a repository; `None` when it has none. Whoever may see the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn repository_avatar(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Option<Avatar>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(
        store::get_repository_avatar(ctx.store().reader(), granted.row().id)
            .await?
            .map(|row| Avatar {
                content_type: row.content_type,
                data: row.data,
                updated_at: row.updated_at,
            }),
    )
}

/// When the avatar of a repository was uploaded; `None` without one. Whoever may see the repository.
pub async fn repository_avatar_version(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<Option<Timestamp>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(store::repository_avatar_version(ctx.store().reader(), granted.row().id).await?)
}
