//! More tools of the `issues` toolset: reactions (E10.15), pins, locks and due dates (E10.16) and
//! organization labels (E10.21). The rules are in `cove_core::issues`; the tools translate.
//!
//! User-written texts are `Untrusted`; user names and label names are plain strings, as in
//! [`super::issues`].

use cove_core::issues::{
    self, CreateOrgLabel, Issue, LockReason, Reaction, ReactionGroup, ReactionTarget, UpdateOrgLabel,
};
use cove_core::repos::RepoRef;
use cove_core::{Access, CommentId, Scope, ScopeCategory, Timestamp, codes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::issues::{IssueDeleted, LabelArg, LabelView};
use crate::tools::orgs::OrgArg;
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];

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
    LIST_REACTIONS,
    "list_reactions",
    "List reactions",
    "List the reactions on an issue (or on one of its comments, with comment): for each reaction how many users chose it, whether you did, and the first users.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    ADD_REACTION,
    "add_reaction",
    "React",
    "React to an issue (or to one of its comments, with comment) with one of +1, -1, laugh, hooray, confused, heart, rocket, eyes. Reacting twice changes nothing. While the conversation is locked only collaborators may react. Returns the reactions of the target.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    REMOVE_REACTION,
    "remove_reaction",
    "Take a reaction back",
    "Take back your own reaction on an issue (or on one of its comments, with comment). A reaction you did not give changes nothing. Returns the reactions of the target.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

spec!(
    LIST_PINNED_ISSUES,
    "list_pinned_issues",
    "List pinned issues",
    "List the issues pinned in a repository (at most three) in the order they are shown.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    PIN_ISSUE,
    "pin_issue",
    "Pin an issue",
    "Pin an issue to the top of its repository's issue list: at most three are pinned; a fourth is refused until one is unpinned. With position (1 to 3) the issue goes there, also when it is pinned already. Writers only. Returns the issue.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    UNPIN_ISSUE,
    "unpin_issue",
    "Unpin an issue",
    "Unpin an issue; the pins behind it move up. An issue that is not pinned changes nothing. Writers only. Returns the issue.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    LOCK_ISSUE,
    "lock_issue",
    "Lock a conversation",
    "Lock the conversation of an issue: from then on only collaborators (writers) may comment or react; everyone still reads. Optional reason: off_topic, too_heated, resolved or spam. Locking again with another reason replaces it. Writers only. Returns the issue.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    UNLOCK_ISSUE,
    "unlock_issue",
    "Unlock a conversation",
    "Unlock the conversation of an issue so that everyone who may read it can comment and react again. Writers only. Returns the issue.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    SET_DUE_DATE,
    "set_due_date",
    "Set a due date",
    "Set or change the due date of an issue (RFC 3339), or remove it with clear. An open issue past its due date is overdue (list_issues filters overdue, due_before, due_after, no_due_date). Writers only. Returns the issue.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

/// Adds the tools.
const ORG_READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Organization)];
const ORG_WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Organization)];

spec!(
    LIST_ORG_LABELS,
    "list_org_labels",
    "List organization labels",
    "List the labels an organization defines for all its repositories, ordered by name, one page at a time. The open and closed counts cover all its repositories. A repository's list_labels shows them too.",
    Effect::Read,
    ORG_READ_SCOPES
);
spec!(
    CREATE_ORG_LABEL,
    "create_org_label",
    "Create an organization label",
    "Create a label for an organization (owners only): a name of at most 50 characters, a colour as #rrggbb, an optional description. Every repository of the organization can put it on issues (add_labels with its name, or {\"organization_label\": id}). A repository may have a label of the same name; a plain name then finds the repository's. Fails when the organization has a label of that name.",
    Effect::Write { idempotent: false },
    ORG_WRITE_SCOPES
);
spec!(
    UPDATE_ORG_LABEL,
    "update_org_label",
    "Update an organization label",
    "Change the name, colour, description or exclusivity of an organization label (owners only), given by name or id. Only the given fields change. Issues keep the label. Returns the label.",
    Effect::Write { idempotent: true },
    ORG_WRITE_SCOPES
);
spec!(
    DELETE_ORG_LABEL,
    "delete_org_label",
    "Delete an organization label",
    "Delete an organization label and take it off every issue in all its repositories (owners only). Give confirm with the label's name. Nothing restores it; create_org_label makes a new one.",
    Effect::Destructive { idempotent: false },
    ORG_WRITE_SCOPES
);

pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_ORG_LABELS, list_org_labels)
        .add(CREATE_ORG_LABEL, create_org_label)
        .add(UPDATE_ORG_LABEL, update_org_label)
        .add(DELETE_ORG_LABEL, delete_org_label)
        .add(LIST_REACTIONS, list_reactions)
        .add(ADD_REACTION, add_reaction)
        .add(REMOVE_REACTION, remove_reaction)
        .add(LIST_PINNED_ISSUES, list_pinned_issues)
        .add(PIN_ISSUE, pin_issue)
        .add(UNPIN_ISSUE, unpin_issue)
        .add(LOCK_ISSUE, lock_issue)
        .add(UNLOCK_ISSUE, unlock_issue)
        .add(SET_DUE_DATE, set_due_date);
}

// ---------------------------------------------------------------------------------------------------
// Reactions

/// A reaction of Gitea's set.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
pub enum ReactionArg {
    #[serde(rename = "+1")]
    Plus,
    #[serde(rename = "-1")]
    Minus,
    #[serde(rename = "laugh")]
    Laugh,
    #[serde(rename = "hooray")]
    Hooray,
    #[serde(rename = "confused")]
    Confused,
    #[serde(rename = "heart")]
    Heart,
    #[serde(rename = "rocket")]
    Rocket,
    #[serde(rename = "eyes")]
    Eyes,
}

impl From<ReactionArg> for Reaction {
    fn from(reaction: ReactionArg) -> Reaction {
        match reaction {
            ReactionArg::Plus => Reaction::Plus,
            ReactionArg::Minus => Reaction::Minus,
            ReactionArg::Laugh => Reaction::Laugh,
            ReactionArg::Hooray => Reaction::Hooray,
            ReactionArg::Confused => Reaction::Confused,
            ReactionArg::Heart => Reaction::Heart,
            ReactionArg::Rocket => Reaction::Rocket,
            ReactionArg::Eyes => Reaction::Eyes,
        }
    }
}

impl From<Reaction> for ReactionArg {
    fn from(reaction: Reaction) -> ReactionArg {
        match reaction {
            Reaction::Plus => ReactionArg::Plus,
            Reaction::Minus => ReactionArg::Minus,
            Reaction::Laugh => ReactionArg::Laugh,
            Reaction::Hooray => ReactionArg::Hooray,
            Reaction::Confused => ReactionArg::Confused,
            Reaction::Heart => ReactionArg::Heart,
            Reaction::Rocket => ReactionArg::Rocket,
            Reaction::Eyes => ReactionArg::Eyes,
        }
    }
}

/// One reaction on a target.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReactionView {
    /// The reaction.
    pub reaction: ReactionArg,
    /// How many users chose it.
    pub count: u64,
    /// Whether you did.
    pub reacted: bool,
    /// The user names of the first users (at most 20).
    pub users: Vec<String>,
}

impl From<ReactionGroup> for ReactionView {
    fn from(group: ReactionGroup) -> ReactionView {
        ReactionView {
            reaction: group.reaction.into(),
            count: group.count,
            reacted: group.reacted,
            users: group.users.into_iter().map(|user| user.name).collect(),
        }
    }
}

/// The reactions of an issue or a comment.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReactionsView {
    /// The issue's number.
    pub issue_number: i64,
    /// The comment's id; absent: the issue itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<i64>,
    /// The reactions in the order +1, -1, laugh, hooray, confused, heart, rocket, eyes; reactions nobody chose are left out.
    pub reactions: Vec<ReactionView>,
}

impl ToolOutput for ReactionsView {}

/// Input of `list_reactions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListReactionsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// A comment's id; omit for the issue itself.
    #[serde(default)]
    pub comment: Option<i64>,
}

/// Input of `add_reaction` and `remove_reaction`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReactionInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// A comment's id; omit for the issue itself.
    #[serde(default)]
    pub comment: Option<i64>,
    /// `+1`, `-1`, `laugh`, `hooray`, `confused`, `heart`, `rocket` or `eyes`.
    pub reaction: ReactionArg,
}

fn target(repository: RepositoryArg, number: i64, comment: Option<i64>) -> ReactionTarget {
    ReactionTarget {
        issue: issues::IssueRef::new(RepoRef::from(repository), number),
        comment: comment.map(CommentId::new),
    }
}

fn view(number: i64, comment: Option<i64>, groups: Vec<ReactionGroup>) -> ReactionsView {
    ReactionsView {
        issue_number: number,
        comment,
        reactions: groups.into_iter().map(ReactionView::from).collect(),
    }
}

async fn list_reactions(call: ToolCall, input: ListReactionsInput) -> Result<ReactionsView, ToolError> {
    let (number, comment) = (input.number, input.comment);
    let groups = issues::list_reactions(
        call.ctx(),
        call.actor(),
        target(input.repository, number, comment),
    )
    .await?;
    Ok(view(number, comment, groups))
}

async fn add_reaction(call: ToolCall, input: ReactionInput) -> Result<ReactionsView, ToolError> {
    let (number, comment) = (input.number, input.comment);
    let groups = issues::add_reaction(
        call.ctx(),
        call.actor(),
        target(input.repository, number, comment),
        input.reaction.into(),
    )
    .await?;
    Ok(view(number, comment, groups))
}

async fn remove_reaction(call: ToolCall, input: ReactionInput) -> Result<ReactionsView, ToolError> {
    let (number, comment) = (input.number, input.comment);
    let groups = issues::remove_reaction(
        call.ctx(),
        call.actor(),
        target(input.repository, number, comment),
        input.reaction.into(),
    )
    .await?;
    Ok(view(number, comment, groups))
}

// ---------------------------------------------------------------------------------------------------
// Pins, locks and due dates

/// The text bound for titles in a result.
const TITLE_BYTES: usize = 1_000;

/// An issue after a pin, lock or due date change.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueFlags {
    /// The issue's number.
    pub number: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// `open` or `closed`.
    pub state: String,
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
}

impl ToolOutput for IssueFlags {}

fn flags(call: &ToolCall, issue: Issue) -> IssueFlags {
    let overdue = issue.is_overdue(call.ctx().now());
    IssueFlags {
        number: issue.number,
        title: Untrusted::bounded(&issue.title, TITLE_BYTES),
        state: match issue.state {
            issues::IssueState::Open => "open",
            _ => "closed",
        }
        .to_owned(),
        pin_position: issue.pin_position,
        locked: issue.locked,
        lock_reason: issue.lock_reason.map(|reason| reason.as_str().to_owned()),
        due_at: issue.due_at.map(|at| at.to_string()),
        overdue,
    }
}

/// Why a conversation is locked.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LockReasonArg {
    OffTopic,
    TooHeated,
    Resolved,
    Spam,
}

impl From<LockReasonArg> for LockReason {
    fn from(reason: LockReasonArg) -> LockReason {
        match reason {
            LockReasonArg::OffTopic => LockReason::OffTopic,
            LockReasonArg::TooHeated => LockReason::TooHeated,
            LockReasonArg::Resolved => LockReason::Resolved,
            LockReasonArg::Spam => LockReason::Spam,
        }
    }
}

/// Input of the tools that take only an issue: `unpin_issue`, `unlock_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueOnlyInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
}

/// Input of `list_pinned_issues`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPinnedInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `pin_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PinIssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The place among the pinned issues, 1 to 3; omit to put a new pin last and leave a pinned issue where it is.
    #[serde(default)]
    #[schemars(range(min = 1, max = 3))]
    pub position: Option<u32>,
}

/// Input of `lock_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LockIssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// Why: `off_topic`, `too_heated`, `resolved` or `spam`; omit for none.
    #[serde(default)]
    pub reason: Option<LockReasonArg>,
}

/// Input of `set_due_date`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDueDateInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The due date (RFC 3339); omit together with `clear`.
    #[serde(default)]
    pub due_at: Option<String>,
    /// Remove the due date instead.
    #[serde(default)]
    pub clear: bool,
}

async fn list_pinned_issues(
    call: ToolCall,
    input: ListPinnedInput,
) -> Result<Listing<IssueFlags>, ToolError> {
    let pinned =
        issues::list_pinned_issues(call.ctx(), call.actor(), RepoRef::from(input.repository)).await?;
    Ok(Listing {
        items: pinned.into_iter().map(|issue| flags(&call, issue)).collect(),
        next_cursor: None,
        truncated: None,
    })
}

async fn pin_issue(call: ToolCall, input: PinIssueInput) -> Result<IssueFlags, ToolError> {
    let issue = issues::pin_issue(
        call.ctx(),
        call.actor(),
        issues::IssueRef::new(RepoRef::from(input.repository), input.number),
        input.position,
    )
    .await?;
    Ok(flags(&call, issue))
}

async fn unpin_issue(call: ToolCall, input: IssueOnlyInput) -> Result<IssueFlags, ToolError> {
    let issue = issues::unpin_issue(
        call.ctx(),
        call.actor(),
        issues::IssueRef::new(RepoRef::from(input.repository), input.number),
    )
    .await?;
    Ok(flags(&call, issue))
}

async fn lock_issue(call: ToolCall, input: LockIssueInput) -> Result<IssueFlags, ToolError> {
    let issue = issues::lock_issue(
        call.ctx(),
        call.actor(),
        issues::IssueRef::new(RepoRef::from(input.repository), input.number),
        input.reason.map(LockReason::from),
    )
    .await?;
    Ok(flags(&call, issue))
}

async fn unlock_issue(call: ToolCall, input: IssueOnlyInput) -> Result<IssueFlags, ToolError> {
    let issue = issues::unlock_issue(
        call.ctx(),
        call.actor(),
        issues::IssueRef::new(RepoRef::from(input.repository), input.number),
    )
    .await?;
    Ok(flags(&call, issue))
}

async fn set_due_date(call: ToolCall, input: SetDueDateInput) -> Result<IssueFlags, ToolError> {
    let due = match (input.due_at, input.clear) {
        (Some(_), true) => return Err(ToolError::invalid("clear", codes::INVALID)),
        (None, false) => return Err(ToolError::invalid("due_at", codes::REQUIRED)),
        (None, true) => None,
        (Some(text), false) => Some(
            text.parse::<Timestamp>()
                .map_err(|_| ToolError::invalid("due_at", codes::INVALID))?,
        ),
    };
    let issue = issues::set_due_date(
        call.ctx(),
        call.actor(),
        issues::IssueRef::new(RepoRef::from(input.repository), input.number),
        due,
    )
    .await?;
    Ok(flags(&call, issue))
}

// ---------------------------------------------------------------------------------------------------
// Organization labels

/// Input of `list_org_labels`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListOrgLabelsInput {
    /// The organization, by name or id.
    pub organization: OrgArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most labels on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `create_org_label`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateOrgLabelInput {
    /// The organization, by name or id.
    pub organization: OrgArg,
    /// The name: 1 to 50 characters. `scope/item` gives it a scope.
    pub name: String,
    /// The colour as `#rrggbb` or `#rgb`.
    pub color: String,
    /// A description of at most 200 characters.
    #[serde(default)]
    pub description: Option<String>,
    /// Exclusive within its scope (the name needs a scope).
    #[serde(default)]
    pub exclusive: Option<bool>,
}

/// Input of `update_org_label`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateOrgLabelInput {
    /// The organization, by name or id.
    pub organization: OrgArg,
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

/// Input of `delete_org_label`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteOrgLabelInput {
    /// The organization, by name or id.
    pub organization: OrgArg,
    /// The label, by name or id.
    pub label: LabelArg,
    /// The label's name, to confirm which label goes. A wrong name changes nothing.
    pub confirm: String,
}

async fn list_org_labels(call: ToolCall, input: ListOrgLabelsInput) -> Result<Listing<LabelView>, ToolError> {
    let org = cove_core::orgs::OrgRef::from(input.organization);
    call.page(
        input.cursor,
        input.limit,
        |page| issues::list_org_labels(call.ctx(), call.actor(), org.clone(), page),
        LabelView::from,
    )
    .await
}

async fn create_org_label(call: ToolCall, input: CreateOrgLabelInput) -> Result<LabelView, ToolError> {
    let label = issues::create_org_label(
        call.ctx(),
        call.actor(),
        CreateOrgLabel {
            org: input.organization.into(),
            name: input.name,
            color: input.color,
            description: input.description.unwrap_or_default(),
            exclusive: input.exclusive.unwrap_or(false),
        },
    )
    .await?;
    Ok(label.into())
}

async fn update_org_label(call: ToolCall, input: UpdateOrgLabelInput) -> Result<LabelView, ToolError> {
    let label = issues::update_org_label(
        call.ctx(),
        call.actor(),
        UpdateOrgLabel {
            org: input.organization.into(),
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

async fn delete_org_label(call: ToolCall, input: DeleteOrgLabelInput) -> Result<IssueDeleted, ToolError> {
    let org = cove_core::orgs::OrgRef::from(input.organization);
    let label = issues::get_org_label(call.ctx(), call.actor(), org.clone(), input.label.into()).await?;
    check_confirm(&input.confirm, &label.name)?;
    issues::delete_org_label(
        call.ctx(),
        call.actor(),
        org,
        cove_core::issues::LabelRef::Organization {
            organization_label: label.id,
        },
    )
    .await?;
    Ok(IssueDeleted {
        message: format!(
            "Organization label {} is deleted and taken off its issues. create_org_label makes a new one.",
            label.name
        ),
    })
}
