//! The scheduled cleanup of Actions: expired artifacts and unfinished uploads, unused cache entries.
//! The objects themselves are removed by the attachments cleanup once no row uses them.

use crate::ctx::Ctx;
use crate::error::Error;

/// The name of the scheduled job.
pub const CLEANUP_JOB: &str = "actions.cleanup";

/// Runs the cleanup. Returns how many artifacts, cache entries and runs it removed.
pub async fn run(ctx: &Ctx) -> Result<(u32, u32, u32), Error> {
    let artifacts = super::results::cleanup_artifacts(ctx).await?;
    let caches = super::cache::cleanup_caches(ctx).await?;
    let runs = cleanup_runs(ctx).await?;
    Ok((artifacts, caches, runs))
}

/// Deletes the finished runs older than the retention (their jobs, logs and artifact rows go with them);
/// at most 1000 per pass.
pub async fn cleanup_runs(ctx: &Ctx) -> Result<u32, Error> {
    let settings = super::settings::load(ctx).await?;
    let age = std::time::Duration::from_secs(u64::from(settings.run_retention_days) * 86_400);
    let Some(cutoff) = ctx.now().checked_sub(age) else {
        return Ok(0);
    };
    let mut tx = ctx.store().write().await?;
    let removed = cove_store::actions::admin::delete_old_runs(&mut tx, cutoff, 1000).await?;
    tx.commit().await?;
    Ok(u32::try_from(removed).unwrap_or(u32::MAX))
}
