//! Assignees (E10.6): the users an issue is assigned to (several),.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`add_assignee`], [`remove_assignee`] | assign or unassign a user (timeline entries `assigned`, `unassigned`) | writers of the unit |
//! | [`list_assignees`] | read | whoever may read the issue |
//!
//! **Who can be assigned** (decided, following Gitea's `CanBeAssigned`): an active user who has write
//! access to the unit of the issue by the level they hold (owner, administrators, collaborators with
//! write or admin role, organization owners, teams once E05.11 gives levels; a user who only reads a
//! public repository cannot). Anyone can be taken off again, also someone who lost their access since.
//! Assigning someone who is assigned, or removing someone who is not, changes nothing.
//!
//! Who may do what is decided in `policy.rs`.

use cove_store::ids::UserId;
use cove_store::issue_links::{self as links, NewRefEntry, PersonRow};
use cove_store::issues as issue_store;
use cove_store::users::{self as user_store, UserRow};
use serde::Deserialize;

use super::{IssueRef, IssueUser, kinds, load_issue, policy, read_issue};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, IssueAssigneeChange, IssueChange};
use crate::repos::access::{self, Db, Wanted};
use crate::uow::UnitOfWork;
use crate::users::{UserRef, UserState};

/// Input of [`add_assignee`] and [`remove_assignee`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AssigneeChange {
    /// The issue.
    pub issue: IssueRef,
    /// The user, by id or name.
    pub user: UserRef,
}

fn person(row: PersonRow) -> IssueUser {
    IssueUser {
        id: row.id,
        name: row.name,
        display_name: row.display_name,
    }
}

async fn load_user(uow: &mut UnitOfWork, user: &UserRef) -> Result<UserRow, Error> {
    let row = match user {
        UserRef::Id(id) => user_store::get(uow.tx(), *id).await?,
        UserRef::Name(name) => user_store::get_by_lower_name(uow.tx(), &name.to_ascii_lowercase()).await?,
    };
    row.ok_or_else(|| Error::invalid("user", codes::UNKNOWN))
}

async fn assignees_in_tx(
    uow: &mut UnitOfWork,
    issue: cove_store::ids::IssueId,
) -> Result<Vec<IssueUser>, Error> {
    Ok(links::assignees(uow.tx(), issue)
        .await?
        .into_iter()
        .map(person)
        .collect())
}

/// Assigns a user to an issue and returns the assignees now. Writers of the unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `user` (`unknown`, `disabled`, [`codes::NOT_ASSIGNABLE`]). Records `assigned` and
/// publishes [`Event::IssueAssigned`] unless the user was assigned already.
pub async fn add_assignee(ctx: &Ctx, actor: &Actor, input: AssigneeChange) -> Result<Vec<IssueUser>, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let user = load_user(&mut uow, &input.user).await?;
    if UserState::from_db(&user.state)? == UserState::Disabled {
        return Err(Error::invalid("user", codes::DISABLED));
    }
    if !access::user_may(
        Db::Tx(uow.tx()),
        granted.row(),
        user.id,
        user.is_admin,
        Wanted::write(kind.unit()),
    )
    .await?
    {
        return Err(Error::invalid("user", codes::NOT_ASSIGNABLE));
    }
    let now = uow.now();
    if links::assign(uow.tx(), row.id, user.id, now).await? {
        record(&mut uow, row.id, kinds::ASSIGNED, actor.user_id(), user.id).await?;
        issue_store::touch(uow.tx(), row.id, 0, now).await?;
        let change = IssueChange::new(row.repository_id, row.id, row.number);
        uow.publish(Event::IssueAssigned(IssueAssigneeChange::new(change, user.id)));
    }
    let assignees = assignees_in_tx(&mut uow, row.id).await?;
    uow.commit().await?;
    Ok(assignees)
}

/// Takes a user off an issue and returns the assignees now. Writers of the unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `user` (`unknown`). Records `unassigned` and publishes [`Event::IssueUnassigned`] when
/// the user was assigned.
pub async fn remove_assignee(
    ctx: &Ctx,
    actor: &Actor,
    input: AssigneeChange,
) -> Result<Vec<IssueUser>, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let user = load_user(&mut uow, &input.user).await?;
    if links::unassign(uow.tx(), row.id, user.id).await? {
        let now = uow.now();
        record(&mut uow, row.id, kinds::UNASSIGNED, actor.user_id(), user.id).await?;
        issue_store::touch(uow.tx(), row.id, 0, now).await?;
        let change = IssueChange::new(row.repository_id, row.id, row.number);
        uow.publish(Event::IssueUnassigned(IssueAssigneeChange::new(change, user.id)));
    }
    let assignees = assignees_in_tx(&mut uow, row.id).await?;
    uow.commit().await?;
    Ok(assignees)
}

/// The assignees of an issue ordered by name. Whoever may read the issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_assignees(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Vec<IssueUser>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let rows = links::assignees(ctx.store().reader(), row.id).await?;
    Ok(rows.into_iter().map(person).collect())
}

async fn record(
    uow: &mut UnitOfWork,
    issue: cove_store::ids::IssueId,
    kind: &str,
    actor: Option<UserId>,
    subject: UserId,
) -> Result<(), Error> {
    let now = uow.now();
    links::insert_ref_entry(
        uow.tx(),
        &NewRefEntry {
            issue_id: issue,
            kind,
            actor_id: actor,
            label_id: None,
            milestone_id: None,
            subject_user_id: Some(subject),
            name: None,
            now,
        },
    )
    .await?;
    Ok(())
}
