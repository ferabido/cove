//! Bulk actions (E10.19): change labels, milestone, assignees or state of several issues in one call.
//!
//! [`bulk_update_issues`] applies one [`BulkChange`] to up to [`MAX_BULK_ISSUES`] issues, in any
//! repositories. It adds no rules of its own: for every issue it calls the services of the single
//! changes ([`remove_issue_label`](super::remove_issue_label), [`add_issue_label`](super::add_issue_label),
//! [`remove_assignee`](super::remove_assignee), [`add_assignee`](super::add_assignee),
//! [`set_issue_milestone`](super::set_issue_milestone), [`close_issue`](super::close_issue),
//! [`reopen_issue`](super::reopen_issue)), each with its own permission check, validation, timeline
//! entries and events. So what is not allowed for one issue (a repository the actor only reads, an
//! archived one, a label the repository does not have, a blocked issue that cannot be closed) fails for
//! that issue only.
//!
//! # Result
//!
//! One [`BulkOutcome`] per issue, in the order given (duplicates dropped): applied, or the first failure
//! with the step it came at. The parts of one issue run in this order: labels off, labels on, assignees
//! off, assignees on, milestone, project off, project on, state. Parts that ran before a failure stay done (each is a change of its
//! own); repeating the call is safe because every part changes nothing when it already holds. An issue
//! the actor cannot see fails with `NotFound`, exactly as one that does not exist.
//!
//! # Limits
//!
//! At most [`MAX_BULK_ISSUES`] issues (`Invalid` on `issues`: [`codes::TOO_LONG`]), at least one issue
//! and one change (`Invalid` [`codes::REQUIRED`]).

use cove_store::ids::ProjectId;
use serde::Deserialize;

use super::{IssueRef, IssueState, LabelRef, MilestoneRef, StateReason};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::users::UserRef;

/// The most issues one call changes.
pub const MAX_BULK_ISSUES: usize = 100;

/// Input of [`bulk_update_issues`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct BulkChange {
    /// The issues, 1 to [`MAX_BULK_ISSUES`].
    pub issues: Vec<IssueRef>,
    /// Labels to put on every issue.
    #[serde(default)]
    pub add_labels: Vec<LabelRef>,
    /// Labels to take off every issue.
    #[serde(default)]
    pub remove_labels: Vec<LabelRef>,
    /// Users to assign.
    #[serde(default)]
    pub add_assignees: Vec<UserRef>,
    /// Users to take off.
    #[serde(default)]
    pub remove_assignees: Vec<UserRef>,
    /// Put every issue into this milestone.
    #[serde(default)]
    pub milestone: Option<MilestoneRef>,
    /// Take every issue out of its milestone (ignored when `milestone` is given).
    #[serde(default)]
    pub clear_milestone: bool,
    /// Put every issue on the board of this project, in its default column (E21.4).
    #[serde(default)]
    pub add_to_project: Option<ProjectId>,
    /// Take every issue off the board of this project.
    #[serde(default)]
    pub remove_from_project: Option<ProjectId>,
    /// Close or reopen every issue.
    #[serde(default)]
    pub state: Option<IssueState>,
    /// Why issues are closed; only with `state` closed. The default is completed.
    #[serde(default)]
    pub state_reason: Option<StateReason>,
}

/// Why one issue was not changed completely.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BulkFailure {
    /// The part that failed: `remove_labels`, `add_labels`, `remove_assignees`, `add_assignees`,
    /// `milestone`, `remove_from_project`, `add_to_project` or `state`; `issue` when the issue itself could not be used.
    pub step: &'static str,
    /// The error of that part.
    pub error: Error,
}

/// What happened to one issue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BulkOutcome {
    /// The issue as given.
    pub issue: IssueRef,
    /// `None`: everything applied.
    pub failure: Option<BulkFailure>,
}

/// The result of [`bulk_update_issues`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BulkResult {
    /// One outcome per issue, in the order given.
    pub outcomes: Vec<BulkOutcome>,
}

impl BulkResult {
    /// How many issues were changed completely.
    pub fn applied(&self) -> usize {
        self.outcomes.iter().filter(|o| o.failure.is_none()).count()
    }

    /// How many issues failed in some part.
    pub fn failed(&self) -> usize {
        self.outcomes.len() - self.applied()
    }
}

fn validate(change: &BulkChange) -> Result<(), Error> {
    if change.issues.is_empty() {
        return Err(Error::invalid("issues", codes::REQUIRED));
    }
    if change.issues.len() > MAX_BULK_ISSUES {
        return Err(Error::invalid("issues", codes::TOO_LONG));
    }
    if change.state_reason.is_some() && change.state != Some(IssueState::Closed) {
        return Err(Error::invalid("state_reason", codes::INVALID));
    }
    let nothing = change.add_labels.is_empty()
        && change.remove_labels.is_empty()
        && change.add_assignees.is_empty()
        && change.remove_assignees.is_empty()
        && change.milestone.is_none()
        && !change.clear_milestone
        && change.add_to_project.is_none()
        && change.remove_from_project.is_none()
        && change.state.is_none();
    if nothing {
        return Err(Error::invalid("changes", codes::REQUIRED));
    }
    Ok(())
}

/// Applies the change to one issue; the first failing part ends it.
async fn apply(ctx: &Ctx, actor: &Actor, issue: &IssueRef, change: &BulkChange) -> Result<(), BulkFailure> {
    let step = |step: &'static str| move |error: Error| BulkFailure { step, error };
    for label in &change.remove_labels {
        super::remove_issue_label(ctx, actor, issue.clone(), label.clone())
            .await
            .map_err(step("remove_labels"))?;
    }
    for label in &change.add_labels {
        super::add_issue_label(ctx, actor, issue.clone(), label.clone())
            .await
            .map_err(step("add_labels"))?;
    }
    for user in &change.remove_assignees {
        let input = super::AssigneeChange {
            issue: issue.clone(),
            user: user.clone(),
        };
        super::remove_assignee(ctx, actor, input)
            .await
            .map_err(step("remove_assignees"))?;
    }
    for user in &change.add_assignees {
        let input = super::AssigneeChange {
            issue: issue.clone(),
            user: user.clone(),
        };
        super::add_assignee(ctx, actor, input)
            .await
            .map_err(step("add_assignees"))?;
    }
    if let Some(milestone) = &change.milestone {
        super::set_issue_milestone(ctx, actor, issue.clone(), Some(milestone.clone()))
            .await
            .map_err(step("milestone"))?;
    } else if change.clear_milestone {
        super::set_issue_milestone(ctx, actor, issue.clone(), None)
            .await
            .map_err(step("milestone"))?;
    }
    if let Some(project) = change.remove_from_project {
        match crate::projects::remove_card(
            ctx,
            actor,
            project,
            crate::projects::CardRef::Issue(issue.clone()),
        )
        .await
        {
            // Not on the board: nothing to take off.
            Ok(()) | Err(Error::NotFound) => {}
            Err(error) => return Err(step("remove_from_project")(error)),
        }
    }
    if let Some(project) = change.add_to_project {
        let input = crate::projects::AddCard {
            project,
            issue: issue.clone(),
            column: None,
            slot: crate::projects::Slot::Bottom,
        };
        crate::projects::add_card(ctx, actor, input)
            .await
            .map_err(step("add_to_project"))?;
    }
    match change.state {
        Some(IssueState::Closed) => {
            let reason = change.state_reason.unwrap_or_default();
            super::close_issue(ctx, actor, issue.clone(), reason)
                .await
                .map_err(step("state"))?;
        }
        Some(IssueState::Open) => {
            super::reopen_issue(ctx, actor, issue.clone())
                .await
                .map_err(step("state"))?;
        }
        None => {}
    }
    Ok(())
}

/// Applies one change to several issues. Every part is checked for every issue by the service of the
/// single change; failures are reported per issue and the rest applies.
///
/// Errors (of the call as a whole): `Invalid` on `issues` (`required`, `too_long`), `changes`
/// (`required`) or `state_reason`.
pub async fn bulk_update_issues(ctx: &Ctx, actor: &Actor, change: BulkChange) -> Result<BulkResult, Error> {
    validate(&change)?;
    let mut seen: Vec<IssueRef> = Vec::with_capacity(change.issues.len());
    let mut outcomes = Vec::with_capacity(change.issues.len());
    for issue in &change.issues {
        if seen.contains(issue) {
            continue;
        }
        seen.push(issue.clone());
        let failure = apply(ctx, actor, issue, &change).await.err();
        outcomes.push(BulkOutcome {
            issue: issue.clone(),
            failure,
        });
    }
    Ok(BulkResult { outcomes })
}
