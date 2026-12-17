//! Time tracking (E10.18): stopwatches, manual entries, estimates and totals.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`start_stopwatch`], [`stop_stopwatch`], [`cancel_stopwatch`] | the actor's stopwatch on an issue; stopping stores the elapsed time as an entry | trackers (below); cancelling: whoever may read the issue |
//! | [`my_stopwatch`] | the actor's running stopwatch, if any | signed-in users |
//! | [`add_time`], [`delete_time`] | enter time by hand; delete an entry | trackers; deleting: the author of the entry only |
//! | [`set_estimate`] | the estimate of an issue (0 clears it) | writers of the unit |
//! | [`list_time`], [`get_time_summary`], [`milestone_time`] | entries, totals per issue and per milestone | whoever may read the issue |
//!
//! # Rules
//!
//! - **The switch.** Time tracking is a per-repository setting
//!   ([`IssueSettings::time_tracking`](super::IssueSettings), on by default). Off, every change answers
//!   `Conflict` [`codes::TIME_TRACKING_DISABLED`]; what was recorded stays and can be read.
//! - **Trackers** are whoever writes the unit, or with [`TimeTrackers::Readers`](super::TimeTrackers)
//!   every signed-in user who may read it (Gitea's `AllowOnlyContributorsToTrackTime`). Tokens need
//!   `write:issue`. Archived repositories refuse changes.
//! - **One running stopwatch per user**, on one issue. Starting a second answers `Conflict`
//!   [`codes::STOPWATCH_RUNNING`]; starting the one that runs changes nothing. Stopping stores the
//!   elapsed seconds, rounded up, at least one; stopping without a stopwatch is `Conflict`
//!   [`codes::NO_STOPWATCH`]. Cancelling without one changes nothing.
//! - **Entries** are 1 to [`MAX_ENTRY_SECONDS`] seconds. Only the author deletes an entry (also not a
//!   writer or an administrator); the totals count every entry, also those of deleted accounts.
//! - **Estimates** are at most [`MAX_ESTIMATE_SECONDS`].
//!
//! The behaviour follows Gitea's time tracking and stopwatches (no code ported).

use cove_store::Timestamp;
use cove_store::ids::{IssueId, MilestoneId, TimeEntryId, UserId};
use cove_store::issue_deps as deps;
use cove_store::issue_time::{self as store, TimeRow};
use cove_store::issues as issue_store;
use serde::{Deserialize, Serialize};

use super::{IssueRef, IssueUser, MilestoneRef, load_issue, policy, read_issue};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, IssueChange, IssueTimeChange};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{Authorized, Resolver};
use crate::uow::UnitOfWork;

/// The longest entry in seconds (1,000 hours).
pub const MAX_ENTRY_SECONDS: i64 = 3_600_000;
/// The longest estimate in seconds (100,000 hours).
pub const MAX_ESTIMATE_SECONDS: i64 = 360_000_000;
/// The most users listed in a summary.
const SUMMARY_USERS: u32 = 20;
/// The list name inside the cursors of [`list_time`].
const TIME_LIST: &str = "issue_time";

/// A running stopwatch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Stopwatch {
    /// The issue it runs on.
    pub issue: IssueId,
    /// The owner of the issue's repository.
    pub owner: String,
    /// The repository.
    pub repository: String,
    /// The number of the issue.
    pub number: i64,
    /// The title of the issue (user content).
    pub title: String,
    /// When it was started.
    pub started_at: Timestamp,
    /// The seconds since it was started, by the clock of the call.
    pub elapsed_seconds: i64,
}

/// An entry of tracked time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TimeEntry {
    /// The id.
    pub id: TimeEntryId,
    /// The issue.
    pub issue: IssueId,
    /// Who spent it; `None` when the account is gone.
    pub user: Option<IssueUser>,
    /// The seconds.
    pub seconds: i64,
    /// When it was entered.
    pub created_at: Timestamp,
}

/// What one user spent on an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct UserTime {
    /// The user; `None`: accounts that are gone.
    pub user: Option<IssueUser>,
    /// The seconds.
    pub seconds: i64,
}

/// The time of an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TimeSummary {
    /// Time tracking is on for the repository.
    pub enabled: bool,
    /// The actor may track time on this issue (the switch, their level and the setting for trackers).
    pub can_track: bool,
    /// The estimate in seconds; 0: none.
    pub estimate_seconds: i64,
    /// All tracked time in seconds.
    pub spent_seconds: i64,
    /// The number of entries.
    pub entries: u64,
    /// The time per user, most first (the first 20).
    pub by_user: Vec<UserTime>,
    /// When the actor's stopwatch on this issue was started; `None` when none runs here.
    pub running_since: Option<Timestamp>,
}

/// The time of the issues in a milestone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TimeTotals {
    /// Time tracking is on for the repository (when off, the sums are 0 and not to be shown).
    pub enabled: bool,
    /// The sum of the estimates in seconds.
    pub estimate_seconds: i64,
    /// The sum of the tracked time in seconds.
    pub spent_seconds: i64,
}

/// Input of [`add_time`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AddTime {
    /// The issue.
    pub issue: IssueRef,
    /// The seconds: 1 to [`MAX_ENTRY_SECONDS`].
    pub seconds: i64,
}

fn person(id: Option<UserId>, name: Option<String>, display: Option<String>) -> Option<IssueUser> {
    IssueUser::of(id, name, display)
}

fn entry_from_row(row: TimeRow) -> TimeEntry {
    TimeEntry {
        id: row.id,
        issue: row.issue_id,
        user: person(row.user_id, row.user_name, row.user_display_name),
        seconds: row.seconds,
        created_at: row.created_at,
    }
}

fn elapsed_seconds(started: Timestamp, now: Timestamp) -> i64 {
    (now.as_unix_millis() - started.as_unix_millis()).max(0) / 1000
}

/// Whether the actor writes the issues unit of the repository.
fn writes(granted: &Authorized, unit: crate::repos::Unit) -> bool {
    granted.level().allows(unit) == Some(Access::Write)
}

/// Who may track time in a repository, inside a command: the user, or the refusal.
async fn tracker(
    uow: &mut UnitOfWork,
    actor: &Actor,
    granted: &Authorized,
    unit: crate::repos::Unit,
) -> Result<UserId, Error> {
    let user = policy::participate(actor, granted, unit)?;
    let settings = deps::settings(uow.tx(), granted.row().id).await?;
    if settings.time_tracking_writers_only && !writes(granted, unit) {
        return Err(Error::Forbidden);
    }
    if !settings.time_tracking_enabled {
        return Err(Error::conflict(codes::TIME_TRACKING_DISABLED));
    }
    Ok(user)
}

fn change_of(row: &issue_store::IssueRow) -> IssueChange {
    IssueChange::new(row.repository_id, row.id, row.number)
}

fn stopwatch_view(
    now: Timestamp,
    row: &issue_store::IssueRow,
    owner: String,
    repository: String,
    started_at: Timestamp,
) -> Stopwatch {
    Stopwatch {
        issue: row.id,
        owner,
        repository,
        number: row.number,
        title: row.title.clone(),
        started_at,
        elapsed_seconds: elapsed_seconds(started_at, now),
    }
}

/// Starts the actor's stopwatch on an issue. Trackers of the unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`],
/// [`codes::TIME_TRACKING_DISABLED`], [`codes::STOPWATCH_RUNNING`] (another issue's stopwatch runs).
pub async fn start_stopwatch(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Stopwatch, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    let user = tracker(&mut uow, actor, &granted, kind.unit()).await?;
    let repo = granted.row();
    let (owner, name) = (repo.owner_name.clone(), repo.name.clone());
    let started_at = match store::stopwatch_of_user(uow.tx(), user).await? {
        Some(running) if running.issue_id == row.id => running.started_at,
        Some(_) => return Err(Error::conflict(codes::STOPWATCH_RUNNING)),
        None => {
            let now = uow.now();
            store::start_stopwatch(uow.tx(), row.id, user, now).await?;
            now
        }
    };
    let view = stopwatch_view(uow.now(), &row, owner, name, started_at);
    uow.commit().await?;
    Ok(view)
}

/// Stops the actor's stopwatch on an issue and stores the elapsed time as an entry. Trackers of the
/// unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`],
/// [`codes::TIME_TRACKING_DISABLED`], [`codes::NO_STOPWATCH`]. Publishes [`Event::IssueTimeLogged`].
pub async fn stop_stopwatch(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<TimeEntry, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    let user = tracker(&mut uow, actor, &granted, kind.unit()).await?;
    let running = store::stopwatch_of_user(uow.tx(), user)
        .await?
        .filter(|running| running.issue_id == row.id)
        .ok_or_else(|| Error::conflict(codes::NO_STOPWATCH))?;
    let now = uow.now();
    store::delete_stopwatch(uow.tx(), row.id, user).await?;
    let elapsed_ms = (now.as_unix_millis() - running.started_at.as_unix_millis()).max(0);
    let seconds = ((elapsed_ms + 999) / 1000).clamp(1, MAX_ENTRY_SECONDS);
    let entry = record(&mut uow, &row, user, seconds).await?;
    uow.commit().await?;
    Ok(entry)
}

/// Cancels the actor's stopwatch on an issue without storing time. Whoever may read the issue; without
/// a running stopwatch nothing changes.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
pub async fn cancel_stopwatch(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    let user = policy::participate(actor, &granted, kind.unit())?;
    store::delete_stopwatch(uow.tx(), row.id, user).await?;
    uow.commit().await?;
    Ok(())
}

/// The actor's running stopwatch, `None` when there is none (or the issue is no longer readable).
///
/// Errors: `Unauthenticated` (anonymous actors).
pub async fn my_stopwatch(ctx: &Ctx, actor: &Actor) -> Result<Option<Stopwatch>, Error> {
    let user = actor.user_id().ok_or(Error::Unauthenticated)?;
    let Some(running) = store::stopwatch_of_user(ctx.store().reader(), user).await? else {
        return Ok(None);
    };
    let Some(source) = issue_store::sources(ctx.store().reader(), &[running.issue_id])
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    let reference = IssueRef::new(RepoRef::Id(source.repository_id), source.number);
    let mut resolver = Resolver::new(ctx, actor);
    match read_issue(ctx, &mut resolver, &reference).await {
        Ok(_) => Ok(Some(Stopwatch {
            issue: source.id,
            owner: source.owner_name,
            repository: source.repository_name,
            number: source.number,
            title: source.title,
            started_at: running.started_at,
            elapsed_seconds: elapsed_seconds(running.started_at, ctx.now()),
        })),
        Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => Ok(None),
        Err(other) => Err(other),
    }
}

async fn record(
    uow: &mut UnitOfWork,
    row: &issue_store::IssueRow,
    user: UserId,
    seconds: i64,
) -> Result<TimeEntry, Error> {
    let now = uow.now();
    let id = store::insert_time(uow.tx(), row.id, user, seconds, now).await?;
    issue_store::touch(uow.tx(), row.id, 0, now).await?;
    let stored = store::get_time(uow.tx(), row.id, id)
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::IssueTimeLogged(IssueTimeChange::new(
        change_of(row),
        seconds,
    )));
    Ok(entry_from_row(stored))
}

/// Enters time by hand. Trackers of the unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`],
/// [`codes::TIME_TRACKING_DISABLED`]; `Invalid` on `seconds` ([`codes::OUT_OF_RANGE`]). Publishes
/// [`Event::IssueTimeLogged`].
pub async fn add_time(ctx: &Ctx, actor: &Actor, input: AddTime) -> Result<TimeEntry, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    let user = tracker(&mut uow, actor, &granted, kind.unit()).await?;
    if !(1..=MAX_ENTRY_SECONDS).contains(&input.seconds) {
        return Err(Error::invalid("seconds", codes::OUT_OF_RANGE));
    }
    let entry = record(&mut uow, &row, user, input.seconds).await?;
    uow.commit().await?;
    Ok(entry)
}

/// Deletes an entry of tracked time: its author only (the entry of an account that is gone cannot be
/// deleted). Works while time tracking is off.
///
/// Errors: `NotFound` (also an entry of another issue), `Unauthenticated`, `Forbidden` (not the
/// author); `Conflict` [`codes::REPOSITORY_ARCHIVED`]. Publishes [`Event::IssueTimeDeleted`].
pub async fn delete_time(ctx: &Ctx, actor: &Actor, issue: IssueRef, entry: TimeEntryId) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    let user = policy::participate(actor, &granted, kind.unit())?;
    let found = store::get_time(uow.tx(), row.id, entry)
        .await?
        .ok_or(Error::NotFound)?;
    if found.user_id != Some(user) {
        return Err(Error::Forbidden);
    }
    store::delete_time(uow.tx(), entry).await?;
    let now = uow.now();
    issue_store::touch(uow.tx(), row.id, 0, now).await?;
    uow.publish(Event::IssueTimeDeleted(IssueTimeChange::new(
        change_of(&row),
        found.seconds,
    )));
    uow.commit().await?;
    Ok(())
}

/// Sets the estimate of an issue in seconds (0 clears it) and returns the summary. Writers of the unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`],
/// [`codes::TIME_TRACKING_DISABLED`]; `Invalid` on `seconds` ([`codes::OUT_OF_RANGE`]). Publishes
/// [`Event::IssueEstimateChanged`] when it changed.
pub async fn set_estimate(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    seconds: i64,
) -> Result<TimeSummary, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    if !deps::settings(uow.tx(), row.repository_id)
        .await?
        .time_tracking_enabled
    {
        return Err(Error::conflict(codes::TIME_TRACKING_DISABLED));
    }
    if !(0..=MAX_ESTIMATE_SECONDS).contains(&seconds) {
        return Err(Error::invalid("seconds", codes::OUT_OF_RANGE));
    }
    if store::estimate(uow.tx(), row.id).await? != seconds {
        let now = uow.now();
        store::set_estimate(uow.tx(), row.id, seconds).await?;
        issue_store::touch(uow.tx(), row.id, 0, now).await?;
        uow.publish(Event::IssueEstimateChanged(IssueTimeChange::new(
            change_of(&row),
            seconds,
        )));
    }
    uow.commit().await?;
    get_time_summary(ctx, actor, issue).await
}

/// The entries of an issue, newest first, one page at a time. Whoever may read the issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_time(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    page: PageRequest,
) -> Result<Page<TimeEntry>, Error> {
    let before: Option<TimeEntryId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TIME_LIST))
        .transpose()?;
    let mut resolver = Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let limit = page.limit();
    let rows = store::list_times(ctx.store().reader(), row.id, before, limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(TIME_LIST, &row.id),
        entry_from_row,
    ))
}

/// An entry of the acting user's own time, with the place of its issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MyTimeEntry {
    /// The id.
    pub id: TimeEntryId,
    /// The issue.
    pub issue: IssueId,
    /// The repository of the issue.
    pub repository: cove_store::ids::RepoId,
    /// The number of the issue in its repository.
    pub number: i64,
    /// The seconds.
    pub seconds: i64,
    /// When it was entered.
    pub created_at: Timestamp,
}

/// The time the acting user entered on any issue, newest first, between `since` (inclusive) and `until`
/// (exclusive). Entries in repositories the user can no longer read are not filtered here: the caller
/// reads the issue through the services, which refuse it.
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without `read:issue`); `Invalid` on `cursor`.
pub async fn list_my_time(
    ctx: &Ctx,
    actor: &Actor,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    page: PageRequest,
) -> Result<Page<MyTimeEntry>, Error> {
    let user = match actor {
        Actor::Anonymous => return Err(Error::Unauthenticated),
        Actor::System | Actor::DeployKey(_) => return Err(Error::Forbidden),
        Actor::User(user) => user.id(),
        Actor::Token(token) => {
            actor.require_scope(crate::actor::Scope::Category(
                Access::Read,
                crate::actor::ScopeCategory::Issue,
            ))?;
            token.user()
        }
    };
    let before: Option<TimeEntryId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode("my_time"))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list_times_of_user(ctx.store().reader(), user, since, until, before, limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode("my_time", &row.id),
        |row| MyTimeEntry {
            id: row.id,
            issue: row.issue_id,
            repository: row.repository_id,
            number: row.number,
            seconds: row.seconds,
            created_at: row.created_at,
        },
    ))
}

/// The estimate, the tracked time and who may track, for an issue. Whoever may read the issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_time_summary(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<TimeSummary, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let reader = ctx.store().reader();
    let settings = deps::settings(reader, row.repository_id).await?;
    let (spent, entries, estimate) = store::totals(reader, row.id).await?;
    let by_user = if entries == 0 {
        Vec::new()
    } else {
        store::spent_by_user(reader, row.id, SUMMARY_USERS).await?
    }
    .into_iter()
    .map(|(id, name, display, seconds)| UserTime {
        user: person(id, name, display),
        seconds,
    })
    .collect();
    let running_since = match actor.user_id() {
        Some(user) => store::stopwatch_of_user(reader, user)
            .await?
            .filter(|running| running.issue_id == row.id)
            .map(|running| running.started_at),
        None => None,
    };
    let unit = kind.unit();
    // The same decision as `tracker`, without the archive: the page shows the controls only to those
    // whose call would pass the permission part.
    let can_track = settings.time_tracking_enabled
        && !granted.row().archived
        && actor.user_id().is_some()
        && policy::participate(actor, &granted, unit).is_ok()
        && (!settings.time_tracking_writers_only || writes(&granted, unit));
    Ok(TimeSummary {
        enabled: settings.time_tracking_enabled,
        can_track,
        estimate_seconds: estimate,
        spent_seconds: spent,
        entries: u64::try_from(entries).unwrap_or(0),
        by_user,
        running_since,
    })
}

/// The estimates and tracked time of the issues in a milestone. Whoever may read the issues unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn milestone_time(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    milestone: MilestoneRef,
) -> Result<TimeTotals, Error> {
    let found = super::get_milestone(ctx, actor, repo, milestone).await?;
    let settings = deps::settings(ctx.store().reader(), found.repository).await?;
    if !settings.time_tracking_enabled {
        return Ok(TimeTotals {
            enabled: false,
            estimate_seconds: 0,
            spent_seconds: 0,
        });
    }
    let id: MilestoneId = found.id;
    let (estimate, spent) = store::milestone_totals(ctx.store().reader(), id).await?;
    Ok(TimeTotals {
        enabled: true,
        estimate_seconds: estimate,
        spent_seconds: spent,
    })
}
