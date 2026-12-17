//! The `surface` toolset (E09.16): what the remaining Gitea operations of a repository need besides the
//! other toolsets: deleting an issue, who can be assigned, the time tracked in a repository and taking a
//! review dismissal back. The rules are in the services; the tools translate.

use cove_core::issues::{self, IssueRef, ListRepositoryTime};
use cove_core::pulls::{self, UndismissReview};
use cove_core::repos::{self, Candidacy, RepoRef};
use cove_core::{Access, ReviewId, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::issues::IssueDeleted;
use crate::tools::reviews::{ReviewView, review_view};
use crate::tools::shared::{RepositoryArg, check_confirm};
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];

/// `delete_issue`.
pub const DELETE_ISSUE: ToolSpec = ToolSpec {
    name: "delete_issue",
    title: "Delete an issue",
    description: "Delete an issue or pull request record for good, with its comments, time and references: only admins of the repository may. Closing is the usual way; this is for spam and leaked secrets. Give confirm with the issue's number as text. Nothing restores it.",
    toolset: "surface",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_assignable_users`.
pub const LIST_ASSIGNABLE_USERS: ToolSpec = ToolSpec {
    name: "list_assignable_users",
    title: "List who can be assigned or asked to review",
    description: "List the users who can be assigned to the issues of a repository (they may write issues), or with purpose review those who can be asked to review a pull request (they may read pull requests), oldest account first, one page at a time.",
    toolset: "surface",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_repository_time`.
pub const LIST_REPOSITORY_TIME: ToolSpec = ToolSpec {
    name: "list_repository_time",
    title: "List the time tracked in a repository",
    description: "List the time entries of all issues of a repository, newest first, one page at a time. Admins of the repository see everyone's time (user narrows it); others see their own. Fails when time tracking is off.",
    toolset: "surface",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `undismiss_review`.
pub const UNDISMISS_REVIEW: ToolSpec = ToolSpec {
    name: "undismiss_review",
    title: "Take the dismissal of a review back",
    description: "Make a dismissed review of a pull request count again: writers of the pull requests may. Fails when the review is not dismissed.",
    toolset: "surface",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(DELETE_ISSUE, delete_issue)
        .add(LIST_ASSIGNABLE_USERS, list_assignable_users)
        .add(LIST_REPOSITORY_TIME, list_repository_time)
        .add(UNDISMISS_REVIEW, undismiss_review);
}

/// Input of `delete_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteIssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The issue's number as text, to confirm which issue goes. A wrong value changes nothing.
    pub confirm: String,
}

/// What the people list is for.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PurposeArg {
    #[default]
    Assign,
    Review,
}

/// Input of `list_assignable_users`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListAssignableInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// `assign` (the default) or `review`.
    #[serde(default)]
    pub purpose: PurposeArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most users on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A user who can be assigned.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AssignableUser {
    /// The user's id.
    pub id: i64,
    /// The user's name.
    pub name: String,
    /// The display name (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
}

impl ToolOutput for AssignableUser {}

/// Input of `list_repository_time`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListRepositoryTimeInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Only this user's time (admins of the repository only; others see their own anyway).
    #[serde(default)]
    pub user: Option<UserArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most entries on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// One time entry.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TimeEntryView {
    /// The entry's id.
    pub id: i64,
    /// The number of the issue.
    pub issue_number: i64,
    /// Who spent it; absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The seconds.
    pub seconds: i64,
    /// When it was entered (RFC 3339, UTC).
    pub created_at: String,
}

impl ToolOutput for TimeEntryView {}

/// Input of `undismiss_review`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndismissInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// The review's id.
    pub review: i64,
}

async fn delete_issue(call: ToolCall, input: DeleteIssueInput) -> Result<IssueDeleted, ToolError> {
    check_confirm(&input.confirm, &input.number.to_string())?;
    issues::delete_issue(
        call.ctx(),
        call.actor(),
        IssueRef::new(RepoRef::from(input.repository), input.number),
    )
    .await?;
    Ok(IssueDeleted {
        message: format!("Issue #{} is deleted. Nothing restores it.", input.number),
    })
}

async fn list_assignable_users(
    call: ToolCall,
    input: ListAssignableInput,
) -> Result<Listing<AssignableUser>, ToolError> {
    let repo = RepoRef::from(input.repository);
    let candidacy = match input.purpose {
        PurposeArg::Assign => Candidacy::Assignee,
        PurposeArg::Review => Candidacy::Reviewer,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| repos::list_candidates(call.ctx(), call.actor(), repo.clone(), candidacy, page),
        |user| AssignableUser {
            id: user.id.get(),
            display_name: Untrusted::non_empty(&user.display_name),
            name: user.name,
        },
    )
    .await
}

async fn list_repository_time(
    call: ToolCall,
    input: ListRepositoryTimeInput,
) -> Result<Listing<TimeEntryView>, ToolError> {
    let query = ListRepositoryTime {
        repo: RepoRef::from(input.repository),
        user: input.user.map(Into::into),
        strict: false,
        since: None,
        before: None,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| issues::list_repository_time(call.ctx(), call.actor(), query.clone(), page),
        |item| TimeEntryView {
            id: item.entry.id.get(),
            issue_number: item.number,
            user: item.entry.user.map(|u| u.name),
            seconds: item.entry.seconds,
            created_at: item.entry.created_at.to_string(),
        },
    )
    .await
}

async fn undismiss_review(call: ToolCall, input: UndismissInput) -> Result<ReviewView, ToolError> {
    let review = pulls::undismiss_review(
        call.ctx(),
        call.actor(),
        UndismissReview {
            pull: IssueRef::new(RepoRef::from(input.repository), input.number),
            review: ReviewId::new(input.review),
        },
    )
    .await?;
    Ok(review_view(review))
}
