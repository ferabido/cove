//! Further tools of the `pulls` toolset (M42, E11.28 to E11.35): auto-merge, code owners, suggested changes,
//! revert and cherry-pick, maintainer edits, merge message templates and conflict resolution. The rules are in
//! `cove_core::pulls`; the tools translate.

use cove_core::pulls::{self, AutoMerge, AutoMergeOutcome, ScheduleAutoMerge};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::code_write::{FileChangeInput, PathConflictView};
use crate::tools::pulls::{PullRefInput, PullView, StyleArg, is_false, pull_ref, tool_error, view};
use crate::tools::shared::RepositoryArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// The most bytes of a message in a result.
const TEXT_BYTES: usize = 1_000;

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "pulls_advanced",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    ENABLE_AUTO_MERGE,
    "enable_auto_merge",
    "Merge a pull request when it is ready",
    "Schedule the merge of an open pull request for the moment every requirement of the base branch's protection rule is met (approvals, checks, changes requested, up to date). It is merged at once when nothing is in the way. The merge uses your permissions. A new push to the head branch cancels the schedule unless keep_on_push is set; a merge that conflicts cancels it. style, title, message and delete_branch are those of merge_pull_request. Read the state with get_auto_merge, cancel with cancel_auto_merge.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    CANCEL_AUTO_MERGE,
    "cancel_auto_merge",
    "Cancel auto-merge",
    "Take the scheduled merge off a pull request. Needs write access. Cancelling a pull request that has none changes nothing.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    GET_AUTO_MERGE,
    "get_auto_merge",
    "Get the auto-merge of a pull request",
    "Whether a pull request is scheduled to be merged when ready: who scheduled it, the style, and what the last attempt found in the way (blocker: approvals_required, status_pending, draft, ...).",
    Effect::Read,
    READ_SCOPES
);

spec!(
    GET_CODE_OWNERS,
    "get_code_owners",
    "Get the code owners of a pull request",
    "Read the CODEOWNERS file of the base branch (CODEOWNERS, docs/CODEOWNERS or .gitea/CODEOWNERS; Gitea syntax: a regular expression for the whole path, ! negates, @user and @organization/team) and list, for the files the pull request changes, the groups of owners: the rule, its owners, the files it covers (first 20) and its state (approved by someone, waiting, exempt when the author owns it alone). Every rule that applies adds its owners. A branch rule with require_code_owner_reviews blocks the merge while a group waits (blocker code_owner_review_required).",
    Effect::Read,
    READ_SCOPES
);
spec!(
    REQUEST_CODE_OWNER_REVIEWS,
    "request_code_owner_reviews",
    "Ask the code owners to review",
    "Ask the owners of the groups that still wait to review the pull request (users and teams, as request_reviewers does). Owners who reviewed or were asked already, and the author, are skipped. This happens automatically when a pull request is opened or its head moves; use the tool after the CODEOWNERS file changed. Needs to be the author or a writer.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

spec!(
    APPLY_SUGGESTIONS,
    "apply_suggestions",
    "Apply suggested changes",
    "Apply the suggestions of review comments (a ```suggestion block in the comment replaces the lines the thread is about) in ONE commit on the head branch, authored by you. Needs write access to the head branch. Only published comments of threads that are not outdated and refer to the current head apply; overlapping suggestions and a head that moved are refused and nothing is committed. Read comment ids from list_review_threads (comments with suggestion true).",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);

spec!(
    CHERRY_PICK_COMMIT,
    "cherry_pick_commit",
    "Cherry-pick a commit onto a branch",
    "Apply the changes of a commit on the tip of a branch (onto, default: the default branch) and store the result as a NEW branch with one commit; by default a pull request is opened for it (open_pull_request). Nothing existing moves. A merge commit needs mainline (the parent, from 1, the changes are measured against). Conflicts come back as status conflict with the files and change nothing. Needs write access.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    REVERT_COMMIT,
    "revert_commit",
    "Revert a commit on a branch",
    "Undo the changes of a commit on the tip of a branch (onto, default: the default branch) as a NEW branch with one commit and, by default, a pull request. A merge commit needs mainline. status conflict lists the files and changes nothing; nothing_to_commit means the branch does not have the change. Needs write access.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    REVERT_PULL_REQUEST,
    "revert_pull_request",
    "Revert a merged pull request",
    "Undo a merged pull request (any merge style) on its base branch or on onto, as a new branch and a pull request that says what it reverts. status conflict lists the files. Needs write access.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);

spec!(
    PROPOSE_CHANGE,
    "propose_change",
    "Propose a change as a pull request",
    "Commit file changes (the shapes of commit_files) to a NEW branch patch-<n> and open a pull request for them. With write access the branch is made in the repository; without it, in your own fork, which is made when you have none and brought up to date with the repository first (fork_diverged when its branch has commits of its own the repository lacks), and the pull request comes from the fork with maintainer edits allowed. Stale expected_blob values are status conflict and change nothing. branch is the base branch (default: the default branch).",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    SET_MAINTAINER_EDITS,
    "set_maintainer_edits",
    "Allow or forbid maintainer edits",
    "For a pull request from a fork: allow (default for new ones) or forbid people with write access to the base repository to commit and push to its head branch in the fork. Only the author or a writer of the fork may change it. Pull requests inside one repository have nothing to switch.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

spec!(
    GET_MERGE_CONFLICTS,
    "get_merge_conflicts",
    "List the conflicts of a pull request",
    "Merge the base into the head of an open pull request (inside one repository) in memory and list the conflicted files: the ancestor's, the head's and the base's text, the merge's attempt with conflict markers (each up to 64 KiB). Pass head as expected_head to resolve_conflicts. up_to_date means nothing conflicts.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    RESOLVE_CONFLICTS,
    "resolve_conflicts",
    "Resolve the conflicts of a pull request",
    "Commit a merge of the base into the head branch with one resolution for EVERY conflicted file: choice head (keep the head's text; a deleted file stays deleted), base, or content (the full text). Without a resolution for each file, or with one for a file that does not conflict, nothing happens (unresolved_conflicts). Pass expected_head from get_merge_conflicts (head_changed otherwise). Needs write access.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(ENABLE_AUTO_MERGE, enable_auto_merge)
        .add(CANCEL_AUTO_MERGE, cancel_auto_merge)
        .add(GET_AUTO_MERGE, get_auto_merge)
        .add(APPLY_SUGGESTIONS, apply_suggestions)
        .add(PROPOSE_CHANGE, propose_change)
        .add(SET_MAINTAINER_EDITS, set_maintainer_edits)
        .add(GET_MERGE_CONFLICTS, get_merge_conflicts)
        .add(RESOLVE_CONFLICTS, resolve_conflicts)
        .add(CHERRY_PICK_COMMIT, cherry_pick_commit)
        .add(REVERT_COMMIT, revert_commit)
        .add(REVERT_PULL_REQUEST, revert_pull_request)
        .add(GET_CODE_OWNERS, get_code_owners)
        .add(REQUEST_CODE_OWNER_REVIEWS, request_code_owner_reviews);
}

// ---------------------------------------------------------------------------------------------------
// Auto-merge (E11.28)

/// A schedule.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AutoMergeView {
    /// The pull request's number.
    pub number: i64,
    /// Who scheduled it; the merge uses their permissions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_by: Option<String>,
    /// The style (`merge`, `squash`, `rebase`, `fast_forward_only`); absent: the repository's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<&'static str>,
    /// The subject line of the merge commit, when set (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Untrusted>,
    /// Delete the head branch with the merge.
    #[serde(skip_serializing_if = "is_false")]
    pub delete_branch: bool,
    /// A push to the head branch keeps the schedule.
    #[serde(skip_serializing_if = "is_false")]
    pub keep_on_push: bool,
    /// The head commit the schedule follows.
    pub head_commit: String,
    /// When it was scheduled (RFC 3339, UTC).
    pub created_at: String,
    /// What the last attempt found in the way: the code of the first blocker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    /// When the last attempt was (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt: Option<String>,
}

impl From<AutoMerge> for AutoMergeView {
    fn from(auto: AutoMerge) -> Self {
        Self {
            number: auto.number,
            scheduled_by: auto.scheduled_by,
            style: auto.style.map(|s| s.as_str()),
            title: auto.title.as_deref().map(|t| Untrusted::bounded(t, TEXT_BYTES)),
            delete_branch: auto.delete_branch,
            keep_on_push: auto.keep_on_push,
            head_commit: auto.head_commit,
            created_at: auto.created_at.to_string(),
            blocker: auto.blocker,
            last_attempt: auto.last_attempt.map(|t| t.to_string()),
        }
    }
}

/// Input of `enable_auto_merge`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnableAutoMergeInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// `merge`, `squash`, `rebase` or `fast_forward_only`; the repository's default when omitted.
    #[serde(default)]
    pub style: Option<StyleArg>,
    /// Replaces the subject line of a merge or squash commit.
    #[serde(default)]
    pub title: Option<String>,
    /// Replaces the body of a merge or squash commit.
    #[serde(default)]
    pub message: Option<String>,
    /// Delete the head branch with the merge.
    #[serde(default)]
    pub delete_branch: bool,
    /// A push to the head branch does not cancel the schedule.
    #[serde(default)]
    pub keep_on_push: bool,
}

/// The result of `enable_auto_merge`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct EnableAutoMergeOutput {
    /// `scheduled`: it is merged when ready; `merged`: nothing was in the way, it is merged.
    pub status: &'static str,
    /// What happened and what to do next.
    pub message: String,
    /// When scheduled: the schedule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge: Option<AutoMergeView>,
    /// When merged: the pull request as it is now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullView>,
    /// When merged: the commit that is the tip of the base branch now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

impl ToolOutput for EnableAutoMergeOutput {}

async fn enable_auto_merge(
    call: ToolCall,
    input: EnableAutoMergeInput,
) -> Result<EnableAutoMergeOutput, ToolError> {
    let outcome = pulls::schedule_auto_merge(
        call.ctx(),
        call.actor(),
        ScheduleAutoMerge {
            pull: pull_ref(input.repository, input.number),
            style: input.style.map(Into::into),
            title: input.title,
            message: input.message,
            delete_branch: input.delete_branch,
            keep_on_push: input.keep_on_push,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(match outcome {
        AutoMergeOutcome::Scheduled(auto) => EnableAutoMergeOutput {
            status: "scheduled",
            message: "The pull request is merged as soon as every requirement is met (see blocker)."
                .to_owned(),
            auto_merge: Some((*auto).into()),
            pull_request: None,
            commit: None,
        },
        AutoMergeOutcome::Merged(done) => {
            let done = *done;
            EnableAutoMergeOutput {
                status: "merged",
                message: format!(
                    "Nothing was in the way: merged with style {}.",
                    done.style.as_str()
                ),
                auto_merge: None,
                commit: Some(done.commit),
                pull_request: Some(view(&call, done.pull).await?),
            }
        }
        _ => return Err(ToolError::internal()),
    })
}

/// The result of `cancel_auto_merge`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CancelAutoMergeOutput {
    /// There was a schedule and it is gone now.
    pub cancelled: bool,
}

impl ToolOutput for CancelAutoMergeOutput {}

async fn cancel_auto_merge(call: ToolCall, input: PullRefInput) -> Result<CancelAutoMergeOutput, ToolError> {
    let cancelled =
        pulls::cancel_auto_merge(call.ctx(), call.actor(), pull_ref(input.repository, input.number))
            .await
            .map_err(tool_error)?;
    Ok(CancelAutoMergeOutput { cancelled })
}

/// The result of `get_auto_merge`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GetAutoMergeOutput {
    /// The pull request is scheduled.
    pub scheduled: bool,
    /// The schedule, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge: Option<AutoMergeView>,
}

impl ToolOutput for GetAutoMergeOutput {}

async fn get_auto_merge(call: ToolCall, input: PullRefInput) -> Result<GetAutoMergeOutput, ToolError> {
    let auto = pulls::get_auto_merge(call.ctx(), call.actor(), pull_ref(input.repository, input.number))
        .await
        .map_err(tool_error)?;
    Ok(GetAutoMergeOutput {
        scheduled: auto.is_some(),
        auto_merge: auto.map(Into::into),
    })
}

// ---------------------------------------------------------------------------------------------------
// Code owners (E11.29)

/// A group of owners that covers changed files.
#[derive(Debug, Serialize, JsonSchema)]
pub struct OwnerGroupView {
    /// The line of the rule in the file.
    pub line: usize,
    /// The pattern (a leading `!` for a negated rule); user content.
    pub pattern: Untrusted,
    /// The users that own the files (lower-case names).
    pub users: Vec<String>,
    /// The teams that own them, as `organization/team`.
    pub teams: Vec<String>,
    /// The first changed files the rule covers; user content.
    pub files: Vec<Untrusted>,
    /// How many changed files the rule covers.
    pub file_count: usize,
    /// `approved` (see approved_by), `waiting` or `exempt` (the author owns the files alone).
    pub state: &'static str,
    /// For `approved`: who approved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
}

/// The result of `get_code_owners`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CodeOwnersOutput {
    /// The file the rules come from; absent when the base branch has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The groups, in file order.
    pub groups: Vec<OwnerGroupView>,
    /// Lines of the file that were skipped: `{line, code}` with code `no_owner`, `invalid_pattern`,
    /// `too_long` or `too_many_rules`.
    pub problems: Vec<ProblemView>,
    /// The files the pull request changes.
    pub files_total: usize,
    /// How many of them some group covers.
    pub files_covered: usize,
}

/// A skipped line of the CODEOWNERS file.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProblemView {
    /// The line (from 1).
    pub line: usize,
    /// Why it was skipped.
    pub code: &'static str,
}

impl ToolOutput for CodeOwnersOutput {}

async fn get_code_owners(call: ToolCall, input: PullRefInput) -> Result<CodeOwnersOutput, ToolError> {
    let found = pulls::get_code_owners(call.ctx(), call.actor(), pull_ref(input.repository, input.number))
        .await
        .map_err(tool_error)?;
    Ok(CodeOwnersOutput {
        file: found.file,
        groups: found
            .groups
            .into_iter()
            .map(|g| {
                let (state, approved_by) = match g.state {
                    pulls::GroupState::Approved { by } => ("approved", Some(by)),
                    pulls::GroupState::Waiting => ("waiting", None),
                    _ => ("exempt", None),
                };
                OwnerGroupView {
                    line: g.line,
                    pattern: Untrusted::bounded(&g.pattern, TEXT_BYTES),
                    users: g.users,
                    teams: g.teams,
                    files: g
                        .files
                        .iter()
                        .map(|f| Untrusted::bounded(f, TEXT_BYTES))
                        .collect(),
                    file_count: g.file_count,
                    state,
                    approved_by,
                }
            })
            .collect(),
        problems: found
            .problems
            .into_iter()
            .map(|p| ProblemView {
                line: p.line,
                code: p.code,
            })
            .collect(),
        files_total: found.files_total,
        files_covered: found.files_covered,
    })
}

/// The result of `request_code_owner_reviews`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RequestedOwnersOutput {
    /// The users that were asked.
    pub users: Vec<String>,
    /// The teams that were asked, as `organization/team`.
    pub teams: Vec<String>,
}

impl ToolOutput for RequestedOwnersOutput {}

async fn request_code_owner_reviews(
    call: ToolCall,
    input: PullRefInput,
) -> Result<RequestedOwnersOutput, ToolError> {
    let asked =
        pulls::request_code_owner_reviews(call.ctx(), call.actor(), pull_ref(input.repository, input.number))
            .await
            .map_err(tool_error)?;
    Ok(RequestedOwnersOutput {
        users: asked.users,
        teams: asked.teams,
    })
}

// ---------------------------------------------------------------------------------------------------
// Suggested changes (E11.30)

/// Input of `apply_suggestions`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApplySuggestionsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number.
    pub number: i64,
    /// The ids of the comments whose suggestions are applied (1 to 100).
    pub comment_ids: Vec<i64>,
    /// The commit message; default `Apply suggestion` or `Apply suggestions from code review`.
    #[serde(default)]
    pub message: Option<String>,
}

/// The result of `apply_suggestions`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ApplySuggestionsOutput {
    /// The new head commit.
    pub commit: String,
    /// How many suggestions were applied.
    pub applied: usize,
    /// The files that changed.
    pub files: Vec<String>,
}

impl ToolOutput for ApplySuggestionsOutput {}

async fn apply_suggestions(
    call: ToolCall,
    input: ApplySuggestionsInput,
) -> Result<ApplySuggestionsOutput, ToolError> {
    let done = pulls::apply_suggestions(
        call.ctx(),
        call.actor(),
        pulls::ApplySuggestions {
            pull: pull_ref(input.repository, input.number),
            comments: input
                .comment_ids
                .into_iter()
                .map(cove_core::ReviewCommentId::new)
                .collect(),
            message: input.message,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(ApplySuggestionsOutput {
        commit: done.commit,
        applied: done.applied,
        files: done.files,
    })
}

// ---------------------------------------------------------------------------------------------------
// Revert and cherry-pick (E11.31)

/// Input of `cherry_pick_commit` and `revert_commit`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PickInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The commit: a hexadecimal id or a name that resolves to a commit.
    pub commit: String,
    /// The branch the change is applied on; default: the default branch.
    #[serde(default)]
    pub onto: Option<String>,
    /// The name of the new branch; default `cherry-pick-<7 hex>-<onto>` / `revert-<7 hex>-<onto>`.
    #[serde(default)]
    pub new_branch: Option<String>,
    /// For a merge commit: the parent (from 1) the changes are measured against.
    #[serde(default)]
    pub mainline: Option<u32>,
    /// Open a pull request for the new branch (default true).
    #[serde(default = "pick_default_true")]
    pub open_pull_request: bool,
    /// The title of the commit and the pull request.
    #[serde(default)]
    pub title: Option<String>,
    /// The body of the pull request.
    #[serde(default)]
    pub body: Option<String>,
}

fn pick_default_true() -> bool {
    true
}

/// Input of `revert_pull_request`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct RevertPullInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The merged pull request's number.
    pub number: i64,
    /// The branch the revert is applied on; default: the pull request's base branch.
    #[serde(default)]
    pub onto: Option<String>,
    /// The name of the new branch.
    #[serde(default)]
    pub new_branch: Option<String>,
}

/// The result of a pick or revert.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PickOutput {
    /// `picked` or `conflict` (nothing was made).
    pub status: &'static str,
    /// What happened and what to do.
    pub message: String,
    /// The new branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The branch the change is based on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onto: Option<String>,
    /// The new commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The pull request that was opened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullView>,
    /// For `conflict`: the files that conflict (at most 30).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
}

impl ToolOutput for PickOutput {}

async fn pick_output(call: &ToolCall, outcome: pulls::PickOutcome) -> Result<PickOutput, ToolError> {
    Ok(match outcome {
        pulls::PickOutcome::Picked(done) => {
            let pull = match done.pull_request.clone() {
                Some(pull) => Some(view(call, pull).await?),
                None => None,
            };
            PickOutput {
                status: "picked",
                message: format!("Branch {} was made on top of {}.", done.branch, done.onto),
                branch: Some(done.branch),
                onto: Some(done.onto),
                commit: Some(done.commit),
                pull_request: pull,
                conflicts: Vec::new(),
            }
        }
        _ => {
            let (files, _) = match outcome {
                pulls::PickOutcome::Conflicts { files, total } => (files, total),
                _ => (Vec::new(), 0),
            };
            PickOutput {
                status: "conflict",
                message: "The change conflicts with the branch; nothing was made. Apply it by hand on a branch (commit_files) instead.".to_owned(),
                branch: None,
                onto: None,
                commit: None,
                pull_request: None,
                conflicts: files.into_iter().take(30).collect(),
            }
        }
    })
}

fn pick_of(input: PickInput, kind: pulls::PickKind) -> pulls::PickCommit {
    pulls::PickCommit {
        repo: input.repository.into(),
        commit: input.commit,
        kind,
        onto: input.onto,
        new_branch: input.new_branch,
        mainline: input.mainline,
        open_pull_request: input.open_pull_request,
        title: input.title,
        body: input.body,
    }
}

async fn cherry_pick_commit(call: ToolCall, input: PickInput) -> Result<PickOutput, ToolError> {
    let outcome = pulls::pick_commit(
        call.ctx(),
        call.actor(),
        pick_of(input, pulls::PickKind::CherryPick),
    )
    .await
    .map_err(tool_error)?;
    pick_output(&call, outcome).await
}

async fn revert_commit(call: ToolCall, input: PickInput) -> Result<PickOutput, ToolError> {
    let outcome = pulls::pick_commit(call.ctx(), call.actor(), pick_of(input, pulls::PickKind::Revert))
        .await
        .map_err(tool_error)?;
    pick_output(&call, outcome).await
}

async fn revert_pull_request(call: ToolCall, input: RevertPullInput) -> Result<PickOutput, ToolError> {
    let outcome = pulls::revert_pull_request(
        call.ctx(),
        call.actor(),
        pulls::RevertPullRequest {
            pull: pull_ref(input.repository, input.number),
            onto: input.onto,
            new_branch: input.new_branch,
        },
    )
    .await
    .map_err(tool_error)?;
    pick_output(&call, outcome).await
}

// ---------------------------------------------------------------------------------------------------
// Maintainer edits and edit-by-fork (E11.32)

/// Input of `propose_change`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProposeChangeInput {
    /// The repository the change is for: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The branch the change is based on and merged into; default the default branch.
    #[serde(default)]
    pub branch: Option<String>,
    /// The name of the new branch; default `patch-N`.
    #[serde(default)]
    pub new_branch: Option<String>,
    /// The commit message.
    pub message: String,
    /// The changes, as in commit_files; a path appears once. 1 to 1000.
    pub files: Vec<FileChangeInput>,
    /// The title of the pull request; default the first line of the message.
    #[serde(default)]
    pub title: Option<String>,
    /// The body of the pull request.
    #[serde(default)]
    pub body: Option<String>,
}

/// The result of `propose_change`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProposeChangeOutput {
    /// `proposed` or `conflict` (nothing was committed).
    pub status: &'static str,
    /// What happened and what to do.
    pub message: String,
    /// The new branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The fork the branch is in, `owner/name`; absent when it is in the repository itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork: Option<String>,
    /// The pull request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullView>,
    /// For `conflict`: the paths that do not fit.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<PathConflictView>,
}

impl ToolOutput for ProposeChangeOutput {}

async fn propose_change(call: ToolCall, input: ProposeChangeInput) -> Result<ProposeChangeOutput, ToolError> {
    let files = input
        .files
        .into_iter()
        .map(FileChangeInput::into_op)
        .collect::<Result<Vec<_>, _>>()?;
    let outcome = pulls::propose_change(
        call.ctx(),
        call.actor(),
        pulls::ProposeChange {
            repo: input.repository.into(),
            branch: input.branch,
            new_branch: input.new_branch,
            files,
            message: input.message,
            title: input.title,
            body: input.body,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(match outcome {
        pulls::ProposeOutcome::Proposed(done) => ProposeChangeOutput {
            status: "proposed",
            message: format!(
                "Branch {} {}and a pull request were made.",
                done.branch,
                done.fork
                    .as_ref()
                    .map_or_else(String::new, |f| format!("in the fork {f} "))
            ),
            branch: Some(done.branch),
            commit: Some(done.commit),
            fork: done.fork,
            pull_request: Some(view(&call, done.pull_request).await?),
            conflicts: Vec::new(),
        },
        other => {
            let list = match other {
                pulls::ProposeOutcome::Conflicts(list) => list,
                _ => Vec::new(),
            };
            ProposeChangeOutput {
            status: "conflict",
            message: "Nothing was committed: the listed paths do not fit. Read the files again, fix the changes and call again.".to_owned(),
            branch: None,
            commit: None,
            fork: None,
            pull_request: None,
            conflicts: list
                .into_iter()
                .map(|c| PathConflictView {
                    path: c.path,
                    reason: serde_json::to_value(c.reason)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    actual_blob: c.actual_blob,
                })
                .collect(),
            }
        }
    })
}

/// Input of `set_maintainer_edits`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetMaintainerEditsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number.
    pub number: i64,
    /// Allow (true) or forbid (false).
    pub allow: bool,
}

async fn set_maintainer_edits(call: ToolCall, input: SetMaintainerEditsInput) -> Result<PullView, ToolError> {
    let pull = pulls::set_maintainer_edits(
        call.ctx(),
        call.actor(),
        pull_ref(input.repository, input.number),
        input.allow,
    )
    .await
    .map_err(tool_error)?;
    view(&call, pull).await
}

// ---------------------------------------------------------------------------------------------------
// Conflict resolution (E11.35)

/// The most bytes of one side returned.
const SIDE_BYTES: usize = 64 * 1024;

/// One conflicted file.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ConflictFileView {
    /// The path.
    pub path: String,
    /// Binary or too large to show: only head and base can be chosen.
    #[serde(skip_serializing_if = "is_false")]
    pub binary: bool,
    /// The head deleted the file.
    #[serde(skip_serializing_if = "is_false")]
    pub head_deleted: bool,
    /// The base deleted the file.
    #[serde(skip_serializing_if = "is_false")]
    pub base_deleted: bool,
    /// The common ancestor's text (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ancestor: Option<Untrusted>,
    /// The head's text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<Untrusted>,
    /// The base's text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Untrusted>,
    /// The merge's attempt with conflict markers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged: Option<Untrusted>,
}

/// Output of `get_merge_conflicts`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MergeConflictsOutput {
    /// The head tip: pass it as `expected_head`.
    pub head: String,
    /// The base tip that was looked at.
    pub base: String,
    /// How many files conflict.
    pub total: u64,
    /// The files (at most 1000).
    pub files: Vec<ConflictFileView>,
}

impl ToolOutput for MergeConflictsOutput {}

async fn get_merge_conflicts(call: ToolCall, input: PullRefInput) -> Result<MergeConflictsOutput, ToolError> {
    let found =
        pulls::get_merge_conflicts(call.ctx(), call.actor(), pull_ref(input.repository, input.number))
            .await
            .map_err(tool_error)?;
    let text = |t: Option<String>| t.as_deref().map(|t| Untrusted::bounded(t, SIDE_BYTES));
    Ok(MergeConflictsOutput {
        head: found.head,
        base: found.base,
        total: found.total,
        files: found
            .files
            .into_iter()
            .map(|f| ConflictFileView {
                path: f.path,
                binary: f.binary,
                head_deleted: f.head_deleted,
                base_deleted: f.base_deleted,
                ancestor: text(f.ancestor),
                head: text(f.head),
                base: text(f.base),
                merged: text(f.merged),
            })
            .collect(),
    })
}

/// The choice for one file.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileResolutionInput {
    /// The path of the conflicted file.
    pub path: String,
    /// `head`, `base` or `content`.
    pub choice: String,
    /// For `content`: the complete text of the file.
    #[serde(default)]
    pub content: Option<String>,
}

/// Input of `resolve_conflicts`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResolveConflictsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number.
    pub number: i64,
    /// One entry for every conflicted file.
    pub files: Vec<FileResolutionInput>,
    /// The head tip from get_merge_conflicts.
    #[serde(default)]
    pub expected_head: Option<String>,
    /// The commit message; default `Merge branch '<base>' into <head>`.
    #[serde(default)]
    pub message: Option<String>,
}

/// Output of `resolve_conflicts`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ResolveConflictsOutput {
    /// The merge commit, the head tip now.
    pub head: String,
    /// The head tip before.
    pub old_head: String,
    /// The base tip that was merged.
    pub base: String,
    /// How many files were resolved.
    pub files: u64,
}

impl ToolOutput for ResolveConflictsOutput {}

async fn resolve_conflicts(
    call: ToolCall,
    input: ResolveConflictsInput,
) -> Result<ResolveConflictsOutput, ToolError> {
    let files = input
        .files
        .into_iter()
        .map(|f| {
            let choice = match f.choice.as_str() {
                "head" => pulls::ResolutionChoice::Head,
                "base" => pulls::ResolutionChoice::Base,
                "content" => pulls::ResolutionChoice::Content,
                _ => {
                    return Err(ToolError::invalid("files", "invalid")
                        .with_message("choice is head, base or content"));
                }
            };
            Ok(pulls::FileResolution {
                path: f.path,
                choice,
                content: f.content,
            })
        })
        .collect::<Result<Vec<_>, ToolError>>()?;
    let done = pulls::resolve_conflicts(
        call.ctx(),
        call.actor(),
        pulls::ResolveConflicts {
            pull: pull_ref(input.repository, input.number),
            expected_head: input.expected_head,
            files,
            message: input.message,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(ResolveConflictsOutput {
        head: done.head,
        old_head: done.old_head,
        base: done.base,
        files: done.files,
    })
}
