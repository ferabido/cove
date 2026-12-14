//! Pins, locks and due dates (E10.16).
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`pin_issue`], [`unpin_issue`] | pin up to [`PINS_MAX`] issues per repository, in an order | writers of the issues unit |
//! | [`lock_issue`], [`unlock_issue`] | lock a conversation with an optional [`LockReason`] | writers of the unit |
//! | [`set_due_date`] | set, change or remove the due date | writers of the unit |
//! | [`list_pinned_issues`] | the pinned issues of a repository in order | whoever may read the unit |
//!
//! **Pins.** At most three issues of a repository are pinned; they have the positions 1 to 3 without
//! gaps (unpinning closes the gap). Pinning a fourth is a conflict ([`codes::PIN_LIMIT`]). `pin_issue` with a
//! position puts the issue there (also when it is pinned already: it moves); without one an issue that is
//! not pinned goes last and a pinned one stays. Closed issues may stay pinned.
//!
//! **Locks.** A locked conversation refuses comments and reactions from everyone who is no collaborator
//! (writer of the unit): `policy::take_part`, the conflict [`codes::CONVERSATION_LOCKED`]. Reading and
//! editing stay as they were. The reasons are Gitea's: [`LockReason`]. Locking an issue that is locked with
//! the same reason changes nothing; with another reason it replaces the reason.
//!
//! **Due dates.** Any time, also in the past; overdue is computed (open and past due, see
//! `Issue::is_overdue`). List filters `due_before`, `due_after`, `overdue` and `no_due_date` are in
//! `IssueQuery`.
//!
//! Every change is an entry of the timeline (`pinned`, `unpinned`, `locked`, `unlocked`, `due_changed`) and
//! an event ([`Event::IssuePinned`], [`Event::IssueUnpinned`], [`Event::IssueLocked`],
//! [`Event::IssueUnlocked`], [`Event::IssueDueDateChanged`]); a call that changes nothing records and
//! publishes nothing.

use cove_store::Timestamp;
use cove_store::issue_flags as store;
use cove_store::issues as issue_store;
use cove_store::issues::NewEntry;
use serde::{Deserialize, Serialize};

use super::{Issue, IssueRef, issue_from_row, kinds, load_issue, policy};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, IssueChange, IssueDueChange, IssueLockChange};
use crate::repos::RepoRef;
use crate::repos::access;
use crate::uow::UnitOfWork;

/// The most issues a repository has pinned.
pub const PINS_MAX: u32 = 3;

/// Why a conversation is locked (Gitea's reasons). In JSON `off_topic`, `too_heated`, `resolved`, `spam`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockReason {
    /// Off-topic.
    OffTopic,
    /// Too heated.
    TooHeated,
    /// Resolved.
    Resolved,
    /// Spam.
    Spam,
}

impl LockReason {
    /// The stored and JSON form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OffTopic => "off_topic",
            Self::TooHeated => "too_heated",
            Self::Resolved => "resolved",
            Self::Spam => "spam",
        }
    }

    /// The reason named `name` (`off_topic`, `too_heated`, `resolved`, `spam`); `None` for any other text.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::OffTopic, Self::TooHeated, Self::Resolved, Self::Spam]
            .into_iter()
            .find(|reason| reason.as_str() == name)
    }

    pub(super) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "off_topic" => Ok(Self::OffTopic),
            "too_heated" => Ok(Self::TooHeated),
            "resolved" => Ok(Self::Resolved),
            "spam" => Ok(Self::Spam),
            other => {
                tracing::error!(reason = other, "unknown lock reason in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// A time stored as text in a timeline entry (unix milliseconds); `None` for a missing or broken value.
pub(super) fn parse_time(text: Option<&str>) -> Option<Timestamp> {
    text.and_then(|text| text.parse::<i64>().ok())
        .map(Timestamp::from_unix_millis)
}

fn stored_time(time: Option<Timestamp>) -> Option<String> {
    time.map(|time| time.as_unix_millis().to_string())
}

/// Records the entry about a change.
async fn record(
    uow: &mut UnitOfWork,
    issue: cove_store::ids::IssueId,
    kind: &str,
    actor: &Actor,
    old: Option<&str>,
    new: Option<&str>,
) -> Result<(), Error> {
    let now = uow.now();
    issue_store::insert_entry(
        uow.tx(),
        &NewEntry {
            issue_id: issue,
            kind,
            actor_id: actor.user_id(),
            body: "",
            old_value: old,
            new_value: new,
            now,
        },
    )
    .await?;
    issue_store::touch(uow.tx(), issue, 0, now).await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Pins

/// Pins an issue or moves a pinned one (see the module documentation). `position` is 1 to
/// [`PINS_MAX`]; a larger one is clamped to the last place in use.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`] and
/// [`codes::PIN_LIMIT`]; `Invalid` on `position` (`out_of_range`). Publishes [`Event::IssuePinned`] when
/// the issue was not pinned.
pub async fn pin_issue(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    position: Option<u32>,
) -> Result<Issue, Error> {
    if position.is_some_and(|position| position == 0 || position > PINS_MAX) {
        return Err(Error::invalid("position", codes::OUT_OF_RANGE));
    }
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let mut order: Vec<_> = store::pinned(uow.tx(), row.repository_id)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let before = order.clone();
    let was_pinned = order.contains(&row.id);
    if !was_pinned && order.len() >= PINS_MAX as usize {
        return Err(Error::conflict(codes::PIN_LIMIT));
    }
    if position.is_some() || !was_pinned {
        order.retain(|id| *id != row.id);
        let index = position.map_or(order.len(), |position| (position as usize - 1).min(order.len()));
        order.insert(index, row.id);
    }
    if order != before {
        for (index, id) in order.iter().enumerate() {
            store::set_pin(uow.tx(), *id, i64::try_from(index + 1).ok()).await?;
        }
        if !was_pinned {
            record(&mut uow, row.id, kinds::PINNED, actor, None, None).await?;
            uow.publish(Event::IssuePinned(IssueChange::new(
                row.repository_id,
                row.id,
                row.number,
            )));
        }
    }
    let row = issue_store::get_by_number(uow.tx(), row.repository_id, row.number)
        .await?
        .ok_or(Error::Internal)?;
    let issue = issue_from_row(row)?;
    uow.commit().await?;
    Ok(issue)
}

/// Unpins an issue; the pins behind it move up. An issue that is not pinned changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes [`Event::IssueUnpinned`] when it was pinned.
pub async fn unpin_issue(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    if row.pin_position.is_some() {
        store::set_pin(uow.tx(), row.id, None).await?;
        let rest = store::pinned(uow.tx(), row.repository_id).await?;
        for (index, (id, _)) in rest.into_iter().enumerate() {
            store::set_pin(uow.tx(), id, i64::try_from(index + 1).ok()).await?;
        }
        record(&mut uow, row.id, kinds::UNPINNED, actor, None, None).await?;
        uow.publish(Event::IssueUnpinned(IssueChange::new(
            row.repository_id,
            row.id,
            row.number,
        )));
    }
    let row = issue_store::get_by_number(uow.tx(), row.repository_id, row.number)
        .await?
        .ok_or(Error::Internal)?;
    let issue = issue_from_row(row)?;
    uow.commit().await?;
    Ok(issue)
}

/// The pinned issues of a repository in the order of their positions. Whoever may read the issues unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_pinned_issues(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Vec<Issue>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(access::Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(
            access::Db::Reader(ctx.store()),
            row,
            access::Wanted::read(crate::repos::Unit::Issues),
        )
        .await?;
    issue_store::pinned_issues(ctx.store().reader(), granted.row().id)
        .await?
        .into_iter()
        .map(issue_from_row)
        .collect()
}

// ---------------------------------------------------------------------------------------------------
// Locks

/// Locks the conversation of an issue, with a reason or without. Locking again with the same reason
/// changes nothing; with another one it replaces the reason (a new entry, a new event).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes [`Event::IssueLocked`].
pub async fn lock_issue(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    reason: Option<LockReason>,
) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let current = row.lock_reason.as_deref().map(LockReason::from_db).transpose()?;
    if !row.is_locked || current != reason {
        store::set_lock(uow.tx(), row.id, true, reason.map(LockReason::as_str)).await?;
        record(
            &mut uow,
            row.id,
            kinds::LOCKED,
            actor,
            None,
            reason.map(LockReason::as_str),
        )
        .await?;
        uow.publish(Event::IssueLocked(IssueLockChange::new(
            IssueChange::new(row.repository_id, row.id, row.number),
            reason,
        )));
    }
    let row = issue_store::get_by_number(uow.tx(), row.repository_id, row.number)
        .await?
        .ok_or(Error::Internal)?;
    let issue = issue_from_row(row)?;
    uow.commit().await?;
    Ok(issue)
}

/// Unlocks the conversation. An issue that is not locked changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes [`Event::IssueUnlocked`] when it was locked.
pub async fn unlock_issue(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    if row.is_locked {
        store::set_lock(uow.tx(), row.id, false, None).await?;
        record(&mut uow, row.id, kinds::UNLOCKED, actor, None, None).await?;
        uow.publish(Event::IssueUnlocked(IssueChange::new(
            row.repository_id,
            row.id,
            row.number,
        )));
    }
    let row = issue_store::get_by_number(uow.tx(), row.repository_id, row.number)
        .await?
        .ok_or(Error::Internal)?;
    let issue = issue_from_row(row)?;
    uow.commit().await?;
    Ok(issue)
}

// ---------------------------------------------------------------------------------------------------
// Due dates

/// Sets, changes or (`None`) removes the due date of an issue. The same date changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes [`Event::IssueDueDateChanged`] when it changed.
pub async fn set_due_date(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    due: Option<Timestamp>,
) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    if row.due_at != due {
        store::set_due(uow.tx(), row.id, due).await?;
        record(
            &mut uow,
            row.id,
            kinds::DUE_CHANGED,
            actor,
            stored_time(row.due_at).as_deref(),
            stored_time(due).as_deref(),
        )
        .await?;
        uow.publish(Event::IssueDueDateChanged(IssueDueChange::new(
            IssueChange::new(row.repository_id, row.id, row.number),
            due,
        )));
    }
    let row = issue_store::get_by_number(uow.tx(), row.repository_id, row.number)
        .await?
        .ok_or(Error::Internal)?;
    let issue = issue_from_row(row)?;
    uow.commit().await?;
    Ok(issue)
}
