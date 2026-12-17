//! The cleanup of packages (job [`CLEANUP_JOB`]): cleanup rules of owners, unfinished container uploads,
//! unreferenced container blobs, empty packages, blobs no file uses (with their objects) and expired
//! registry tokens. `System` only.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::packages as store;
use serde::Serialize;

use crate::actor::Actor;
use crate::attachments::io_error;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, PackageChange};

/// The name of the cleanup job.
pub const CLEANUP_JOB: &str = "packages.cleanup";

/// How long an upload session may rest.
const UPLOAD_TTL: Duration = Duration::from_secs(24 * 3600);
/// How old an unreferenced container blob must be.
const BLOB_TTL: Duration = Duration::from_secs(24 * 3600);
/// How old a blob row without file, or an empty package, must be before the cleanup removes it.
const GRACE: Duration = Duration::from_secs(3600);
/// The most versions one rule looks at per run.
const RULE_BATCH: u32 = 10_000;

/// What one run removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CleanupReport {
    /// Versions removed by cleanup rules.
    pub versions: u64,
    /// Unfinished container uploads.
    pub uploads: u64,
    /// Container blobs no manifest names.
    pub internal_files: u64,
    /// Packages without versions.
    pub packages: u64,
    /// Blobs no file uses.
    pub blobs: u64,
    /// Their bytes.
    pub bytes: u64,
    /// Expired registry tokens.
    pub tokens: u64,
}

/// Whether `text` matches the glob `pattern` (`*` any run, `?` one character), without regard to case.
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn before(ctx: &Ctx, age: Duration) -> Timestamp {
    ctx.now().checked_sub(age).unwrap_or(Timestamp::UNIX_EPOCH)
}

/// Runs the cleanup.
///
/// Errors: `Forbidden` for any actor but `System`; `Internal`.
pub async fn cleanup_packages(ctx: &Ctx, actor: &Actor) -> Result<CleanupReport, Error> {
    cleanup_with(ctx, actor, UPLOAD_TTL, BLOB_TTL, GRACE).await
}

/// [`cleanup_packages`] with the ages given (tests make everything old).
pub(crate) async fn cleanup_with(
    ctx: &Ctx,
    actor: &Actor,
    upload_ttl: Duration,
    blob_ttl: Duration,
    grace: Duration,
) -> Result<CleanupReport, Error> {
    if !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    let mut report = CleanupReport::default();
    apply_rules(ctx, &mut report).await?;

    // Unfinished uploads.
    loop {
        let stale = store::stale_uploads(ctx.store().reader(), before(ctx, upload_ttl), 200).await?;
        if stale.is_empty() {
            break;
        }
        let mut uow = ctx.write(actor).await?;
        for row in &stale {
            store::delete_upload(uow.tx(), row.id).await?;
            let _ = std::fs::remove_file(&row.staging);
            report.uploads += 1;
        }
        uow.commit().await?;
    }

    // Container blobs that no manifest names, then versions that hold nothing.
    loop {
        let files =
            store::unreferenced_internal_files(ctx.store().reader(), before(ctx, blob_ttl), 500).await?;
        if files.is_empty() {
            break;
        }
        let mut uow = ctx.write(actor).await?;
        for id in &files {
            store::delete_file(uow.tx(), *id).await?;
            report.internal_files += 1;
        }
        uow.commit().await?;
    }

    // Packages without a public version and without an upload in progress.
    let mut uow = ctx.write(actor).await?;
    report.packages = store::delete_empty_packages(uow.tx(), before(ctx, grace)).await?;
    report.tokens = store::delete_expired_registry_tokens(uow.tx(), ctx.now()).await?;
    uow.commit().await?;

    // Blobs no file uses: the row, and the object unless an attachment uses the same content.
    let files = ctx.files();
    loop {
        let unused = store::unused_blobs(ctx.store().reader(), before(ctx, grace), 200).await?;
        if unused.is_empty() {
            break;
        }
        let mut progressed = false;
        for blob in unused {
            let _exclusive = files.gate().write().await;
            let mut uow = ctx.write(actor).await?;
            if !store::delete_blob(uow.tx(), blob.id).await? {
                continue;
            }
            uow.commit().await?;
            progressed = true;
            if !cove_store::attachments::blob_in_use(ctx.store().reader(), &blob.sha256).await?
                && files
                    .object_store()
                    .delete(&blob.sha256)
                    .await
                    .map_err(io_error)?
            {
                report.bytes += u64::try_from(blob.size).unwrap_or(0);
            }
            report.blobs += 1;
        }
        if !progressed {
            break;
        }
    }
    Ok(report)
}

async fn apply_rules(ctx: &Ctx, report: &mut CleanupReport) -> Result<(), Error> {
    let rules = store::enabled_rules(ctx.store().reader(), 10_000).await?;
    for rule in rules {
        if rule.keep_count == 0 && rule.remove_days == 0 && rule.remove_pattern.is_empty() {
            continue;
        }
        let candidates =
            store::cleanup_candidates(ctx.store().reader(), rule.owner_id, &rule.kind, RULE_BATCH).await?;
        let cutoff = (rule.remove_days > 0).then(|| {
            before(
                ctx,
                Duration::from_secs(
                    u64::try_from(rule.remove_days)
                        .unwrap_or(0)
                        .saturating_mul(86_400),
                ),
            )
        });
        let mut index = 0_i64;
        let mut current = None;
        for candidate in candidates {
            if current != Some(candidate.package_id) {
                current = Some(candidate.package_id);
                index = 0;
            }
            let position = index;
            index += 1;
            if rule.keep_count > 0 && position < rule.keep_count {
                continue;
            }
            let subject = if rule.match_full_name {
                format!("{}:{}", candidate.name, candidate.version)
            } else {
                candidate.version.clone()
            };
            if !rule.keep_pattern.is_empty() && glob_match(&rule.keep_pattern, &subject) {
                continue;
            }
            if cutoff.is_some_and(|cutoff| candidate.created_at > cutoff) {
                continue;
            }
            if !rule.remove_pattern.is_empty() && !glob_match(&rule.remove_pattern, &subject) {
                continue;
            }
            let Some(package) = store::get_package(ctx.store().reader(), candidate.package_id).await? else {
                continue;
            };
            let mut uow = ctx.write(&Actor::System).await?;
            store::delete_version(uow.tx(), candidate.id).await?;
            uow.publish(Event::PackageDeleted(PackageChange::new(
                rule.owner_id,
                package.id,
                candidate.id,
                &package.kind,
                &package.name,
                &candidate.version,
                package.repository_id,
            )));
            uow.commit().await?;
            report.versions += 1;
        }
    }
    Ok(())
}

/// Runs the cleanup with every age zero, as `System` (tests).
#[cfg(test)]
pub(crate) async fn cleanup_for_tests(ctx: &Ctx) -> CleanupReport {
    cleanup_with(
        ctx,
        &Actor::System,
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
    )
    .await
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::glob_match;

    #[test]
    fn globs() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("1.*", "1.2.3"));
        assert!(glob_match("*-rc?", "2.0-RC1"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("1.*", "2.1"));
        assert!(!glob_match("a?c", "ac"));
        assert!(glob_match("", ""));
    }
}
