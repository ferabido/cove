//! The removal of Git LFS objects no commit refers to (E19.4). The job [`CLEANUP_JOB`] looks at every
//! repository that holds objects, collects the pointers of all commits reachable from a branch or tag, and
//! removes the rows of the objects that no pointer names. The bytes follow with the cleanup of the object
//! store, once no repository holds the object any more.
//!
//! An object younger than [`GRACE`] stays: it is uploaded before the commit that points to it is pushed. A
//! repository whose walk hit a limit is left alone (a partial list must not delete anything).

use std::time::{Duration, SystemTime};

use cove_git::code::LfsPointers;
use cove_store::{Timestamp, lfs as store};
use serde::Serialize;

use super::policy;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;

/// The name of the job.
pub const CLEANUP_JOB: &str = "lfs.cleanup";

/// How old an unreferenced object has to be before it is removed.
pub const GRACE: Duration = Duration::from_secs(24 * 3600);

const MAX_COMMITS: usize = 200_000;
const MAX_ENTRIES: usize = 20_000_000;
const SCAN_TIMEOUT: Duration = Duration::from_secs(600);
const PAGE: u32 = 500;

/// What a cleanup did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CleanupReport {
    /// Repositories looked at.
    pub repositories: u64,
    /// Repositories left alone because the walk was cut short or failed.
    pub skipped: u64,
    /// Objects removed from repositories.
    pub removed: u64,
    /// Their size in bytes.
    pub bytes: u64,
}

/// Removes the unreferenced objects of every repository (the job). Only the system runs it.
///
/// Errors: `Forbidden` for another actor; `Internal` when the store fails.
pub async fn cleanup_objects(ctx: &Ctx, actor: &Actor) -> Result<CleanupReport, Error> {
    cleanup_older_than(ctx, actor, GRACE).await
}

/// [`cleanup_objects`] with the age given (tests make everything old).
pub async fn cleanup_older_than(ctx: &Ctx, actor: &Actor, grace: Duration) -> Result<CleanupReport, Error> {
    if !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    let mut report = CleanupReport::default();
    if !policy(ctx).enabled {
        return Ok(report);
    }
    let before = Timestamp::from_system_time(
        ctx.now()
            .to_system_time()
            .checked_sub(grace)
            .unwrap_or(SystemTime::UNIX_EPOCH),
    );
    for repo in store::repositories(ctx.store().reader()).await? {
        report.repositories += 1;
        let scan = ctx
            .repos()
            .lfs_pointers(
                repo.get(),
                LfsPointers {
                    max_commits: MAX_COMMITS,
                    max_entries: MAX_ENTRIES,
                },
                library_deadline(SCAN_TIMEOUT),
            )
            .await;
        let scan = match scan {
            Ok(scan) if !scan.truncated => scan,
            Ok(_) => {
                report.skipped += 1;
                continue;
            }
            Err(error) => {
                tracing::warn!(repo = repo.get(), %error, "cannot scan a repository for LFS pointers");
                report.skipped += 1;
                continue;
            }
        };
        let wanted: std::collections::HashSet<&str> =
            scan.pointers.iter().map(|(oid, _)| oid.as_str()).collect();
        let mut after: Option<String> = None;
        loop {
            let page = store::list(ctx.store().reader(), repo, after.as_deref(), PAGE).await?;
            let Some(last) = page.last() else { break };
            after = Some(last.oid.clone());
            let full = page.len() as u32 == PAGE;
            let stale: Vec<_> = page
                .into_iter()
                .filter(|row| row.created_at < before && !wanted.contains(row.oid.as_str()))
                .collect();
            if !stale.is_empty() {
                let mut uow = ctx.write(actor).await?;
                for row in &stale {
                    if store::delete(uow.tx(), repo, &row.oid).await? {
                        report.removed += 1;
                        report.bytes += u64::try_from(row.size).unwrap_or(0);
                    }
                }
                uow.commit().await?;
            }
            if !full {
                break;
            }
        }
    }
    Ok(report)
}
