//! Settings of the issues unit of a repository (E10.17, E10.18): whether an issue with open blockers can
//! be closed, whether time is tracked and who may track it. The switch of the unit itself is
//! [`set_issues_enabled`](super::set_issues_enabled).
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`get_issue_settings`] | read | whoever may read the issues unit |
//! | [`update_issue_settings`] | change | admins of the repository (the settings level; also while archived) |
//!
//! A repository that never stored settings has the defaults of Gitea: closing is blocked while blockers
//! are open, time tracking is on and only writers of the unit track time.

use cove_store::issue_deps::{self as store, SettingsRow};
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, RepositoryUpdated};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

/// Who may track time on the issues of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeTrackers {
    /// Whoever writes the issues unit (Gitea: only contributors). The default.
    Writers,
    /// Every signed-in user who may read the issues.
    Readers,
}

/// The settings of the issues unit of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueSettings {
    /// An issue with open blockers cannot be closed.
    pub block_close_with_open_blockers: bool,
    /// Time tracking is on.
    pub time_tracking: bool,
    /// Who may track time.
    pub time_trackers: TimeTrackers,
}

impl IssueSettings {
    pub(super) fn from_row(row: SettingsRow) -> Self {
        Self {
            block_close_with_open_blockers: row.block_close_with_open_blockers,
            time_tracking: row.time_tracking_enabled,
            time_trackers: if row.time_tracking_writers_only {
                TimeTrackers::Writers
            } else {
                TimeTrackers::Readers
            },
        }
    }
}

/// Input of [`update_issue_settings`]: the fields to change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateIssueSettings {
    /// The repository.
    pub repo: RepoRef,
    /// Block closing an issue that has open blockers.
    #[serde(default)]
    pub block_close_with_open_blockers: Option<bool>,
    /// Switch time tracking on or off.
    #[serde(default)]
    pub time_tracking: Option<bool>,
    /// Who may track time.
    #[serde(default)]
    pub time_trackers: Option<TimeTrackers>,
}

/// The settings of the issues unit of a repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository and its issues unit).
pub async fn get_issue_settings(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<IssueSettings, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Issues))
        .await?;
    let stored = store::settings(ctx.store().reader(), granted.row().id).await?;
    Ok(IssueSettings::from_row(stored))
}

/// Changes the settings of the issues unit and returns them. Admins of the repository. A call that
/// changes nothing publishes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`. Publishes [`Event::RepositoryUpdated`] with the
/// names of the changed settings.
pub async fn update_issue_settings(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateIssueSettings,
) -> Result<IssueSettings, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repo = granted.into_row();
    let before = store::settings(uow.tx(), repo.id).await?;
    let mut after = before;
    let mut changed: Vec<&'static str> = Vec::new();
    if let Some(value) = input.block_close_with_open_blockers
        && value != before.block_close_with_open_blockers
    {
        after.block_close_with_open_blockers = value;
        changed.push("block_close_with_open_blockers");
    }
    if let Some(value) = input.time_tracking
        && value != before.time_tracking_enabled
    {
        after.time_tracking_enabled = value;
        changed.push("time_tracking");
    }
    if let Some(value) = input.time_trackers {
        let writers_only = value == TimeTrackers::Writers;
        if writers_only != before.time_tracking_writers_only {
            after.time_tracking_writers_only = writers_only;
            changed.push("time_trackers");
        }
    }
    if !changed.is_empty() {
        let now = uow.now();
        store::set_settings(uow.tx(), repo.id, after, now).await?;
        uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
            repo.id,
            repo.owner_id,
            repo.name,
            None,
            changed,
        )));
    }
    uow.commit().await?;
    Ok(IssueSettings::from_row(after))
}
