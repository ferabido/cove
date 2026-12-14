//! Dependencies between issues (E10.17): an issue **blocks** another, which is **blocked by** it. The
//! two may be in different repositories.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`add_dependency`], [`remove_dependency`] | link or unlink two issues | writers of the unit of the issue named in the input; adding also needs write access to the other issue |
//! | [`list_dependencies`] | what blocks an issue and what it blocks | whoever may read the issue |
//!
//! # Rules
//!
//! - **Visibility.** The other issue must be readable by the actor (`NotFound` otherwise, as for any
//!   issue). A list shows only the related issues the actor may read; the others are **counted but not
//!   shown** ([`Dependencies::hidden_blocked_by`], [`Dependencies::hidden_blocks`]), and they count for
//!   the closing rule below.
//! - **Cycles.** An issue cannot block itself, nor an issue that (directly or through others) blocks it:
//!   `Invalid` on `other` with [`codes::DEPENDENCY_CYCLE`]; a self link is [`codes::INVALID`].
//! - **Limit.** At most [`MAX_DEPENDENCIES`] blockers and as many blocked issues per issue
//!   ([`codes::TOO_MANY_DEPENDENCIES`]), so a list is bounded and needs no cursor.
//! - **Closing.** When the repository setting `block_close_with_open_blockers` is on (the default,
//!   Gitea's behaviour), [`close_issue`](super::close_issue) answers `Conflict`
//!   [`codes::HAS_OPEN_BLOCKERS`] while a blocker is open, also one the actor cannot see. Reopening and
//!   the other changes are not affected.
//! - Adding a dependency that exists, or removing one that does not, changes nothing.
//!
//! The behaviour follows Gitea's issue dependencies (no code ported).

use std::collections::BTreeMap;

use cove_store::ids::RepoId;
use cove_store::issue_deps::{self as store, DependencyRow};
use cove_store::issues as issue_store;
use serde::{Deserialize, Serialize};

use super::{IssueKind, IssueRef, IssueState, load_issue, policy, read_issue};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, IssueChange, IssueDependencyChange};
use crate::repos::RepoRef;
use crate::repos::access::{Db, Resolver, Wanted};
use crate::uow::UnitOfWork;

/// The most blockers one issue has, and the most issues one issue blocks.
pub const MAX_DEPENDENCIES: u32 = 100;

/// Which way a dependency reads from the issue named in the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// The issue blocks `other`.
    Blocks,
    /// The issue is blocked by `other`.
    BlockedBy,
}

/// Input of [`add_dependency`] and [`remove_dependency`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DependencyChange {
    /// The issue.
    pub issue: IssueRef,
    /// How `issue` relates to `other`.
    pub relation: Relation,
    /// The other issue, possibly in another repository.
    pub other: IssueRef,
}

/// An issue on one side of a dependency.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DependencyIssue {
    /// The id.
    pub id: cove_store::ids::IssueId,
    /// The owner of its repository.
    pub owner: String,
    /// Its repository.
    pub repository: String,
    /// Its number.
    pub number: i64,
    /// Issue or pull request.
    pub kind: IssueKind,
    /// Its title (user content).
    pub title: String,
    /// Open or closed.
    pub state: IssueState,
}

/// The dependencies of an issue as the actor may see them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Dependencies {
    /// The issues that block it and the actor may read.
    pub blocked_by: Vec<DependencyIssue>,
    /// The issues it blocks and the actor may read.
    pub blocks: Vec<DependencyIssue>,
    /// How many blockers the actor may not read.
    pub hidden_blocked_by: u64,
    /// How many blocked issues the actor may not read.
    pub hidden_blocks: u64,
    /// How many of all blockers (also the hidden ones) are open.
    pub open_blockers: u64,
}

/// Whether the actor may read the issues of `row`'s repository and kind; remembered per repository.
async fn readable(
    ctx: &Ctx,
    resolver: &mut Resolver<'_>,
    cache: &mut BTreeMap<(RepoId, bool), bool>,
    row: &DependencyRow,
) -> Result<bool, Error> {
    let kind = IssueKind::from_db(&row.kind)?;
    let key = (row.repository_id, kind == IssueKind::PullRequest);
    if let Some(known) = cache.get(&key) {
        return Ok(*known);
    }
    let repo = resolver
        .load(Db::Reader(ctx.store()), &RepoRef::Id(row.repository_id))
        .await?;
    let ok = match resolver
        .authorize(Db::Reader(ctx.store()), repo, Wanted::read(kind.unit()))
        .await
    {
        Ok(_) => true,
        Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => false,
        Err(other) => return Err(other),
    };
    cache.insert(key, ok);
    Ok(ok)
}

fn shown(row: DependencyRow) -> Result<DependencyIssue, Error> {
    Ok(DependencyIssue {
        id: row.id,
        owner: row.owner_name,
        repository: row.repository_name,
        number: row.number,
        kind: IssueKind::from_db(&row.kind)?,
        title: row.title,
        state: if row.is_closed {
            IssueState::Closed
        } else {
            IssueState::Open
        },
    })
}

async fn filter_visible(
    ctx: &Ctx,
    resolver: &mut Resolver<'_>,
    rows: Vec<DependencyRow>,
) -> Result<(Vec<DependencyIssue>, u64), Error> {
    let mut cache = BTreeMap::new();
    let mut visible = Vec::new();
    let mut hidden = 0;
    for row in rows {
        if readable(ctx, resolver, &mut cache, &row).await? {
            visible.push(shown(row)?);
        } else {
            hidden += 1;
        }
    }
    Ok((visible, hidden))
}

/// What blocks an issue and what it blocks. Whoever may read the issue; related issues the actor may
/// not read are counted, not shown.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_dependencies(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Dependencies, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let reader = ctx.store().reader();
    let blockers = store::blockers_of(reader, row.id, MAX_DEPENDENCIES).await?;
    let blocked = store::blocked_by(reader, row.id, MAX_DEPENDENCIES).await?;
    let open_blockers = if blockers.is_empty() {
        0
    } else {
        store::open_blockers(reader, row.id).await?
    };
    let (blocked_by, hidden_blocked_by) = filter_visible(ctx, &mut resolver, blockers).await?;
    let (blocks, hidden_blocks) = filter_visible(ctx, &mut resolver, blocked).await?;
    Ok(Dependencies {
        blocked_by,
        blocks,
        hidden_blocked_by,
        hidden_blocks,
        open_blockers: u64::try_from(open_blockers).unwrap_or(0),
    })
}

/// Makes one issue block another and returns the dependencies of `issue` now.
///
/// Errors: `NotFound` (either issue), `Unauthenticated`, `Forbidden` (a writer is needed on both
/// issues); `Conflict` [`codes::REPOSITORY_ARCHIVED`]; `Invalid` on `other`
/// ([`codes::INVALID`]: the issue itself, [`codes::DEPENDENCY_CYCLE`], [`codes::TOO_MANY_DEPENDENCIES`]).
/// Publishes [`Event::IssueDependencyAdded`] unless the link existed.
pub async fn add_dependency(
    ctx: &Ctx,
    actor: &Actor,
    input: DependencyChange,
) -> Result<Dependencies, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let (other_granted, other, other_kind) = load_issue(&mut uow, &mut resolver, &input.other).await?;
    policy::organize(actor, &other_granted, other_kind.unit())?;
    if other.id == row.id {
        return Err(Error::invalid("other", codes::INVALID));
    }
    let (blocked, blocker) = match input.relation {
        Relation::BlockedBy => (&row, &other),
        Relation::Blocks => (&other, &row),
    };
    if !store::exists(uow.tx(), blocked.id, blocker.id).await? {
        if store::would_cycle(uow.tx(), blocked.id, blocker.id).await? {
            return Err(Error::invalid("other", codes::DEPENDENCY_CYCLE));
        }
        let max = i64::from(MAX_DEPENDENCIES);
        if store::count(uow.tx(), blocked.id, true).await? >= max
            || store::count(uow.tx(), blocker.id, false).await? >= max
        {
            return Err(Error::invalid("other", codes::TOO_MANY_DEPENDENCIES));
        }
        let now = uow.now();
        if store::insert(uow.tx(), blocked.id, blocker.id, actor.user_id(), now).await? {
            issue_store::touch(uow.tx(), blocked.id, 0, now).await?;
            issue_store::touch(uow.tx(), blocker.id, 0, now).await?;
            publish(&mut uow, blocked, blocker, true);
        }
    }
    let issue = input.issue;
    uow.commit().await?;
    list_dependencies(ctx, actor, issue).await
}

/// Removes a dependency and returns the dependencies of `issue` now. Writers of the unit of `issue`;
/// the other issue must be readable.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `other` when it is the issue itself. Publishes [`Event::IssueDependencyRemoved`] when
/// the link existed.
pub async fn remove_dependency(
    ctx: &Ctx,
    actor: &Actor,
    input: DependencyChange,
) -> Result<Dependencies, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let (_other_granted, other, _other_kind) = load_issue(&mut uow, &mut resolver, &input.other).await?;
    if other.id == row.id {
        return Err(Error::invalid("other", codes::INVALID));
    }
    let (blocked, blocker) = match input.relation {
        Relation::BlockedBy => (&row, &other),
        Relation::Blocks => (&other, &row),
    };
    if store::delete(uow.tx(), blocked.id, blocker.id).await? {
        let now = uow.now();
        issue_store::touch(uow.tx(), blocked.id, 0, now).await?;
        issue_store::touch(uow.tx(), blocker.id, 0, now).await?;
        publish(&mut uow, blocked, blocker, false);
    }
    let issue = input.issue;
    uow.commit().await?;
    list_dependencies(ctx, actor, issue).await
}

fn publish(
    uow: &mut UnitOfWork,
    blocked: &issue_store::IssueRow,
    blocker: &issue_store::IssueRow,
    added: bool,
) {
    let change = IssueDependencyChange::new(
        IssueChange::new(blocked.repository_id, blocked.id, blocked.number),
        blocker.id,
    );
    uow.publish(if added {
        Event::IssueDependencyAdded(change)
    } else {
        Event::IssueDependencyRemoved(change)
    });
}

/// The closing rule: an error when `issue` may not be closed because of open blockers (inside the
/// closing command).
pub(super) async fn ensure_closable(
    uow: &mut UnitOfWork,
    issue: &issue_store::IssueRow,
) -> Result<(), Error> {
    let settings = store::settings(uow.tx(), issue.repository_id).await?;
    if settings.block_close_with_open_blockers && store::open_blockers(uow.tx(), issue.id).await? > 0 {
        return Err(Error::conflict(codes::HAS_OPEN_BLOCKERS));
    }
    Ok(())
}
