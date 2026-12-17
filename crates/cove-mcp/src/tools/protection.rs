//! The `protection` toolset: protected branches and tags (E11.20).
//!
//! The rules (precedence, who is bound, what a merge needs) are in `cove_core::protection` and
//! `cove_core::pulls`; the tools translate. Patterns, context names and the names in the lists are texts of
//! other people and come back as delimited data.

use cove_core::ProtectionRuleId;
use cove_core::issues::IssueRef;
use cove_core::protection::{
    self, AllowList, AllowRole, Allowed, CreateProtectionRule, ListProtectionRules, ProtectionRule,
    PushAction, RuleKind, UpdateProtectionRule,
};
use cove_core::pulls::{self, MergeBlocker};
use cove_core::repos::RepoRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_REPO: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_REPO: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

macro_rules! spec {
    ($ident:ident, $name:literal, $title:literal, $desc:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $ident: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $desc,
            toolset: "protection",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    LIST_PROTECTION_RULES,
    "list_protection_rules",
    "List protection rules",
    "List the protection rules of a repository's branches and tags, oldest first, one page at a time, with who may push and merge. Needs administrator access to the repository. When several rules match a name the most specific governs: a pattern without wildcards, then the longer literal part, then the older rule.",
    Effect::Read,
    READ_REPO
);
spec!(
    CREATE_PROTECTION_RULE,
    "create_protection_rule",
    "Create a protection rule",
    "Protect the branches or tags matching `pattern` (`*` in one path segment, `**` across segments, `?` one character). Branch rules: `restrict_push` or `require_pull_request` limit direct pushes to `push_allow` (users, teams, roles write or admin); force pushes and deletion are refused unless allowed; `required_approvals`, `block_on_changes_requested`, `required_contexts`, `require_up_to_date` and `restrict_merge` with `merge_allow` govern merging. Tag rules: only `push_allow` and administrators create, move or delete. Administrators are exempt unless `enforce_admins`. Needs administrator access.",
    Effect::Write { idempotent: false },
    WRITE_REPO
);
spec!(
    UPDATE_PROTECTION_RULE,
    "update_protection_rule",
    "Change a protection rule",
    "Change a protection rule by id: pattern and any of the settings of create_protection_rule; what is not given stays, a list that is given replaces the list. Needs administrator access.",
    Effect::Write { idempotent: true },
    WRITE_REPO
);
spec!(
    DELETE_PROTECTION_RULE,
    "delete_protection_rule",
    "Delete a protection rule",
    "Delete a protection rule: what it matched is open to the repository's normal permissions from then on. Give confirm with the rule's pattern. Needs administrator access.",
    Effect::Destructive { idempotent: false },
    WRITE_REPO
);
spec!(
    EXPLAIN_PROTECTION,
    "explain_protection",
    "Explain why a change would be refused",
    "Explain what the protection rules say, for you, without changing anything. Either `reference` (`refs/heads/main`, `refs/tags/v1`) with `action` (create, update, force_update, delete): whether a push or service change would be refused, with the code and the rule. Or `pull` (a pull request number): the blockers of merging it now (merge_restricted, approvals_required, changes_requested, status_missing, status_failed, status_pending, not_up_to_date) and whether you could override them as an administrator. Needs read access.",
    Effect::Read,
    READ_REPO
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_PROTECTION_RULES, list_protection_rules)
        .add(CREATE_PROTECTION_RULE, create_protection_rule)
        .add(UPDATE_PROTECTION_RULE, update_protection_rule)
        .add(DELETE_PROTECTION_RULE, delete_protection_rule)
        .add(EXPLAIN_PROTECTION, explain_protection);
}

/// What a rule protects.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KindArg {
    /// Branches.
    Branch,
    /// Tags.
    Tag,
}

impl From<KindArg> for RuleKind {
    fn from(kind: KindArg) -> RuleKind {
        match kind {
            KindArg::Branch => RuleKind::Branch,
            KindArg::Tag => RuleKind::Tag,
        }
    }
}

/// A role in a list.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoleArg {
    /// Everyone who may write to the repository.
    Write,
    /// The administrators of the repository.
    Admin,
}

/// A list of who may push or merge.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArg {
    /// User names.
    #[serde(default)]
    pub users: Vec<String>,
    /// Names of teams of the organization that owns the repository.
    #[serde(default)]
    pub teams: Vec<String>,
    /// Roles: `write` (everyone who may write) or `admin`.
    #[serde(default)]
    pub roles: Vec<RoleArg>,
}

impl From<ListArg> for AllowList {
    fn from(list: ListArg) -> AllowList {
        AllowList {
            users: list.users,
            teams: list.teams,
            roles: list
                .roles
                .into_iter()
                .map(|r| match r {
                    RoleArg::Write => AllowRole::Write,
                    RoleArg::Admin => AllowRole::Admin,
                })
                .collect(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Input of `list_protection_rules`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Only branch rules or only tag rules.
    #[serde(default)]
    pub kind: Option<KindArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most rules on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `create_protection_rule`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// `branch` or `tag`.
    pub kind: KindArg,
    /// The glob of the names.
    pub pattern: String,
    /// Only `push_allow` pushes directly.
    #[serde(default)]
    pub restrict_push: bool,
    /// Changes arrive through pull requests; direct pushes only for `push_allow`.
    #[serde(default)]
    pub require_pull_request: bool,
    /// Allow force pushes (default: refused).
    #[serde(default)]
    pub allow_force_push: bool,
    /// Allow deleting the branch (default: refused).
    #[serde(default)]
    pub allow_deletion: bool,
    /// Approvals of reviewers who may write that a merge needs, 0 to 20.
    #[serde(default)]
    #[schemars(range(min = 0, max = 20))]
    pub required_approvals: u32,
    /// Approvals about an earlier head of the pull request do not count.
    #[serde(default)]
    pub dismiss_stale_approvals: bool,
    /// A standing change request blocks the merge; default true.
    #[serde(default = "default_true")]
    pub block_on_changes_requested: bool,
    /// Only `merge_allow` merges into the branch.
    #[serde(default)]
    pub restrict_merge: bool,
    /// Patterns of status contexts that must be successful on the head commit (`ci/*`).
    #[serde(default)]
    pub required_contexts: Vec<String>,
    /// The head must contain the tip of the base branch.
    #[serde(default)]
    pub require_up_to_date: bool,
    /// Administrators are bound by the rule as well.
    #[serde(default)]
    pub enforce_admins: bool,
    /// Every group of code owners (CODEOWNERS) that covers a changed file must approve before a merge.
    #[serde(default)]
    pub require_code_owner_reviews: bool,
    /// Every new commit of a push must carry a verified signature (branch rules; see add_signing_key). Checked when the push arrives; pushes with unsigned or unverified commits are refused (signed_commits_required).
    #[serde(default)]
    pub require_signed_commits: bool,
    /// Who may push directly (a tag rule: who may change the tags).
    #[serde(default)]
    pub push_allow: ListArg,
    /// Who may merge when `restrict_merge`.
    #[serde(default)]
    pub merge_allow: ListArg,
}

/// Input of `update_protection_rule`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The rule's id.
    pub rule: i64,
    /// A new pattern.
    #[serde(default)]
    pub pattern: Option<String>,
    /// See create_protection_rule.
    #[serde(default)]
    pub restrict_push: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    pub require_pull_request: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    pub allow_force_push: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    pub allow_deletion: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    #[schemars(range(min = 0, max = 20))]
    pub required_approvals: Option<u32>,
    /// See create_protection_rule.
    #[serde(default)]
    pub dismiss_stale_approvals: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    pub block_on_changes_requested: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    pub restrict_merge: Option<bool>,
    /// Replaces the required contexts.
    #[serde(default)]
    pub required_contexts: Option<Vec<String>>,
    /// See create_protection_rule.
    #[serde(default)]
    pub require_up_to_date: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    pub enforce_admins: Option<bool>,
    /// See create_protection_rule.
    #[serde(default)]
    pub require_code_owner_reviews: Option<bool>,
    pub require_signed_commits: Option<bool>,
    /// Replaces the push list.
    #[serde(default)]
    pub push_allow: Option<ListArg>,
    /// Replaces the merge list.
    #[serde(default)]
    pub merge_allow: Option<ListArg>,
}

/// Input of `delete_protection_rule`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The rule's id.
    pub rule: i64,
    /// The rule's pattern, to confirm which rule is deleted. A wrong value changes nothing.
    pub confirm: String,
}

/// What to do to the reference.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionArg {
    /// Create it.
    Create,
    /// Move it forward, or replace a tag.
    Update,
    /// Move it to a commit that does not contain the old one.
    ForceUpdate,
    /// Delete it.
    Delete,
}

/// Input of `explain_protection`: `reference` with `action`, or `pull`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExplainInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The full name of a reference (`refs/heads/main`, `refs/tags/v1`).
    #[serde(default)]
    pub reference: Option<String>,
    /// What would be done to the reference; default `update`.
    #[serde(default)]
    pub action: Option<ActionArg>,
    /// The number of a pull request: explain merging it now.
    #[serde(default)]
    pub pull: Option<i64>,
}

/// A user or team in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct NamedView {
    /// The id.
    pub id: i64,
    /// The name (user content).
    pub name: Untrusted,
}

/// A list of who may push or merge.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AllowedView {
    /// Users.
    pub users: Vec<NamedView>,
    /// Teams.
    pub teams: Vec<NamedView>,
    /// Roles (`write`, `admin`).
    pub roles: Vec<String>,
}

impl From<Allowed> for AllowedView {
    fn from(list: Allowed) -> Self {
        AllowedView {
            users: list
                .users
                .into_iter()
                .map(|u| NamedView {
                    id: u.id.get(),
                    name: Untrusted::new(u.name),
                })
                .collect(),
            teams: list
                .teams
                .into_iter()
                .map(|t| NamedView {
                    id: t.id.get(),
                    name: Untrusted::new(t.name),
                })
                .collect(),
            roles: list
                .roles
                .into_iter()
                .map(|r| match r {
                    AllowRole::Write => "write".to_owned(),
                    AllowRole::Admin => "admin".to_owned(),
                })
                .collect(),
        }
    }
}

/// A protection rule.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RuleView {
    /// The id.
    pub id: i64,
    /// `branch` or `tag`.
    pub kind: String,
    /// The glob (user content).
    pub pattern: Untrusted,
    /// Only the push list pushes directly.
    pub restrict_push: bool,
    /// Changes arrive through pull requests.
    pub require_pull_request: bool,
    /// Force pushes are allowed.
    pub allow_force_push: bool,
    /// Deletion is allowed.
    pub allow_deletion: bool,
    /// Approvals a merge needs.
    pub required_approvals: u32,
    /// Approvals about an earlier head do not count.
    pub dismiss_stale_approvals: bool,
    /// A standing change request blocks the merge.
    pub block_on_changes_requested: bool,
    /// Only the merge list merges.
    pub restrict_merge: bool,
    /// The patterns of the required status contexts (user content).
    pub required_contexts: Vec<Untrusted>,
    /// The head must contain the base tip.
    pub require_up_to_date: bool,
    /// Administrators are bound as well.
    pub enforce_admins: bool,
    /// Code owners must approve before a merge.
    pub require_code_owner_reviews: bool,
    /// New commits of a push need a verified signature.
    pub require_signed_commits: bool,
    /// Who may push directly.
    pub push_allow: AllowedView,
    /// Who may merge.
    pub merge_allow: AllowedView,
    /// When it was made (RFC 3339, UTC).
    pub created_at: String,
    /// The last change (RFC 3339, UTC).
    pub updated_at: String,
}

impl From<ProtectionRule> for RuleView {
    fn from(r: ProtectionRule) -> Self {
        RuleView {
            id: r.id.get(),
            kind: r.kind.as_str().to_owned(),
            pattern: Untrusted::new(r.pattern),
            restrict_push: r.restrict_push,
            require_pull_request: r.require_pull_request,
            allow_force_push: r.allow_force_push,
            allow_deletion: r.allow_deletion,
            required_approvals: r.required_approvals,
            dismiss_stale_approvals: r.dismiss_stale_approvals,
            block_on_changes_requested: r.block_on_changes_requested,
            restrict_merge: r.restrict_merge,
            required_contexts: r.required_contexts.into_iter().map(Untrusted::new).collect(),
            require_up_to_date: r.require_up_to_date,
            enforce_admins: r.enforce_admins,
            require_code_owner_reviews: r.require_code_owner_reviews,
            require_signed_commits: r.require_signed_commits,
            push_allow: r.push_allow.into(),
            merge_allow: r.merge_allow.into(),
            created_at: r.created_at.to_string(),
            updated_at: r.updated_at.to_string(),
        }
    }
}

impl ToolOutput for RuleView {}

/// The result of `delete_protection_rule`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RuleDeleted {
    /// The id of the deleted rule.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for RuleDeleted {}

/// One thing that stops a merge.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BlockerView {
    /// `merge_restricted`, `approvals_required`, `changes_requested`, `status_missing`, `status_failed`,
    /// `status_pending` or `not_up_to_date`.
    pub code: String,
    /// The context of a status blocker (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<Untrusted>,
    /// The state of a failed or pending status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Approvals that count now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub have: Option<u32>,
    /// Approvals needed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub need: Option<u32>,
    /// Standing change requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    /// For `code_owner_review_required`: the owners (user names and `organization/team`) of the groups that
    /// wait, at most 10.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
}

impl From<&MergeBlocker> for BlockerView {
    fn from(b: &MergeBlocker) -> Self {
        let mut view = BlockerView {
            code: b.code().to_owned(),
            context: None,
            state: None,
            have: None,
            need: None,
            count: None,
            owners: Vec::new(),
        };
        match b {
            MergeBlocker::ApprovalsRequired { have, need } => {
                view.have = Some(*have);
                view.need = Some(*need);
            }
            MergeBlocker::ChangesRequested { count } => view.count = Some(*count),
            MergeBlocker::CodeOwnerReviewRequired { groups, owners } => {
                view.count = Some(*groups);
                view.owners.clone_from(owners);
            }
            MergeBlocker::StatusMissing { context } => view.context = Some(Untrusted::new(context.clone())),
            MergeBlocker::StatusFailed { context, state }
            | MergeBlocker::StatusPending { context, state } => {
                view.context = Some(Untrusted::new(context.clone()));
                view.state = Some(state.clone());
            }
            _ => {}
        }
        view
    }
}

/// The result of `explain_protection`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Explained {
    /// `push` (a change of a reference) or `merge`.
    pub operation: &'static str,
    /// The change or merge passes the protection rules.
    pub allowed: bool,
    /// A rule governs the reference or the base branch.
    pub protected: bool,
    /// The code of the refusal of a push (`push_restricted`, `pull_request_required`,
    /// `force_push_blocked`, `deletion_blocked`, `protected_tag`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// The rule that decided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<i64>,
    /// Its pattern (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<Untrusted>,
    /// What stops a merge.
    pub blockers: Vec<BlockerView>,
    /// For a merge: you could merge past the blockers with override_protection (an administrator the rule
    /// does not bind).
    pub may_override: bool,
}

impl ToolOutput for Explained {}

async fn list_protection_rules(call: ToolCall, input: ListInput) -> Result<Listing<RuleView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    let kind = input.kind.map(RuleKind::from);
    call.page(
        input.cursor,
        input.limit,
        |page| {
            protection::list_protection_rules(
                call.ctx(),
                call.actor(),
                ListProtectionRules {
                    repo: repo.clone(),
                    kind,
                    page,
                },
            )
        },
        RuleView::from,
    )
    .await
}

async fn create_protection_rule(call: ToolCall, input: CreateInput) -> Result<RuleView, ToolError> {
    let mut rule = CreateProtectionRule::new(input.repository.into(), input.kind.into(), input.pattern);
    rule.restrict_push = input.restrict_push;
    rule.require_pull_request = input.require_pull_request;
    rule.allow_force_push = input.allow_force_push;
    rule.allow_deletion = input.allow_deletion;
    rule.required_approvals = input.required_approvals;
    rule.dismiss_stale_approvals = input.dismiss_stale_approvals;
    rule.block_on_changes_requested = input.block_on_changes_requested;
    rule.restrict_merge = input.restrict_merge;
    rule.required_contexts = input.required_contexts;
    rule.require_up_to_date = input.require_up_to_date;
    rule.enforce_admins = input.enforce_admins;
    rule.require_code_owner_reviews = input.require_code_owner_reviews;
    rule.require_signed_commits = input.require_signed_commits;
    rule.push_allow = input.push_allow.into();
    rule.merge_allow = input.merge_allow.into();
    Ok(protection::create_protection_rule(call.ctx(), call.actor(), rule)
        .await?
        .into())
}

async fn update_protection_rule(call: ToolCall, input: UpdateInput) -> Result<RuleView, ToolError> {
    let update = UpdateProtectionRule {
        repo: Some(input.repository.into()),
        rule: Some(ProtectionRuleId::new(input.rule)),
        pattern: input.pattern,
        restrict_push: input.restrict_push,
        require_pull_request: input.require_pull_request,
        allow_force_push: input.allow_force_push,
        allow_deletion: input.allow_deletion,
        required_approvals: input.required_approvals,
        dismiss_stale_approvals: input.dismiss_stale_approvals,
        block_on_changes_requested: input.block_on_changes_requested,
        restrict_merge: input.restrict_merge,
        required_contexts: input.required_contexts,
        require_up_to_date: input.require_up_to_date,
        enforce_admins: input.enforce_admins,
        require_code_owner_reviews: input.require_code_owner_reviews,
        require_signed_commits: input.require_signed_commits,
        push_allow: input.push_allow.map(AllowList::from),
        merge_allow: input.merge_allow.map(AllowList::from),
    };
    Ok(
        protection::update_protection_rule(call.ctx(), call.actor(), update)
            .await?
            .into(),
    )
}

async fn delete_protection_rule(call: ToolCall, input: DeleteInput) -> Result<RuleDeleted, ToolError> {
    let repo = RepoRef::from(input.repository);
    let id = ProtectionRuleId::new(input.rule);
    // NotFound for a rule that is not there (or not the actor's to see), before the confirmation says anything.
    let rule = protection::get_protection_rule(call.ctx(), call.actor(), repo.clone(), id).await?;
    check_confirm(&input.confirm, &rule.pattern)?;
    protection::delete_protection_rule(call.ctx(), call.actor(), repo, id).await?;
    Ok(RuleDeleted {
        id: id.get(),
        message: "The rule is deleted; what it matched is open to the repository's normal permissions."
            .to_owned(),
    })
}

async fn explain_protection(call: ToolCall, input: ExplainInput) -> Result<Explained, ToolError> {
    let repo = RepoRef::from(input.repository);
    match (input.reference, input.pull) {
        (Some(reference), None) => {
            let action = match input.action.unwrap_or(ActionArg::Update) {
                ActionArg::Create => PushAction::Create,
                ActionArg::Update => PushAction::Update,
                ActionArg::ForceUpdate => PushAction::ForceUpdate,
                ActionArg::Delete => PushAction::Delete,
            };
            let found =
                protection::explain_ref_change(call.ctx(), call.actor(), repo, &reference, action).await?;
            Ok(Explained {
                operation: "push",
                allowed: found.allowed,
                protected: found.protected,
                refusal: found.refusal.as_ref().map(|r| r.code.to_owned()),
                rule: found.refusal.as_ref().map(|r| r.rule.get()),
                pattern: found.refusal.map(|r| Untrusted::new(r.pattern)),
                blockers: Vec::new(),
                may_override: false,
            })
        }
        (None, Some(number)) => {
            let found = pulls::explain_merge(call.ctx(), call.actor(), IssueRef::new(repo, number)).await?;
            Ok(Explained {
                operation: "merge",
                allowed: found.blockers.is_empty(),
                protected: found.rule.is_some(),
                refusal: None,
                rule: found.rule.map(|r| r.get()),
                pattern: found.pattern.map(Untrusted::new),
                blockers: found.blockers.iter().map(BlockerView::from).collect(),
                may_override: found.may_override,
            })
        }
        _ => Err(ToolError::invalid("reference", cove_core::codes::INVALID)),
    }
}
