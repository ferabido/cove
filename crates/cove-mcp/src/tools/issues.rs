//! The `issues` toolset (E10.9): issues, their comments, labels and milestones. The rules (who may, what
//! is valid, which users can be assigned) are in `cove_core::issues`; the tools translate and combine
//! the steps a person takes in one go (`create_issue` with labels, assignees and milestone; `update_issue`
//! with state, labels, assignees and milestone).
//!
//! User-written texts (titles, bodies, comments, descriptions) are [`Untrusted`]. Label names are short
//! identifiers the model passes back as arguments, so they are plain strings.

use cove_core::issues::{
    self, AssigneeChange, CreateComment, CreateIssue, CreateLabel, CreateMilestone, EditComment, Issue,
    IssueQuery, IssueRef, IssueSort, IssueState, IssueUser, Label, LabelRef, Milestone, MilestoneRef,
    StateFilter, StateReason, TimelineEntry, TimelineEvent, UpdateIssue, UpdateLabel, UpdateMilestone,
};
use cove_core::repos::{self, RepoRef};
use cove_core::{Access, CommentId, PageRequest, Scope, ScopeCategory, Timestamp, codes, idempotency};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];

/// The most bytes of an issue body in a result (`total_bytes` tells the whole size).
const BODY_BYTES: usize = 6_000;
/// The most bytes of a comment, a description or a title change in a result.
const TEXT_BYTES: usize = 1_000;
/// The most labels and participants listed with one issue.
const BRIEF_MAX: usize = 30;

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "issues",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    LIST_ISSUES,
    "list_issues",
    "List issues",
    "List issues of one repository, or of every repository you may read, newest change first, one page at a time. Filter by state (open by default), author, labels (all must match), milestone or no_milestone, assignee or no_assignee, project (an id) or no_project, mentioned user, due_before, due_after, overdue (open and past due) or no_due_date, word-prefix text search over titles, bodies and comments, and times. Use get_issue for one issue with its timeline.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    GET_ISSUE,
    "get_issue",
    "Get an issue",
    "Get one issue by repository and number: state, labels, assignees, milestone, participants and the first page of its timeline (comments and changes, oldest first; pass next_cursor of the timeline as timeline_cursor for more). Long texts are cut; total_bytes gives the whole size.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    CREATE_ISSUE,
    "create_issue",
    "Create an issue",
    "Open an issue in a repository, optionally with labels, assignees and a milestone in the same call (all must exist; assignees need write access). Returns the issue with its number. Pass idempotency_key to make a retry safe: a repeat returns the first issue and applies the labels, assignees and milestone again.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    UPDATE_ISSUE,
    "update_issue",
    "Update an issue",
    "Change an issue: title, body, state (closed with a reason, or open again), labels to add or remove, assignees to add or remove, and the milestone (or clear_milestone). Only the given fields change. The parts run in that order; when one fails the earlier ones stay done, and repeating the call is safe. Returns the issue.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    COMMENT_ON_ISSUE,
    "comment_on_issue",
    "Comment on an issue",
    "Add a comment to an issue. @name mentions notify nobody yet but make the issue show up in mentioned filters. Returns the comment with its id (for update_comment and delete_comment).",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    UPDATE_COMMENT,
    "update_comment",
    "Update a comment",
    "Replace the text of a comment of an issue: its author or a writer may. The earlier text is kept as a version. Returns the comment.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    DELETE_COMMENT,
    "delete_comment",
    "Delete a comment",
    "Delete a comment of an issue for good: its author or a writer may. Give confirm with the comment's id as text. Nothing restores it.",
    Effect::Destructive { idempotent: false },
    WRITE_SCOPES
);
spec!(
    LIST_LABELS,
    "list_labels",
    "List labels",
    "List the labels available in a repository, ordered by name: its own and those of the organization that owns it (origin tells which; a name can exist in both), with the number of open and closed issues of this repository that carry each, one page at a time.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    CREATE_LABEL,
    "create_label",
    "Create a label",
    "Create a label in a repository: a name of at most 50 characters, a colour as #rrggbb, an optional description. A name like scope/item can be exclusive: an issue then carries one label of that scope. Fails when the name is taken.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    UPDATE_LABEL,
    "update_label",
    "Update a label",
    "Change the name, colour, description or exclusivity of a label, given by name or id. Only the given fields change. Issues keep the label. Returns the label.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    DELETE_LABEL,
    "delete_label",
    "Delete a label",
    "Delete a label and take it off every issue. Give confirm with the label's name. Nothing restores it; create_label makes a new one.",
    Effect::Destructive { idempotent: false },
    WRITE_SCOPES
);
spec!(
    LIST_MILESTONES,
    "list_milestones",
    "List milestones",
    "List the milestones of a repository in the order they were created, optionally only open or closed ones, with progress and due date, one page at a time.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    CREATE_MILESTONE,
    "create_milestone",
    "Create a milestone",
    "Create a milestone in a repository with a title, an optional description and an optional due date (RFC 3339). Fails when the title is taken.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    UPDATE_MILESTONE,
    "update_milestone",
    "Update a milestone",
    "Change the title, description or due date (or clear_due_at) of a milestone, given by title or id, and close or reopen it with state. Its issues stay in it. Returns the milestone.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    DELETE_MILESTONE,
    "delete_milestone",
    "Delete a milestone",
    "Delete a milestone; its issues lose it but stay open or closed as they were. Give confirm with the milestone's title. Nothing restores it.",
    Effect::Destructive { idempotent: false },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_ISSUES, list_issues)
        .add(GET_ISSUE, get_issue)
        .add(CREATE_ISSUE, create_issue)
        .add(UPDATE_ISSUE, update_issue)
        .add(COMMENT_ON_ISSUE, comment_on_issue)
        .add(UPDATE_COMMENT, edit_comment)
        .add(DELETE_COMMENT, delete_comment)
        .add(LIST_LABELS, list_labels)
        .add(CREATE_LABEL, create_label)
        .add(UPDATE_LABEL, update_label)
        .add(DELETE_LABEL, delete_label)
        .add(LIST_MILESTONES, list_milestones)
        .add(CREATE_MILESTONE, create_milestone)
        .add(UPDATE_MILESTONE, update_milestone)
        .add(DELETE_MILESTONE, delete_milestone);
}

// ---------------------------------------------------------------------------------------------------
// Argument types

/// Open or closed.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateArg {
    Open,
    Closed,
}

impl From<IssueState> for StateArg {
    fn from(state: IssueState) -> StateArg {
        match state {
            IssueState::Open => StateArg::Open,
            IssueState::Closed => StateArg::Closed,
        }
    }
}

impl From<StateArg> for IssueState {
    fn from(state: StateArg) -> IssueState {
        match state {
            StateArg::Open => IssueState::Open,
            StateArg::Closed => IssueState::Closed,
        }
    }
}

/// Why an issue was closed.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasonArg {
    Completed,
    NotPlanned,
    Duplicate,
}

impl From<ReasonArg> for StateReason {
    fn from(reason: ReasonArg) -> StateReason {
        match reason {
            ReasonArg::Completed => StateReason::Completed,
            ReasonArg::NotPlanned => StateReason::NotPlanned,
            ReasonArg::Duplicate => StateReason::Duplicate,
        }
    }
}

impl From<StateReason> for ReasonArg {
    fn from(reason: StateReason) -> ReasonArg {
        match reason {
            StateReason::Completed => ReasonArg::Completed,
            StateReason::NotPlanned => ReasonArg::NotPlanned,
            StateReason::Duplicate => ReasonArg::Duplicate,
        }
    }
}

/// The state filter of `list_issues`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateFilterArg {
    Open,
    Closed,
    All,
}

/// The sort key of `list_issues`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SortArg {
    Created,
    Updated,
    Comments,
}

/// The direction of a sort.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrderArg {
    Asc,
    Desc,
}

/// A label by name or id.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum LabelArg {
    /// The numeric id of a repository label.
    Id(i64),
    /// The name (case does not matter): the repository's label, else the organization's.
    Name(String),
    /// An organization label by its id, `{"organization_label": 3}`.
    Organization {
        /// The id of the organization label.
        organization_label: i64,
    },
}

impl From<LabelArg> for LabelRef {
    fn from(label: LabelArg) -> LabelRef {
        match label {
            LabelArg::Id(id) => LabelRef::Id(cove_core::Id::new(id)),
            LabelArg::Name(name) => LabelRef::Name(name),
            LabelArg::Organization { organization_label } => LabelRef::Organization {
                organization_label: cove_core::Id::new(organization_label),
            },
        }
    }
}

/// A milestone by title or id.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum MilestoneArg {
    /// The numeric id.
    Id(i64),
    /// The title (case does not matter).
    Title(String),
}

impl From<MilestoneArg> for MilestoneRef {
    fn from(milestone: MilestoneArg) -> MilestoneRef {
        match milestone {
            MilestoneArg::Id(id) => MilestoneRef::Id(cove_core::Id::new(id)),
            MilestoneArg::Title(title) => MilestoneRef::Title(title),
        }
    }
}

fn timestamp(field: &'static str, text: Option<String>) -> Result<Option<Timestamp>, ToolError> {
    text.map(|text| {
        text.parse::<Timestamp>()
            .map_err(|_| ToolError::invalid(field, codes::INVALID))
    })
    .transpose()
}

fn issue_ref(repository: RepositoryArg, number: i64) -> IssueRef {
    IssueRef::new(RepoRef::from(repository), number)
}

// ---------------------------------------------------------------------------------------------------
// Output types

/// A label on an issue.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LabelBrief {
    /// The label's id (in the number space of its origin).
    pub id: i64,
    /// Where it is defined: `repository` or `organization`.
    pub origin: &'static str,
    /// The name.
    pub name: String,
    /// The colour, `#rrggbb`.
    pub color: String,
}

/// The milestone of an issue.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MilestoneBrief {
    /// The milestone's id.
    pub id: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// `open` or `closed`.
    pub state: StateArg,
}

/// A project an issue is on, with its column there.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProjectBrief {
    /// The project's id (for the tools of the projects toolset).
    pub id: i64,
    /// The project's title (user content).
    pub title: Untrusted,
    /// `repository`, `organization` or `user`.
    pub scope: &'static str,
    /// `open` or `closed`.
    pub state: StateArg,
    /// The id of the column the issue is in.
    pub column_id: i64,
    /// The title of that column (user content).
    pub column: Untrusted,
}

/// An issue with what hangs on it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueDetail {
    /// The issue's id.
    pub id: i64,
    /// The repository's id.
    pub repository_id: i64,
    /// `owner/name` of the repository.
    pub repository: String,
    /// The number in the repository.
    pub number: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// The body (user content), cut when long.
    pub body: Untrusted,
    /// `open` or `closed`.
    pub state: StateArg,
    /// While closed: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<ReasonArg>,
    /// While closed: when (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    /// The author's user name; absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The number of comments.
    pub comment_count: u64,
    /// The labels on the issue (the first 30).
    pub labels: Vec<LabelBrief>,
    /// The user names of the assignees.
    pub assignees: Vec<String>,
    /// The milestone, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<MilestoneBrief>,
    /// The projects whose board the issue is on, with its column (up to 30); absent when none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ProjectBrief>,
    /// The position among the pinned issues (1 to 3); absent when not pinned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_position: Option<u32>,
    /// Locked: only collaborators may comment or react.
    pub locked: bool,
    /// Why it is locked: `off_topic`, `too_heated`, `resolved` or `spam`; absent when none given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
    /// The due date (RFC 3339, UTC); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_at: Option<String>,
    /// Open and past its due date.
    pub overdue: bool,
    /// When it was opened (RFC 3339, UTC).
    pub created_at: String,
    /// The last change of the issue or its timeline (RFC 3339, UTC).
    pub updated_at: String,
}

impl ToolOutput for IssueDetail {}

/// An entry of an issue's timeline.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TimelineItem {
    /// The entry's id; for a comment the comment's id.
    pub id: i64,
    /// `comment`, `closed`, `reopened`, `title_changed`, `label_added`, `label_removed`, `milestoned`,
    /// `demilestoned`, `assigned`, `unassigned`, `referenced`, `pinned`, `unpinned`, `locked`, `unlocked`,
    /// `due_changed`, `project_added`, `project_moved`, `project_removed` or `other`.
    pub kind: String,
    /// Who did it (user name); absent for the server or a deleted account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// When (RFC 3339, UTC).
    pub created_at: String,
    /// A comment's text (user content), cut when long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Untrusted>,
    /// A comment's last edit (RFC 3339, UTC), when edited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    /// `closed`: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ReasonArg>,
    /// `title_changed`: the title before (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Untrusted>,
    /// `title_changed`: the title after (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<Untrusted>,
    /// `label_added`, `label_removed`: the label's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `milestoned`, `demilestoned`: the milestone's title (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<Untrusted>,
    /// `assigned`, `unassigned`: the user name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// `referenced`: the issue or pull request that mentions this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub referenced_by: Option<ReferenceBrief>,
    /// `commit_referenced`: the pushed commit that mentions this issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitBrief>,
    /// `locked`: why (`off_topic`, `too_heated`, `resolved`, `spam`); absent when none given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
    /// `due_changed`: the due date before (RFC 3339, UTC); absent when there was none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_from: Option<String>,
    /// `due_changed`: the due date after (RFC 3339, UTC); absent when removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_to: Option<String>,
    /// `project_added`, `project_moved`, `project_removed`: the project's title (user content). The
    /// columns are in from (before) and to (after) as user content; `project_added` has to only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<Untrusted>,
}

/// Where another issue mentions this one.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReferenceBrief {
    /// `owner/name` of the repository of the mentioning item.
    pub repository: String,
    /// Its number.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub item: String,
    /// Its title (user content).
    pub title: Untrusted,
    /// The comment that mentions; absent when the body does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<i64>,
}

/// A pushed commit that mentions an issue (a closing keyword or a plain mention).
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitBrief {
    /// `owner/name` of the repository the commit is in.
    pub repository: String,
    /// The commit id (hex).
    pub id: String,
    /// The first line of the commit message (user content).
    pub summary: Untrusted,
    /// What the push did: `reference`, `close` (a closing keyword on the default branch) or `reopen`.
    pub action: String,
}

impl TimelineItem {
    fn from_entry(entry: TimelineEntry) -> TimelineItem {
        let mut item = TimelineItem {
            id: entry.id.get(),
            kind: "other".to_owned(),
            actor: entry.actor.map(|user| user.name),
            created_at: entry.created_at.to_string(),
            body: None,
            edited_at: None,
            reason: None,
            from: None,
            to: None,
            label: None,
            milestone: None,
            assignee: None,
            referenced_by: None,
            commit: None,
            lock_reason: None,
            due_from: None,
            due_to: None,
            project: None,
        };
        let kind = match entry.event {
            TimelineEvent::Comment { body, edited_at, .. } => {
                item.body = Some(Untrusted::bounded(&body, TEXT_BYTES));
                item.edited_at = edited_at.map(|at| at.to_string());
                "comment"
            }
            TimelineEvent::Closed { reason } => {
                item.reason = Some(reason.into());
                "closed"
            }
            TimelineEvent::Reopened => "reopened",
            TimelineEvent::TitleChanged { from, to } => {
                item.from = Some(Untrusted::bounded(&from, TEXT_BYTES));
                item.to = Some(Untrusted::bounded(&to, TEXT_BYTES));
                "title_changed"
            }
            TimelineEvent::LabelAdded { label, .. } => {
                item.label = Some(label);
                "label_added"
            }
            TimelineEvent::LabelRemoved { label, .. } => {
                item.label = Some(label);
                "label_removed"
            }
            TimelineEvent::Milestoned { milestone, .. } => {
                item.milestone = Some(Untrusted::bounded(&milestone, TEXT_BYTES));
                "milestoned"
            }
            TimelineEvent::Demilestoned { milestone, .. } => {
                item.milestone = Some(Untrusted::bounded(&milestone, TEXT_BYTES));
                "demilestoned"
            }
            TimelineEvent::Assigned { assignee } => {
                item.assignee = assignee.map(|user| user.name);
                "assigned"
            }
            TimelineEvent::Unassigned { assignee } => {
                item.assignee = assignee.map(|user| user.name);
                "unassigned"
            }
            TimelineEvent::Referenced { source } => {
                item.referenced_by = Some(ReferenceBrief {
                    repository: format!("{}/{}", source.owner, source.repository),
                    number: source.number,
                    item: match source.kind {
                        issues::IssueKind::Issue => "issue",
                        _ => "pull_request",
                    }
                    .to_owned(),
                    title: Untrusted::bounded(&source.title, TEXT_BYTES),
                    comment_id: source.comment.map(|id| id.get()),
                });
                "referenced"
            }
            TimelineEvent::CommitReferenced {
                owner,
                repository,
                commit,
                summary,
                action,
            } => {
                item.commit = Some(CommitBrief {
                    repository: format!("{owner}/{repository}"),
                    id: commit,
                    summary: Untrusted::bounded(&summary, TEXT_BYTES),
                    action: match action {
                        issues::CommitAction::Close => "close",
                        issues::CommitAction::Reopen => "reopen",
                        _ => "reference",
                    }
                    .to_owned(),
                });
                "commit_referenced"
            }
            TimelineEvent::Pinned => "pinned",
            TimelineEvent::Unpinned => "unpinned",
            TimelineEvent::Locked { reason } => {
                item.lock_reason = reason.map(|reason| reason.as_str().to_owned());
                "locked"
            }
            TimelineEvent::Unlocked => "unlocked",
            TimelineEvent::DueChanged { from, to } => {
                item.due_from = from.map(|at| at.to_string());
                item.due_to = to.map(|at| at.to_string());
                "due_changed"
            }
            TimelineEvent::ProjectAdded { project, column, .. } => {
                item.project = Some(Untrusted::bounded(&project, TEXT_BYTES));
                item.to = Some(Untrusted::bounded(&column, TEXT_BYTES));
                "project_added"
            }
            TimelineEvent::ProjectMoved {
                project, from, to, ..
            } => {
                item.project = Some(Untrusted::bounded(&project, TEXT_BYTES));
                item.from = Some(Untrusted::bounded(&from, TEXT_BYTES));
                item.to = Some(Untrusted::bounded(&to, TEXT_BYTES));
                "project_moved"
            }
            TimelineEvent::ProjectRemoved { project, column, .. } => {
                item.project = Some(Untrusted::bounded(&project, TEXT_BYTES));
                item.from = Some(Untrusted::bounded(&column, TEXT_BYTES));
                "project_removed"
            }
            _ => "other",
        };
        item.kind = kind.to_owned();
        item
    }
}

/// The result of `get_issue`: the issue and the first page of its timeline.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueWithTimeline {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueDetail,
    /// The user names of the people who took part (author, commenters, assignees, mentioned), up to 30.
    pub participants: Vec<String>,
    /// The timeline, oldest first; `next_cursor` continues it (pass it as timeline_cursor).
    pub timeline: Listing<TimelineItem>,
}

impl ToolOutput for IssueWithTimeline {}

/// An issue in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueItem {
    /// The issue's id.
    pub id: i64,
    /// The repository's id.
    pub repository_id: i64,
    /// `owner/name` of the repository.
    pub repository: String,
    /// The number in the repository.
    pub number: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// `open` or `closed`.
    pub state: StateArg,
    /// While closed: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<ReasonArg>,
    /// The author's user name; absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The number of comments.
    pub comment_count: u64,
    /// The position among the pinned issues (1 to 3); absent when not pinned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_position: Option<u32>,
    /// Locked: only collaborators may comment or react.
    pub locked: bool,
    /// The due date (RFC 3339, UTC); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_at: Option<String>,
    /// Open and past its due date.
    pub overdue: bool,
    /// When it was opened (RFC 3339, UTC).
    pub created_at: String,
    /// The last change (RFC 3339, UTC).
    pub updated_at: String,
}

/// A comment.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommentView {
    /// The comment's id.
    pub id: i64,
    /// The issue's number.
    pub issue_number: i64,
    /// The author's user name; absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The text (user content), cut when long.
    pub body: Untrusted,
    /// When it was written (RFC 3339, UTC).
    pub created_at: String,
    /// The last edit (RFC 3339, UTC), when edited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
}

impl ToolOutput for CommentView {}

/// A label.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LabelView {
    /// The id.
    pub id: i64,
    /// The name.
    pub name: String,
    /// Where it is defined: `repository`, or `organization` (the organization that owns the repository;
    /// its id is in another number space than the repository labels').
    pub origin: &'static str,
    /// The scope of a `scope/item` name; absent without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The colour, `#rrggbb`.
    pub color: String,
    /// The description (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// Exclusive within its scope.
    pub exclusive: bool,
    /// Open issues with the label.
    pub open_issues: u64,
    /// Closed issues with the label.
    pub closed_issues: u64,
}

impl ToolOutput for LabelView {}

impl From<Label> for LabelView {
    fn from(label: Label) -> LabelView {
        LabelView {
            id: label.id.get(),
            origin: match label.origin {
                cove_core::issues::LabelOrigin::Repository => "repository",
                cove_core::issues::LabelOrigin::Organization => "organization",
            },
            scope: label.scope,
            color: label.color,
            description: Untrusted::non_empty(&label.description),
            exclusive: label.exclusive,
            open_issues: label.open_issues,
            closed_issues: label.closed_issues,
            name: label.name,
        }
    }
}

/// A milestone.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MilestoneView {
    /// The id.
    pub id: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// The description (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// `open` or `closed`.
    pub state: StateArg,
    /// The due date (RFC 3339, UTC); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_at: Option<String>,
    /// Open and past its due date.
    pub overdue: bool,
    /// Open issues in it.
    pub open_issues: u64,
    /// Closed issues in it.
    pub closed_issues: u64,
    /// The share of closed issues in percent.
    pub progress_percent: u8,
}

impl ToolOutput for MilestoneView {}

impl From<Milestone> for MilestoneView {
    fn from(milestone: Milestone) -> MilestoneView {
        MilestoneView {
            id: milestone.id.get(),
            title: Untrusted::bounded(&milestone.title, TEXT_BYTES),
            description: Untrusted::non_empty(&milestone.description)
                .map(|_| Untrusted::bounded(&milestone.description, TEXT_BYTES)),
            state: milestone.state.into(),
            due_at: milestone.due_at.map(|at| at.to_string()),
            overdue: milestone.overdue,
            open_issues: milestone.open_issues,
            closed_issues: milestone.closed_issues,
            progress_percent: milestone.progress_percent,
        }
    }
}

/// The result of a delete tool.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueDeleted {
    /// What was deleted.
    pub message: String,
}

impl ToolOutput for IssueDeleted {}

// ---------------------------------------------------------------------------------------------------
// Reading

/// Input of `list_issues`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListIssuesInput {
    /// One repository: its numeric id, or `{"owner": ..., "name": ...}`. Omit for every repository you may read.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// `open` (default), `closed` or `all`.
    #[serde(default)]
    pub state: Option<StateFilterArg>,
    /// Only issues opened by this user name.
    #[serde(default)]
    pub author: Option<String>,
    /// Word-prefix search over titles, bodies and comments: every word of the text must start a word of the issue (at most 100 characters).
    #[serde(default)]
    pub text: Option<String>,
    /// Only issues that carry all of these labels (names).
    #[serde(default)]
    pub labels: Vec<String>,
    /// Only issues in the milestone with this title.
    #[serde(default)]
    pub milestone: Option<String>,
    /// Only issues without a milestone.
    #[serde(default)]
    pub no_milestone: bool,
    /// Only issues assigned to this user name.
    #[serde(default)]
    pub assignee: Option<String>,
    /// Only issues without an assignee.
    #[serde(default)]
    pub no_assignee: bool,
    /// Only issues on the board of this project (its id, see list_projects).
    #[serde(default)]
    pub project: Option<i64>,
    /// Only issues on no project board.
    #[serde(default)]
    pub no_project: bool,
    /// Only issues that mention this user name in the body or a comment.
    #[serde(default)]
    pub mentioned: Option<String>,
    /// Opened at or after this time (RFC 3339).
    #[serde(default)]
    pub created_from: Option<String>,
    /// Opened before this time (RFC 3339).
    #[serde(default)]
    pub created_until: Option<String>,
    /// Changed at or after this time (RFC 3339).
    #[serde(default)]
    pub updated_from: Option<String>,
    /// Changed before this time (RFC 3339).
    #[serde(default)]
    pub updated_until: Option<String>,
    /// Due before this time (RFC 3339).
    #[serde(default)]
    pub due_before: Option<String>,
    /// Due at or after this time (RFC 3339).
    #[serde(default)]
    pub due_after: Option<String>,
    /// Only open issues past their due date.
    #[serde(default)]
    pub overdue: bool,
    /// Only issues without a due date.
    #[serde(default)]
    pub no_due_date: bool,
    /// `updated` (default), `created` or `comments`.
    #[serde(default)]
    pub sort: Option<SortArg>,
    /// `desc` (default: newest or largest first) or `asc`.
    #[serde(default)]
    pub order: Option<OrderArg>,
    /// The next_cursor of the previous page; omit for the first page. Keep the filters the same.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most issues on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_issues(call: ToolCall, input: ListIssuesInput) -> Result<Listing<IssueItem>, ToolError> {
    let mut query = IssueQuery::default();
    query.repo = input.repository.map(RepoRef::from);
    query.state = match input.state {
        None | Some(StateFilterArg::Open) => StateFilter::Open,
        Some(StateFilterArg::Closed) => StateFilter::Closed,
        Some(StateFilterArg::All) => StateFilter::All,
    };
    query.author = input.author;
    query.text = input.text;
    query.labels = input.labels;
    query.milestone = input.milestone;
    query.no_milestone = input.no_milestone;
    query.assignee = input.assignee;
    query.no_assignee = input.no_assignee;
    query.project = input.project.map(cove_core::ProjectId::new);
    query.no_project = input.no_project;
    query.mentioned = input.mentioned;
    query.created_from = timestamp("created_from", input.created_from)?;
    query.created_until = timestamp("created_until", input.created_until)?;
    query.updated_from = timestamp("updated_from", input.updated_from)?;
    query.updated_until = timestamp("updated_until", input.updated_until)?;
    query.due_before = timestamp("due_before", input.due_before)?;
    query.due_after = timestamp("due_after", input.due_after)?;
    query.overdue = input.overdue;
    query.no_due_date = input.no_due_date;
    query.sort = match input.sort {
        None | Some(SortArg::Updated) => IssueSort::Updated,
        Some(SortArg::Created) => IssueSort::Created,
        Some(SortArg::Comments) => IssueSort::Comments,
    };
    query.order = input.order.map(|order| match order {
        OrderArg::Asc => cove_core::discovery::SortOrder::Asc,
        OrderArg::Desc => cove_core::discovery::SortOrder::Desc,
    });
    let now = call.ctx().now();
    call.page(
        input.cursor,
        input.limit,
        |page| issues::list_issues(call.ctx(), call.actor(), query.clone(), page),
        |listed| {
            let issue = listed.issue;
            let overdue = issue.is_overdue(now);
            IssueItem {
                id: issue.id.get(),
                repository_id: listed.repository.id.get(),
                repository: format!("{}/{}", listed.repository.owner, listed.repository.name),
                number: issue.number,
                title: Untrusted::bounded(&issue.title, TEXT_BYTES),
                state: issue.state.into(),
                state_reason: issue.state_reason.map(ReasonArg::from),
                author: issue.author.map(|user| user.name),
                comment_count: issue.comment_count,
                pin_position: issue.pin_position,
                locked: issue.locked,
                due_at: issue.due_at.map(|at| at.to_string()),
                overdue,
                created_at: issue.created_at.to_string(),
                updated_at: issue.updated_at.to_string(),
            }
        },
    )
    .await
}

/// Input of `get_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetIssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The next_cursor of the timeline of the previous result; omit for its start.
    #[serde(default)]
    pub timeline_cursor: Option<String>,
    /// The most timeline entries, 1 to 10; 10 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 10))]
    pub timeline_limit: Option<u32>,
}

/// The issue as a tool shows it: with its repository's name, labels, assignees and milestone.
async fn detail(call: &ToolCall, issue: Issue) -> Result<IssueDetail, ToolError> {
    let repo = RepoRef::Id(issue.repository);
    let repository = repos::get_repository(call.ctx(), call.actor(), repo.clone()).await?;
    let reference = IssueRef::new(repo, issue.number);
    let labels = issues::list_issue_labels(call.ctx(), call.actor(), reference.clone()).await?;
    let assignees = issues::list_assignees(call.ctx(), call.actor(), reference.clone()).await?;
    let milestone = issues::issue_milestone(call.ctx(), call.actor(), reference.clone()).await?;
    let projects = cove_core::projects::issue_projects(call.ctx(), call.actor(), reference).await?;
    let overdue = issue.is_overdue(call.ctx().now());
    Ok(IssueDetail {
        id: issue.id.get(),
        repository_id: repository.id.get(),
        repository: repository.full_name,
        number: issue.number,
        title: Untrusted::bounded(&issue.title, TEXT_BYTES),
        body: Untrusted::bounded(&issue.body, BODY_BYTES),
        state: issue.state.into(),
        state_reason: issue.state_reason.map(ReasonArg::from),
        closed_at: issue.closed_at.map(|at| at.to_string()),
        author: issue.author.map(|user| user.name),
        comment_count: issue.comment_count,
        labels: labels
            .into_iter()
            .take(BRIEF_MAX)
            .map(|label| LabelBrief {
                id: label.id.get(),
                origin: match label.origin {
                    cove_core::issues::LabelOrigin::Repository => "repository",
                    cove_core::issues::LabelOrigin::Organization => "organization",
                },
                name: label.name,
                color: label.color,
            })
            .collect(),
        assignees: assignees.into_iter().map(|user| user.name).collect(),
        milestone: milestone.map(|milestone| MilestoneBrief {
            id: milestone.id.get(),
            title: Untrusted::bounded(&milestone.title, TEXT_BYTES),
            state: milestone.state.into(),
        }),
        projects: projects
            .into_iter()
            .take(BRIEF_MAX)
            .map(|project| ProjectBrief {
                id: project.project.get(),
                title: Untrusted::bounded(&project.title, TEXT_BYTES),
                scope: match project.scope {
                    cove_core::projects::ProjectScope::Repository => "repository",
                    cove_core::projects::ProjectScope::Organization => "organization",
                    cove_core::projects::ProjectScope::User => "user",
                },
                state: project.state.into(),
                column_id: project.column.get(),
                column: Untrusted::bounded(&project.column_title, TEXT_BYTES),
            })
            .collect(),
        pin_position: issue.pin_position,
        locked: issue.locked,
        lock_reason: issue.lock_reason.map(|reason| reason.as_str().to_owned()),
        due_at: issue.due_at.map(|at| at.to_string()),
        overdue,
        created_at: issue.created_at.to_string(),
        updated_at: issue.updated_at.to_string(),
    })
}

async fn get_issue(call: ToolCall, input: GetIssueInput) -> Result<IssueWithTimeline, ToolError> {
    let reference = issue_ref(input.repository, input.number);
    let issue = issues::get_issue(call.ctx(), call.actor(), reference.clone()).await?;
    let page = issues::list_timeline(
        call.ctx(),
        call.actor(),
        reference.clone(),
        PageRequest {
            cursor: input.timeline_cursor.map(cove_core::Cursor::from),
            limit: Some(input.timeline_limit.unwrap_or(10).clamp(1, 10)),
        },
    )
    .await?;
    let participants = issues::list_participants(call.ctx(), call.actor(), reference).await?;
    let issue = detail(&call, issue).await?;
    Ok(IssueWithTimeline {
        issue,
        participants: participants
            .into_iter()
            .take(BRIEF_MAX)
            .map(|user: IssueUser| user.name)
            .collect(),
        timeline: Listing {
            items: page.items.into_iter().map(TimelineItem::from_entry).collect(),
            next_cursor: page.next_cursor.map(|cursor| cursor.as_str().to_owned()),
            truncated: None,
        },
    })
}

// ---------------------------------------------------------------------------------------------------
// Issues: create and update

/// Input of `create_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateIssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The title: 1 to 255 characters on one line.
    pub title: String,
    /// The body, at most 65,536 characters; may be left out.
    #[serde(default)]
    pub body: Option<String>,
    /// Labels to put on the issue, by name or id; they must exist (list_labels).
    #[serde(default)]
    pub labels: Vec<LabelArg>,
    /// Users to assign, by name or id; each needs write access to the repository.
    #[serde(default)]
    pub assignees: Vec<UserArg>,
    /// A milestone, by title or id; it must exist (list_milestones).
    #[serde(default)]
    pub milestone: Option<MilestoneArg>,
    /// A string you choose (at most 64 characters). A repeat of this call with the same key within 24
    /// hours returns the first issue instead of opening another.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// The labels, assignees and milestone of an issue, to add.
async fn organize(
    call: &ToolCall,
    issue: &IssueRef,
    labels: Vec<LabelArg>,
    assignees: Vec<UserArg>,
    milestone: Option<MilestoneArg>,
) -> Result<(), ToolError> {
    for label in labels {
        issues::add_issue_label(call.ctx(), call.actor(), issue.clone(), label.into())
            .await
            .map_err(|e| ToolError::from(e).rename_field("label", "labels"))?;
    }
    for user in assignees {
        issues::add_assignee(
            call.ctx(),
            call.actor(),
            AssigneeChange {
                issue: issue.clone(),
                user: user.into(),
            },
        )
        .await
        .map_err(|e| ToolError::from(e).rename_field("user", "assignees"))?;
    }
    if let Some(milestone) = milestone {
        issues::set_issue_milestone(call.ctx(), call.actor(), issue.clone(), Some(milestone.into())).await?;
    }
    Ok(())
}

async fn create_issue(call: ToolCall, input: CreateIssueInput) -> Result<IssueDetail, ToolError> {
    const TOOL: &str = "create_issue";
    let repo = RepoRef::from(input.repository);
    // Labels and the milestone are checked first, so a typo does not leave a half-organized issue.
    repos::get_repository(call.ctx(), call.actor(), repo.clone()).await?;
    for label in &input.labels {
        issues::get_label(call.ctx(), call.actor(), repo.clone(), label.clone().into())
            .await
            .map_err(|e| unknown_or(e, "labels"))?;
    }
    if let Some(milestone) = &input.milestone {
        issues::get_milestone(call.ctx(), call.actor(), repo.clone(), milestone.clone().into())
            .await
            .map_err(|e| unknown_or(e, "milestone"))?;
    }
    let mut existing = None;
    if let Some(key) = &input.idempotency_key
        && let Some(number) = idempotency::find(call.ctx(), call.actor(), TOOL, key).await?
    {
        match issues::get_issue(call.ctx(), call.actor(), IssueRef::new(repo.clone(), number)).await {
            // The key remembers the number only: a title that differs means another repository.
            Ok(issue) if issue.title == input.title.trim() => existing = Some(issue),
            Ok(_) => {
                return Err(ToolError::invalid("idempotency_key", codes::INVALID)
                    .with_message("This idempotency_key was used for another issue. Choose a new key."));
            }
            Err(cove_core::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let issue = match existing {
        Some(issue) => issue,
        None => {
            let created = issues::create_issue(
                call.ctx(),
                call.actor(),
                CreateIssue {
                    repo: repo.clone(),
                    title: input.title,
                    body: input.body.unwrap_or_default(),
                },
            )
            .await?;
            if let Some(key) = &input.idempotency_key {
                idempotency::remember(call.ctx(), call.actor(), TOOL, key, created.number).await?;
            }
            created
        }
    };
    call.set_target(format!("issue:{}", issue.id.get()));
    let reference = IssueRef::new(repo, issue.number);
    organize(&call, &reference, input.labels, input.assignees, input.milestone)
        .await
        .map_err(|error| {
            let number = issue.number;
            let message = format!(
                "Issue #{number} was opened, but adding its labels, assignees or milestone failed ({}). Fix it with update_issue on number {number}, or repeat this call with the same idempotency_key.",
                error.message().trim_end_matches('.')
            );
            error.with_message(message)
        })?;
    let issue = issues::get_issue(call.ctx(), call.actor(), reference).await?;
    detail(&call, issue).await
}

/// `unknown` on `field` for something that does not exist, so the model knows which argument to fix.
fn unknown_or(error: cove_core::Error, field: &'static str) -> ToolError {
    match error {
        cove_core::Error::NotFound => ToolError::invalid(field, codes::UNKNOWN),
        other => other.into(),
    }
}

/// Input of `update_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateIssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new body.
    #[serde(default)]
    pub body: Option<String>,
    /// `closed` closes the issue, `open` reopens it.
    #[serde(default)]
    pub state: Option<StateArg>,
    /// Why it is closed: `completed` (default), `not_planned` or `duplicate`. Only with state `closed`.
    #[serde(default)]
    pub state_reason: Option<ReasonArg>,
    /// Labels to put on the issue, by name or id.
    #[serde(default)]
    pub add_labels: Vec<LabelArg>,
    /// Labels to take off the issue, by name or id.
    #[serde(default)]
    pub remove_labels: Vec<LabelArg>,
    /// Users to assign, by name or id; each needs write access to the repository.
    #[serde(default)]
    pub add_assignees: Vec<UserArg>,
    /// Users to take off, by name or id.
    #[serde(default)]
    pub remove_assignees: Vec<UserArg>,
    /// Put the issue into this milestone, by title or id.
    #[serde(default)]
    pub milestone: Option<MilestoneArg>,
    /// Take the issue out of its milestone (ignored when milestone is given).
    #[serde(default)]
    pub clear_milestone: bool,
}

async fn update_issue(call: ToolCall, input: UpdateIssueInput) -> Result<IssueDetail, ToolError> {
    if input.state_reason.is_some() && !matches!(input.state, Some(StateArg::Closed)) {
        return Err(ToolError::invalid("state_reason", codes::INVALID)
            .with_message("state_reason goes with state closed only."));
    }
    let reference = issue_ref(input.repository, input.number);
    if input.title.is_some() || input.body.is_some() {
        issues::update_issue(
            call.ctx(),
            call.actor(),
            UpdateIssue {
                issue: reference.clone(),
                title: input.title,
                body: input.body,
            },
        )
        .await?;
    }
    for label in input.remove_labels {
        issues::remove_issue_label(call.ctx(), call.actor(), reference.clone(), label.into())
            .await
            .map_err(|e| ToolError::from(e).rename_field("label", "remove_labels"))?;
    }
    for label in input.add_labels {
        issues::add_issue_label(call.ctx(), call.actor(), reference.clone(), label.into())
            .await
            .map_err(|e| ToolError::from(e).rename_field("label", "add_labels"))?;
    }
    for user in input.remove_assignees {
        issues::remove_assignee(
            call.ctx(),
            call.actor(),
            AssigneeChange {
                issue: reference.clone(),
                user: user.into(),
            },
        )
        .await
        .map_err(|e| ToolError::from(e).rename_field("user", "remove_assignees"))?;
    }
    for user in input.add_assignees {
        issues::add_assignee(
            call.ctx(),
            call.actor(),
            AssigneeChange {
                issue: reference.clone(),
                user: user.into(),
            },
        )
        .await
        .map_err(|e| ToolError::from(e).rename_field("user", "add_assignees"))?;
    }
    if let Some(milestone) = input.milestone {
        issues::set_issue_milestone(
            call.ctx(),
            call.actor(),
            reference.clone(),
            Some(milestone.into()),
        )
        .await?;
    } else if input.clear_milestone {
        issues::set_issue_milestone(call.ctx(), call.actor(), reference.clone(), None).await?;
    }
    match input.state {
        Some(StateArg::Closed) => {
            let reason = input.state_reason.map(StateReason::from).unwrap_or_default();
            issues::close_issue(call.ctx(), call.actor(), reference.clone(), reason).await?;
        }
        Some(StateArg::Open) => {
            issues::reopen_issue(call.ctx(), call.actor(), reference.clone()).await?;
        }
        None => {}
    }
    let issue = issues::get_issue(call.ctx(), call.actor(), reference).await?;
    call.set_target(format!("issue:{}", issue.id.get()));
    detail(&call, issue).await
}

// ---------------------------------------------------------------------------------------------------
// Comments

/// Input of `comment_on_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentOnIssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The text: not empty, at most 65,536 characters.
    pub body: String,
}

/// Input of `update_comment`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditCommentInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The comment's id (from comment_on_issue or the timeline of get_issue).
    pub comment: i64,
    /// The new text: not empty, at most 65,536 characters.
    pub body: String,
}

/// Input of `delete_comment`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteCommentInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The comment's id.
    pub comment: i64,
    /// The comment's id as text, to confirm which comment goes. A wrong value changes nothing.
    pub confirm: String,
}

fn comment_view(number: i64, comment: issues::Comment) -> CommentView {
    CommentView {
        id: comment.id.get(),
        issue_number: number,
        author: comment.author.map(|user| user.name),
        body: Untrusted::bounded(&comment.body, BODY_BYTES),
        created_at: comment.created_at.to_string(),
        edited_at: comment.edited_at.map(|at| at.to_string()),
    }
}

async fn comment_on_issue(call: ToolCall, input: CommentOnIssueInput) -> Result<CommentView, ToolError> {
    let number = input.number;
    let comment = issues::create_comment(
        call.ctx(),
        call.actor(),
        CreateComment {
            issue: issue_ref(input.repository, number),
            body: input.body,
        },
    )
    .await?;
    Ok(comment_view(number, comment))
}

async fn edit_comment(call: ToolCall, input: EditCommentInput) -> Result<CommentView, ToolError> {
    let number = input.number;
    let comment = issues::edit_comment(
        call.ctx(),
        call.actor(),
        EditComment {
            issue: issue_ref(input.repository, number),
            comment: CommentId::new(input.comment),
            body: input.body,
        },
    )
    .await?;
    Ok(comment_view(number, comment))
}

async fn delete_comment(call: ToolCall, input: DeleteCommentInput) -> Result<IssueDeleted, ToolError> {
    check_confirm(&input.confirm, &input.comment.to_string())?;
    issues::delete_comment(
        call.ctx(),
        call.actor(),
        issue_ref(input.repository, input.number),
        CommentId::new(input.comment),
    )
    .await?;
    Ok(IssueDeleted {
        message: format!(
            "Comment {} of issue #{} is deleted. Nothing restores it; comment_on_issue writes a new one.",
            input.comment, input.number
        ),
    })
}

// ---------------------------------------------------------------------------------------------------
// Labels

/// Input of `list_labels` and `list_milestones` (the latter adds `state`).
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListLabelsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most labels on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `create_label`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateLabelInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The name: 1 to 50 characters. `scope/item` gives it a scope.
    pub name: String,
    /// The colour as `#rrggbb` or `#rgb`.
    pub color: String,
    /// A description of at most 200 characters.
    #[serde(default)]
    pub description: Option<String>,
    /// Exclusive within its scope (the name needs a scope): an issue carries one label of the scope.
    #[serde(default)]
    pub exclusive: Option<bool>,
}

/// Input of `update_label`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateLabelInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The label, by name or id.
    pub label: LabelArg,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// A new colour as `#rrggbb` or `#rgb`.
    #[serde(default)]
    pub color: Option<String>,
    /// A new description; an empty string removes it.
    #[serde(default)]
    pub description: Option<String>,
    /// Exclusive within its scope or not.
    #[serde(default)]
    pub exclusive: Option<bool>,
}

/// Input of `delete_label`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteLabelInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The label, by name or id.
    pub label: LabelArg,
    /// The label's name, to confirm which label goes. A wrong name changes nothing.
    pub confirm: String,
}

async fn list_labels(call: ToolCall, input: ListLabelsInput) -> Result<Listing<LabelView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| issues::list_labels(call.ctx(), call.actor(), repo.clone(), page),
        LabelView::from,
    )
    .await
}

async fn create_label(call: ToolCall, input: CreateLabelInput) -> Result<LabelView, ToolError> {
    let label = issues::create_label(
        call.ctx(),
        call.actor(),
        CreateLabel {
            repo: input.repository.into(),
            name: input.name,
            color: input.color,
            description: input.description.unwrap_or_default(),
            exclusive: input.exclusive.unwrap_or(false),
        },
    )
    .await?;
    Ok(label.into())
}

async fn update_label(call: ToolCall, input: UpdateLabelInput) -> Result<LabelView, ToolError> {
    let label = issues::update_label(
        call.ctx(),
        call.actor(),
        UpdateLabel {
            repo: input.repository.into(),
            label: input.label.into(),
            name: input.name,
            color: input.color,
            description: input.description,
            exclusive: input.exclusive,
        },
    )
    .await?;
    Ok(label.into())
}

async fn delete_label(call: ToolCall, input: DeleteLabelInput) -> Result<IssueDeleted, ToolError> {
    let repo = RepoRef::from(input.repository);
    let label = issues::get_label(call.ctx(), call.actor(), repo.clone(), input.label.into()).await?;
    // A label of the organization is deleted with delete_org_label.
    if label.origin != cove_core::issues::LabelOrigin::Repository {
        return Err(cove_core::Error::NotFound.into());
    }
    check_confirm(&input.confirm, &label.name)?;
    issues::delete_label(call.ctx(), call.actor(), repo, LabelRef::Id(label.id)).await?;
    Ok(IssueDeleted {
        message: format!(
            "Label {} is deleted and taken off its issues. create_label makes a new one.",
            label.name
        ),
    })
}

// ---------------------------------------------------------------------------------------------------
// Milestones

/// Input of `list_milestones`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMilestonesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Only `open` or only `closed` milestones; both when omitted.
    #[serde(default)]
    pub state: Option<StateArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most milestones on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `create_milestone`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMilestoneInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The title: 1 to 255 characters on one line.
    pub title: String,
    /// A description, at most 65,536 characters.
    #[serde(default)]
    pub description: Option<String>,
    /// The due date (RFC 3339, e.g. 2026-12-31T00:00:00Z).
    #[serde(default)]
    pub due_at: Option<String>,
}

/// Input of `update_milestone`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMilestoneInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The milestone, by title or id.
    pub milestone: MilestoneArg,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new description; an empty string removes it.
    #[serde(default)]
    pub description: Option<String>,
    /// A new due date (RFC 3339).
    #[serde(default)]
    pub due_at: Option<String>,
    /// Remove the due date (ignored when due_at is given).
    #[serde(default)]
    pub clear_due_at: bool,
    /// `closed` closes the milestone, `open` reopens it; its issues stay in it.
    #[serde(default)]
    pub state: Option<StateArg>,
}

/// Input of `delete_milestone`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteMilestoneInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The milestone, by title or id.
    pub milestone: MilestoneArg,
    /// The milestone's title, to confirm which one goes. A wrong title changes nothing.
    pub confirm: String,
}

async fn list_milestones(
    call: ToolCall,
    input: ListMilestonesInput,
) -> Result<Listing<MilestoneView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    let state = input.state.map(IssueState::from);
    call.page(
        input.cursor,
        input.limit,
        |page| issues::list_milestones(call.ctx(), call.actor(), repo.clone(), state, page),
        MilestoneView::from,
    )
    .await
}

async fn create_milestone(call: ToolCall, input: CreateMilestoneInput) -> Result<MilestoneView, ToolError> {
    let due_at = timestamp("due_at", input.due_at)?;
    let milestone = issues::create_milestone(
        call.ctx(),
        call.actor(),
        CreateMilestone {
            repo: input.repository.into(),
            title: input.title,
            description: input.description.unwrap_or_default(),
            due_at,
        },
    )
    .await?;
    Ok(milestone.into())
}

async fn update_milestone(call: ToolCall, input: UpdateMilestoneInput) -> Result<MilestoneView, ToolError> {
    let due_at = timestamp("due_at", input.due_at)?;
    let repo = RepoRef::from(input.repository);
    let reference = MilestoneRef::from(input.milestone);
    let mut milestone = issues::update_milestone(
        call.ctx(),
        call.actor(),
        UpdateMilestone {
            repo: repo.clone(),
            milestone: reference.clone(),
            title: input.title.clone(),
            description: input.description,
            due_at,
            clear_due_at: input.clear_due_at,
        },
    )
    .await?;
    // A renamed milestone is found by its id from here on.
    let reference = MilestoneRef::Id(milestone.id);
    match input.state {
        Some(StateArg::Closed) => {
            milestone = issues::close_milestone(call.ctx(), call.actor(), repo, reference).await?;
        }
        Some(StateArg::Open) => {
            milestone = issues::reopen_milestone(call.ctx(), call.actor(), repo, reference).await?;
        }
        None => {}
    }
    Ok(milestone.into())
}

async fn delete_milestone(call: ToolCall, input: DeleteMilestoneInput) -> Result<IssueDeleted, ToolError> {
    let repo = RepoRef::from(input.repository);
    let milestone =
        issues::get_milestone(call.ctx(), call.actor(), repo.clone(), input.milestone.into()).await?;
    check_confirm(&input.confirm, &milestone.title)?;
    issues::delete_milestone(call.ctx(), call.actor(), repo, MilestoneRef::Id(milestone.id)).await?;
    Ok(IssueDeleted {
        message: format!(
            "Milestone {} is deleted; its issues lost it. create_milestone makes a new one.",
            milestone.title
        ),
    })
}
