//! Repository features and limits (E05.22): the units that can be switched off (issues, pull requests,
//! releases, wiki), the template flag and the size limit of one repository.
//!
//! A unit that is switched off does not exist on any interface: every service of it answers `NotFound`
//! ([`access`](super::access), "A unit switched off"), the interfaces do not offer its pages and tools,
//! and what it stored stays and comes back when it is switched on again. The merge settings of the pull
//! requests unit are [`pulls::get_merge_settings`](crate::pulls::get_merge_settings) and
//! [`pulls::set_merge_settings`](crate::pulls::set_merge_settings); this module's tools and page show and
//! change them together with the rest.
//!
//! The units, the template flag and the merge settings are changed by those who administer the repository
//! (also while it is archived); the size limit only by administrators of the instance, since the owner of a
//! repository must not lift a limit the instance set. Whether a push stays within the limit is decided at
//! the push ([`limits`](crate::limits)); the limit of the instance
//! ([`InstanceSettings::max_repository_size_mb`](crate::instance::InstanceSettings)) and this one both
//! apply, the smaller wins.

use cove_store::repos::{self as repo_store, FeatureUpdate};
use serde::{Deserialize, Serialize};

use super::RepoRef;
use super::access::{self, Db, Wanted};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, RepositoryUpdated};
use crate::instance::{self, LIMIT_MB_MAX};

/// The features of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryFeatures {
    /// The issues unit is on.
    pub issues_enabled: bool,
    /// The pull requests unit is on.
    pub pull_requests_enabled: bool,
    /// The releases unit is on.
    pub releases_enabled: bool,
    /// The wiki unit is on.
    pub wiki_enabled: bool,
    /// The repository is a template (new repositories may start from it).
    pub is_template: bool,
    /// Megabytes the repository may grow to; 0: no limit of its own (the instance's limit may apply).
    pub size_limit_mb: u64,
}

/// Input of [`update_repository_features`]: fields left `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UpdateRepositoryFeatures {
    /// Switch the issues unit.
    #[serde(default)]
    pub issues_enabled: Option<bool>,
    /// Switch the pull requests unit.
    #[serde(default)]
    pub pull_requests_enabled: Option<bool>,
    /// Switch the releases unit.
    #[serde(default)]
    pub releases_enabled: Option<bool>,
    /// Switch the wiki unit.
    #[serde(default)]
    pub wiki_enabled: Option<bool>,
    /// Make the repository a template, or not.
    #[serde(default)]
    pub is_template: Option<bool>,
    /// The size limit in megabytes, 0 for none; only administrators of the instance may change it.
    #[serde(default)]
    pub size_limit_mb: Option<u64>,
}

fn features_of(row: &repo_store::RepoRow) -> RepositoryFeatures {
    RepositoryFeatures {
        issues_enabled: row.issues_enabled,
        pull_requests_enabled: row.pull_requests_enabled,
        releases_enabled: row.releases_enabled,
        wiki_enabled: row.wiki_enabled,
        is_template: row.is_template,
        size_limit_mb: u64::try_from(row.size_limit_mb).unwrap_or(0),
    }
}

/// The features of a repository. Whoever may see the repository may ask.
///
/// Errors: `NotFound`, `Unauthenticated`.
pub async fn get_repository_features(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<RepositoryFeatures, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(features_of(granted.row()))
}

/// Changes the features of a repository (admins of the repository, also while it is archived; the size
/// limit administrators of the instance only). Setting what is already set changes nothing. Returns the
/// features now in force.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (also the size limit of a repository admin who is not
/// an administrator of the instance); `Invalid` on `size_limit_mb` (`out_of_range`). Publishes
/// [`Event::RepositoryUpdated`] with the names of the changed fields.
pub async fn update_repository_features(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    input: UpdateRepositoryFeatures,
) -> Result<RepositoryFeatures, Error> {
    let mut v = Validation::new();
    if input.size_limit_mb.is_some_and(|mb| mb > LIMIT_MB_MAX) {
        v.check("size_limit_mb", Err(codes::OUT_OF_RANGE));
    }
    v.finish()?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let row = granted.into_row();
    if input.size_limit_mb.is_some() {
        instance::administer(actor, Access::Write)?;
    }
    let before = features_of(&row);
    let mut after = before.clone();
    let mut changed: Vec<&str> = Vec::new();
    let mut update = FeatureUpdate::default();
    for (name, wanted, current, set, slot) in [
        (
            "issues_enabled",
            input.issues_enabled,
            before.issues_enabled,
            &mut update.issues_enabled,
            &mut after.issues_enabled,
        ),
        (
            "pull_requests_enabled",
            input.pull_requests_enabled,
            before.pull_requests_enabled,
            &mut update.pull_requests_enabled,
            &mut after.pull_requests_enabled,
        ),
        (
            "releases_enabled",
            input.releases_enabled,
            before.releases_enabled,
            &mut update.releases_enabled,
            &mut after.releases_enabled,
        ),
        (
            "wiki_enabled",
            input.wiki_enabled,
            before.wiki_enabled,
            &mut update.wiki_enabled,
            &mut after.wiki_enabled,
        ),
        (
            "is_template",
            input.is_template,
            before.is_template,
            &mut update.is_template,
            &mut after.is_template,
        ),
    ] {
        if let Some(wanted) = wanted
            && wanted != current
        {
            *set = Some(wanted);
            *slot = wanted;
            changed.push(name);
        }
    }
    if let Some(mb) = input.size_limit_mb
        && mb != before.size_limit_mb
    {
        update.size_limit_mb = Some(i64::try_from(mb).map_err(|_| Error::Internal)?);
        after.size_limit_mb = mb;
        changed.push("size_limit_mb");
    }
    if changed.is_empty() {
        return Ok(before);
    }
    let now = uow.now();
    repo_store::update_features(uow.tx(), row.id, &update, now).await?;
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        row.id,
        row.owner_id,
        row.name,
        None,
        changed,
    )));
    uow.commit().await?;
    Ok(after)
}
