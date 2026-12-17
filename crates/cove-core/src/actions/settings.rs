//! The instance-wide settings of Actions (E22.8, E22.9, E22.11): how long artifacts and caches are kept and
//! how large they may grow. Stored in the `meta` table; a missing value is the default.
//!
//! Reading is open to the services (they enforce the limits); changing needs an administrator.

use cove_store::meta;
use serde::Serialize;

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::instance::administer;

const ARTIFACT_RETENTION: &str = "actions.artifact_retention_days";
const ARTIFACT_MAX: &str = "actions.artifact_max_mb";
const CACHE_RETENTION: &str = "actions.cache_retention_days";
const CACHE_LIMIT: &str = "actions.cache_limit_mb";
const RUN_RETENTION: &str = "actions.run_retention_days";

/// The settings of Actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ActionsSettings {
    /// Days an artifact is kept (a job may ask for less, never for more).
    pub artifact_retention_days: u32,
    /// Megabytes one artifact may have.
    pub artifact_max_mb: u32,
    /// Days a cache entry is kept after it was last used.
    pub cache_retention_days: u32,
    /// Megabytes of cache one repository may keep; the least recently used entries go first.
    pub cache_limit_mb: u32,
    /// Days a finished run (with its logs) is kept.
    pub run_retention_days: u32,
}

impl Default for ActionsSettings {
    fn default() -> Self {
        Self {
            artifact_retention_days: 90,
            artifact_max_mb: 4096,
            cache_retention_days: 7,
            cache_limit_mb: 10 * 1024,
            run_retention_days: 365,
        }
    }
}

/// The settings now.
pub async fn load(ctx: &Ctx) -> Result<ActionsSettings, Error> {
    let db = ctx.store().reader();
    let defaults = ActionsSettings::default();
    let read =
        |text: Option<String>, default: u32| text.and_then(|t| t.parse::<u32>().ok()).unwrap_or(default);
    Ok(ActionsSettings {
        artifact_retention_days: read(
            meta::get(db, ARTIFACT_RETENTION).await?,
            defaults.artifact_retention_days,
        ),
        artifact_max_mb: read(meta::get(db, ARTIFACT_MAX).await?, defaults.artifact_max_mb),
        cache_retention_days: read(
            meta::get(db, CACHE_RETENTION).await?,
            defaults.cache_retention_days,
        ),
        cache_limit_mb: read(meta::get(db, CACHE_LIMIT).await?, defaults.cache_limit_mb),
        run_retention_days: read(meta::get(db, RUN_RETENTION).await?, defaults.run_retention_days),
    })
}

/// Reads the settings (administrators).
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn get_settings(ctx: &Ctx, actor: &Actor) -> Result<ActionsSettings, Error> {
    administer(actor, Access::Read)?;
    load(ctx).await
}

/// Changes the settings (administrators). Every value is at least 1 and at most 100 000.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on the field that is out of range
/// (`out_of_range`).
pub async fn set_settings(
    ctx: &Ctx,
    actor: &Actor,
    settings: ActionsSettings,
) -> Result<ActionsSettings, Error> {
    administer(actor, Access::Write)?;
    for (field, value) in [
        ("artifact_retention_days", settings.artifact_retention_days),
        ("artifact_max_mb", settings.artifact_max_mb),
        ("cache_retention_days", settings.cache_retention_days),
        ("cache_limit_mb", settings.cache_limit_mb),
        ("run_retention_days", settings.run_retention_days),
    ] {
        if !(1..=100_000).contains(&value) {
            return Err(Error::invalid(field, codes::OUT_OF_RANGE));
        }
    }
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    for (key, value) in [
        (ARTIFACT_RETENTION, settings.artifact_retention_days),
        (ARTIFACT_MAX, settings.artifact_max_mb),
        (CACHE_RETENTION, settings.cache_retention_days),
        (CACHE_LIMIT, settings.cache_limit_mb),
        (RUN_RETENTION, settings.run_retention_days),
    ] {
        meta::set(&mut tx, key, &value.to_string(), now).await?;
    }
    tx.commit().await?;
    Ok(settings)
}
