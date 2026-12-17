//! The scheduled cleanup of Actions: expired artifacts and unfinished uploads, unused cache entries.
//! The objects themselves are removed by the attachments cleanup once no row uses them.

use crate::ctx::Ctx;
use crate::error::Error;

/// The name of the scheduled job.
pub const CLEANUP_JOB: &str = "actions.cleanup";

/// Runs the cleanup. Returns how many artifacts and cache entries it removed.
pub async fn run(ctx: &Ctx) -> Result<(u32, u32), Error> {
    let artifacts = super::results::cleanup_artifacts(ctx).await?;
    let caches = super::cache::cleanup_caches(ctx).await?;
    Ok((artifacts, caches))
}
