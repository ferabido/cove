//! Milestones (E10.5): the milestones of a repository (title, description, due date, open or closed,
//! progress) and putting issues into them.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`create_milestone`], [`update_milestone`], [`close_milestone`], [`reopen_milestone`], [`delete_milestone`] | manage the milestones of a repository | writers of the issues unit |
//! | [`set_issue_milestone`] | put an issue into a milestone or take it out (timeline entries `milestoned`, `demilestoned`) | writers of the unit |
//! | [`list_milestones`], [`get_milestone`], [`issue_milestone`] | read | whoever may read the unit |
//!
//! A [`Milestone`] shows its **progress**: the open and closed issues (and pull requests) in it and the
//! percentage of closed ones (rounded down; no issues: 0). It is **overdue** while it is open and its due
//! date has passed (the clock of the call). Titles are unique per repository without regard to case.
//! Closing a milestone leaves its issues in it. Deleting one takes its issues out without timeline
//! entries (they lose the link, Gitea does the same); the entries already written keep the title.
//!
//! Who may do what is decided in `policy.rs`.

use cove_store::ids::{IssueId, MilestoneId, RepoId, UserId};
use cove_store::issue_links::{self as links, NewRefEntry};
use cove_store::issues as issue_store;
use cove_store::milestones::{self as store, ListMilestones, MilestoneRow, MilestoneUpdate, NewMilestone};
use cove_store::{StoreError, Timestamp};
use serde::{Deserialize, Serialize};

use super::{IssueRef, IssueState, authorize_organize, kinds, load_issue, policy, read_issue};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, IssueChange, IssueMilestoneChanged};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::uow::UnitOfWork;

/// The list name inside the cursors of [`list_milestones`].
const MILESTONES_LIST: &str = "milestones";
/// The longest title of a milestone, in characters.
pub const MILESTONE_TITLE_MAX_LEN: usize = 255;
/// The longest description of a milestone, in characters.
pub const MILESTONE_DESCRIPTION_MAX_LEN: usize = 65_536;

/// A milestone of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Milestone {
    /// The id.
    pub id: MilestoneId,
    /// The repository.
    pub repository: RepoId,
    /// The title as given.
    pub title: String,
    /// The description (user content); empty when not given.
    pub description: String,
    /// The due date; `None` when there is none.
    pub due_at: Option<Timestamp>,
    /// Open or closed.
    pub state: IssueState,
    /// While closed: when.
    pub closed_at: Option<Timestamp>,
    /// The number of open issues (and pull requests) in it.
    pub open_issues: u64,
    /// The number of closed issues (and pull requests) in it.
    pub closed_issues: u64,
    /// The share of closed issues in percent, rounded down; 0 without issues.
    pub progress_percent: u8,
    /// Open and past its due date (by the clock of the call).
    pub overdue: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

/// A milestone of a repository named by its id or its title (case-insensitive). In JSON a number or a
/// string.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum MilestoneRef {
    /// By id.
    Id(MilestoneId),
    /// By title.
    Title(String),
}

impl From<MilestoneId> for MilestoneRef {
    fn from(id: MilestoneId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for MilestoneRef {
    fn from(title: &str) -> Self {
        Self::Title(title.to_owned())
    }
}

/// Input of [`create_milestone`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateMilestone {
    /// The repository.
    pub repo: RepoRef,
    /// The title: 1 to 255 characters after trimming, on one line.
    pub title: String,
    /// The description: at most 65,536 characters.
    #[serde(default)]
    pub description: String,
    /// The due date.
    #[serde(default)]
    pub due_at: Option<Timestamp>,
}

/// Input of [`update_milestone`]: the fields to change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateMilestone {
    /// The repository.
    pub repo: RepoRef,
    /// The milestone.
    pub milestone: MilestoneRef,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new description (empty removes it).
    #[serde(default)]
    pub description: Option<String>,
    /// A new due date.
    #[serde(default)]
    pub due_at: Option<Timestamp>,
    /// Remove the due date (ignored when `due_at` is given).
    #[serde(default)]
    pub clear_due_at: bool,
}

// ---------------------------------------------------------------------------------------------------
// Validation and output

fn check_title(title: &str) -> Result<(), &'static str> {
    if title.is_empty() {
        Err(codes::REQUIRED)
    } else if title.chars().count() > MILESTONE_TITLE_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if title.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn check_description(description: &str) -> Result<(), &'static str> {
    if description.chars().count() > MILESTONE_DESCRIPTION_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if description.contains('\0') {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// The milestone as shown at `now`.
fn milestone_from_row(row: MilestoneRow, now: Timestamp) -> Milestone {
    let open = u64::try_from(row.open_issues).unwrap_or(0);
    let closed = u64::try_from(row.closed_issues).unwrap_or(0);
    let total = open + closed;
    let progress = (closed * 100).checked_div(total).unwrap_or(0);
    Milestone {
        id: row.id,
        repository: row.repository_id,
        title: row.title,
        description: row.description,
        overdue: !row.is_closed && row.due_at.is_some_and(|due| due < now),
        due_at: row.due_at,
        state: if row.is_closed {
            IssueState::Closed
        } else {
            IssueState::Open
        },
        closed_at: row.closed_at,
        open_issues: open,
        closed_issues: closed,
        progress_percent: u8::try_from(progress).unwrap_or(100),
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

async fn find_in_tx(
    uow: &mut UnitOfWork,
    repo: RepoId,
    milestone: &MilestoneRef,
) -> Result<Option<MilestoneRow>, Error> {
    Ok(match milestone {
        MilestoneRef::Id(id) => store::get(uow.tx(), repo, *id).await?,
        MilestoneRef::Title(title) => {
            store::get_by_lower_title(uow.tx(), repo, &title.trim().to_lowercase()).await?
        }
    })
}

/// The milestone as stored now, inside the command.
async fn reload(uow: &mut UnitOfWork, repo: RepoId, id: MilestoneId) -> Result<Milestone, Error> {
    let now = uow.now();
    let row = store::get(uow.tx(), repo, id).await?.ok_or(Error::Internal)?;
    Ok(milestone_from_row(row, now))
}

/// The repository `repo` checked for reading the issues unit, on the reader pool.
async fn authorize_read(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<RepoId, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Issues))
        .await?;
    Ok(granted.row().id)
}

// ---------------------------------------------------------------------------------------------------
// Managing milestones

/// Creates a milestone. Writers of the issues unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`] and
/// [`codes::NAME_TAKEN`] (the title is taken); `Invalid` on `title` (`required`, `too_long`, `invalid`)
/// and `description` (`too_long`, `invalid`).
pub async fn create_milestone(ctx: &Ctx, actor: &Actor, input: CreateMilestone) -> Result<Milestone, Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &input.repo).await?;
    let title = input.title.trim();
    let mut v = Validation::new();
    v.check("title", check_title(title));
    v.check("description", check_description(&input.description));
    v.finish()?;
    let repo = granted.row().id;
    let lower = title.to_lowercase();
    let now = uow.now();
    let id = match store::insert(
        uow.tx(),
        &NewMilestone {
            repository_id: repo,
            title,
            lower_title: &lower,
            description: &input.description,
            due_at: input.due_at,
            now,
        },
    )
    .await
    {
        Ok(id) => id,
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::NAME_TAKEN)),
        Err(error) => return Err(error.into()),
    };
    let milestone = reload(&mut uow, repo, id).await?;
    uow.commit().await?;
    Ok(milestone)
}

/// Changes the title, description or due date of a milestone. Writers of the issues unit.
///
/// Errors: as for [`create_milestone`]; `NotFound` also for a milestone that does not exist.
pub async fn update_milestone(ctx: &Ctx, actor: &Actor, input: UpdateMilestone) -> Result<Milestone, Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let current = find_in_tx(&mut uow, repo, &input.milestone)
        .await?
        .ok_or(Error::NotFound)?;
    let title = input.title.as_deref().map_or(current.title.as_str(), str::trim);
    let description = input.description.as_deref().unwrap_or(&current.description);
    let due_at = match (input.due_at, input.clear_due_at) {
        (Some(due), _) => Some(due),
        (None, true) => None,
        (None, false) => current.due_at,
    };
    let mut v = Validation::new();
    v.check("title", check_title(title));
    v.check("description", check_description(description));
    v.finish()?;
    if (title, description, due_at)
        == (
            current.title.as_str(),
            current.description.as_str(),
            current.due_at,
        )
    {
        return Ok(milestone_from_row(current, uow.now()));
    }
    let lower = title.to_lowercase();
    let now = uow.now();
    match store::update(
        uow.tx(),
        current.id,
        &MilestoneUpdate {
            title,
            lower_title: &lower,
            description,
            due_at,
            now,
        },
    )
    .await
    {
        Ok(()) => {}
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::NAME_TAKEN)),
        Err(error) => return Err(error.into()),
    }
    let milestone = reload(&mut uow, repo, current.id).await?;
    uow.commit().await?;
    Ok(milestone)
}

/// Closes a milestone; its issues stay in it. Closing a closed milestone changes nothing. Writers of the
/// issues unit.
///
/// Errors: `NotFound` (also a milestone that does not exist), `Unauthenticated`, `Forbidden`; `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`].
pub async fn close_milestone(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    milestone: MilestoneRef,
) -> Result<Milestone, Error> {
    set_closed(ctx, actor, repo, milestone, true).await
}

/// Reopens a closed milestone. Reopening an open milestone changes nothing. Writers of the issues unit.
///
/// Errors: as for [`close_milestone`].
pub async fn reopen_milestone(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    milestone: MilestoneRef,
) -> Result<Milestone, Error> {
    set_closed(ctx, actor, repo, milestone, false).await
}

async fn set_closed(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    milestone: MilestoneRef,
    closed: bool,
) -> Result<Milestone, Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &repo).await?;
    let repo = granted.row().id;
    let current = find_in_tx(&mut uow, repo, &milestone)
        .await?
        .ok_or(Error::NotFound)?;
    if current.is_closed == closed {
        return Ok(milestone_from_row(current, uow.now()));
    }
    let now = uow.now();
    store::set_closed(uow.tx(), current.id, closed, now).await?;
    let milestone = reload(&mut uow, repo, current.id).await?;
    uow.commit().await?;
    Ok(milestone)
}

/// Deletes a milestone; its issues lose it. Writers of the issues unit.
///
/// Errors: `NotFound` (also a milestone that does not exist), `Unauthenticated`, `Forbidden`; `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`].
pub async fn delete_milestone(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    milestone: MilestoneRef,
) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &repo).await?;
    let found = find_in_tx(&mut uow, granted.row().id, &milestone)
        .await?
        .ok_or(Error::NotFound)?;
    store::delete(uow.tx(), found.id).await?;
    uow.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Reading

/// The milestones of a repository ordered by creation, one page at a time, optionally only the open or
/// only the closed ones. Whoever may read the issues unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_milestones(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    state: Option<IssueState>,
    page: PageRequest,
) -> Result<Page<Milestone>, Error> {
    let after: Option<MilestoneId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(MILESTONES_LIST))
        .transpose()?;
    let repository_id = authorize_read(ctx, actor, &repo).await?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        &ListMilestones {
            repository_id,
            closed: state.map(|state| state == IssueState::Closed),
            after,
            limit: limit + 1,
        },
    )
    .await?;
    let now = ctx.now();
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(MILESTONES_LIST, &row.id),
        |row| milestone_from_row(row, now),
    ))
}

/// A milestone of a repository. Whoever may read the issues unit.
///
/// Errors: `NotFound` (also a milestone that does not exist), `Unauthenticated`, `Forbidden`.
pub async fn get_milestone(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    milestone: MilestoneRef,
) -> Result<Milestone, Error> {
    let repo = authorize_read(ctx, actor, &repo).await?;
    let found = match &milestone {
        MilestoneRef::Id(id) => store::get(ctx.store().reader(), repo, *id).await?,
        MilestoneRef::Title(title) => {
            store::get_by_lower_title(ctx.store().reader(), repo, &title.trim().to_lowercase()).await?
        }
    };
    found
        .map(|row| milestone_from_row(row, ctx.now()))
        .ok_or(Error::NotFound)
}

/// The milestone of an issue; `None` when it has none. Whoever may read the issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn issue_milestone(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Option<Milestone>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let found = store::of_issue(ctx.store().reader(), row.id).await?;
    Ok(found.map(|row| milestone_from_row(row, ctx.now())))
}

// ---------------------------------------------------------------------------------------------------
// Milestones on issues

/// Puts an issue into a milestone, or takes it out (`None`), and returns the milestone it is in now.
/// Writers of the issues unit. Moving from one milestone to another records `demilestoned` and
/// `milestoned`; the same milestone again changes nothing. A closed milestone may be set. Publishes
/// [`Event::IssueMilestoneChanged`].
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `milestone` (`unknown`: no such milestone in the repository).
pub async fn set_issue_milestone(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    milestone: Option<MilestoneRef>,
) -> Result<Option<Milestone>, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let target = match &milestone {
        Some(reference) => Some(
            find_in_tx(&mut uow, row.repository_id, reference)
                .await?
                .ok_or_else(|| Error::invalid("milestone", codes::UNKNOWN))?,
        ),
        None => None,
    };
    let before = store::id_of_issue(uow.tx(), row.id).await?;
    let after = target.as_ref().map(|target| target.id);
    if before != after {
        let now = uow.now();
        let by = actor.user_id();
        if let Some(before) = before
            && let Some(old) = store::get(uow.tx(), row.repository_id, before).await?
        {
            record(&mut uow, row.id, kinds::DEMILESTONED, by, &old, now).await?;
        }
        if let Some(new) = &target {
            record(&mut uow, row.id, kinds::MILESTONED, by, new, now).await?;
        }
        store::set_of_issue(uow.tx(), row.id, after).await?;
        issue_store::touch(uow.tx(), row.id, 0, now).await?;
        let change = IssueChange::new(row.repository_id, row.id, row.number);
        uow.publish(Event::IssueMilestoneChanged(IssueMilestoneChanged::new(
            change, before, after,
        )));
    }
    let now = uow.now();
    let current = store::of_issue(uow.tx(), row.id)
        .await?
        .map(|row| milestone_from_row(row, now));
    uow.commit().await?;
    Ok(current)
}

async fn record(
    uow: &mut UnitOfWork,
    issue: IssueId,
    kind: &str,
    actor: Option<UserId>,
    milestone: &MilestoneRow,
    now: Timestamp,
) -> Result<(), Error> {
    links::insert_ref_entry(
        uow.tx(),
        &NewRefEntry {
            issue_id: issue,
            kind,
            actor_id: actor,
            label_id: None,
            milestone_id: Some(milestone.id),
            subject_user_id: None,
            name: Some(&milestone.title),
            now,
        },
    )
    .await?;
    Ok(())
}
