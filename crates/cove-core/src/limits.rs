//! The limits of the instance (E14.14): how many repositories a user may own, how large a repository may
//! grow, how large one file of a push may be, and how large an upload may be. Administrators set them in
//! the instance settings ([`InstanceSettings`](crate::instance::InstanceSettings): `max_repositories_per_user`,
//! `max_repository_size_mb`, `max_push_file_size_mb`, `max_upload_size_mb`; 0 means no limit), through
//! the `update_instance_settings` tool, the admin pages and `System`.
//!
//! | Limit | Where it is decided |
//! |---|---|
//! | repositories per user | [`create_repository`](crate::repos::create_repository) for repositories owned by a user: `Conflict` with [`codes::LIMIT_REACHED`]. Administrators and `System` are not limited; organizations are not either |
//! | repository size | the pre-receive hook of a push (the hook `check_limits` of `git_receive`): a push is refused while the repository's measured size (the objects at the last push) is over the limit, of the instance or of the repository ([`repository_limit_bytes`], the smaller wins). Deleting references is always allowed, so a repository can be brought under the limit again. A push that crosses the limit is accepted; the next one is refused |
//! | file size in a push | the same hook: a blob larger than the limit that the push brings (objects the repository did not have) refuses the whole push, naming the object |
//! | uploads | [`upload_limit_bytes`]: the avatar upload checks it; every later upload (attachments, release files) asks the same function |

use cove_store::ids::UserId;
use cove_store::repos as store;

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::instance;

/// Bytes in a megabyte (the limits are set in MB of 1024 KiB).
pub const MEGABYTE: u64 = 1024 * 1024;

/// Refuses creating a repository for `owner` (a user) when they already own the instance's maximum. The
/// actor is exempt when an administrator (or `System`).
///
/// Errors: `Conflict` with [`codes::LIMIT_REACHED`].
pub(crate) async fn check_repository_count(
    ctx: &Ctx,
    actor: &Actor,
    tx: &mut cove_store::WriteTx,
    owner: UserId,
) -> Result<(), Error> {
    let max = ctx.instance().max_repositories_per_user;
    if max == 0 || instance::administer(actor, Access::Write).is_ok() {
        return Ok(());
    }
    let owned = store::count_owned(tx, owner).await?;
    if u64::try_from(owned).unwrap_or(u64::MAX) >= u64::from(max) {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    Ok(())
}

/// The size limit of a repository in bytes: the smaller of the instance's and the repository's own limit;
/// `None` when neither is set.
pub fn repository_limit_bytes(instance_mb: u64, repository_mb: u64) -> Option<u64> {
    [instance_mb, repository_mb]
        .into_iter()
        .filter(|mb| *mb > 0)
        .min()
        .map(|mb| mb.saturating_mul(MEGABYTE))
}

/// The largest upload in bytes, `None` for no limit of the instance.
pub fn upload_limit_bytes(ctx: &Ctx) -> Option<u64> {
    match ctx.instance().max_upload_size_mb {
        0 => None,
        mb => Some(mb.saturating_mul(MEGABYTE)),
    }
}

/// The limits that apply to a push, from the instance settings and the repository row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PushLimits {
    /// The size the repository may have, in bytes.
    pub(crate) repository_bytes: Option<u64>,
    /// The largest file a push may add, in bytes.
    pub(crate) file_bytes: Option<u64>,
}

impl PushLimits {
    pub(crate) fn of(ctx: &Ctx, size_limit_mb: i64) -> Self {
        let settings = ctx.instance();
        Self {
            repository_bytes: repository_limit_bytes(
                settings.max_repository_size_mb,
                u64::try_from(size_limit_mb).unwrap_or(0),
            ),
            file_bytes: match settings.max_push_file_size_mb {
                0 => None,
                mb => Some(mb.saturating_mul(MEGABYTE)),
            },
        }
    }
}

/// The text a refused push shows (`remote: ...`) when the repository is over its size limit.
pub(crate) fn repository_too_large(size: u64, limit: u64) -> String {
    format!(
        "the repository is over its size limit ({} of {} MB); delete branches or ask an administrator",
        size.div_ceil(MEGABYTE),
        limit / MEGABYTE
    )
}

/// The text a refused push shows when it brings a file over the limit.
pub(crate) fn file_too_large(id: &str, size: u64, limit: u64) -> String {
    format!(
        "the push contains a file of {} MB (object {id}), over the limit of {} MB per file",
        size.div_ceil(MEGABYTE),
        limit / MEGABYTE
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smaller_limit_wins_and_zero_is_none() {
        assert_eq!(repository_limit_bytes(0, 0), None);
        assert_eq!(repository_limit_bytes(10, 0), Some(10 * MEGABYTE));
        assert_eq!(repository_limit_bytes(0, 5), Some(5 * MEGABYTE));
        assert_eq!(repository_limit_bytes(10, 5), Some(5 * MEGABYTE));
        assert_eq!(repository_limit_bytes(3, 5), Some(3 * MEGABYTE));
    }
}
