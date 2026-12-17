//! The `pulls` toolset (E11.7): `list_pull_requests`, `get_pull_request`, `get_pull_request_diff`,
//! `list_pull_request_commits`, `create_pull_request`, `update_pull_request`, `merge_pull_request`,
//! `close_pull_request` and `reopen_pull_request`, over `cove_core::pulls`. The rules (who may merge, which
//! styles are allowed, mergeability, closing keywords) are in the services; the tools translate.
//!
//! A pull request is an issue of the repository: the number is the issue number, comments and labels are
//! the tools of the `issues` toolset (`comment_on_issue`, `update_issue`, `get_issue`). Titles, bodies and
//! commit messages are user content and returned [`Untrusted`].
//!
//! **Checks.** `get_pull_request` has a `checks` member: the combined commit status of the head commit
//! (`none` while nothing was reported, else `pending`, `success` or `failure`) and up to 20 of the
//! statuses (context and state), see `create_commit_status`.

use cove_core::code;
use cove_core::issues::{self, IssueRef, TimelineEvent};
use cove_core::pulls::{
    self, CreatePullRequest, DiffScope, ListPullCommits, ListPullRequests, MergeOutcome, MergePullRequest,
    MergeStyle, Mergeability, PullDiffRequest, PullRequest, PullState, PullStateFilter, UpdatePullRequest,
};
use cove_core::repos::RepoRef;
use cove_core::{Access, Cursor, Error, PageRequest, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Truncation, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::code::{
    CommitView, DetailArg, DiffOptions, DiffOutput, diff_output, explain, fit, full_name, truncated,
};
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// The most bytes of a pull request body in a result.
const BODY_BYTES: usize = 6_000;
/// The most bytes of a title or a comment in a result.
const TEXT_BYTES: usize = 1_000;
/// The most labels, assignees and conflicting files listed with one pull request.
const BRIEF_MAX: usize = 30;

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "pulls",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    LIST_PULL_REQUESTS,
    "list_pull_requests",
    "List pull requests",
    "List pull requests of one repository, or of every repository you may read, newest change first, one page at a time. state is open (default), merged, closed (not merged), finished (merged or closed) or all; filter by draft, head or base branch, author, labels, assignee, milestone, text, review state (approved, changes_requested, review_required) and review_requested_from_me. Use get_pull_request for one.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    GET_PULL_REQUEST,
    "get_pull_request",
    "Get a pull request",
    "Get one pull request by repository and number: state, branches and tips, mergeability (checking, mergeable, conflict with files, already_merged, unrelated, unavailable), the merge facts, checks (the commit statuses), blockers (what the protection rules of the base branch say stops a merge), labels, assignees, the repository's allowed merge styles and the first page of its timeline (pushes, force pushes, comments, merge). Changes: get_pull_request_diff; commits: list_pull_request_commits.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    GET_PULL_REQUEST_DIFF,
    "get_pull_request_diff",
    "Get the diff of a pull request",
    "Read the changes of a pull request: scope whole (what the head did since the merge base), commit (one commit of it) or range (the commits after from up to to). Statistics first (detail stats, the default), then the patch of the files you need with detail patch and paths; pass next_cursor as cursor for more.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    LIST_PULL_REQUEST_COMMITS,
    "list_pull_request_commits",
    "List the commits of a pull request",
    "List the commits of a pull request, newest first: those of the head the base lacks. with_total adds their number. Read the changes with get_pull_request_diff (scope commit shows one).",
    Effect::Read,
    READ_SCOPES
);
spec!(
    CREATE_PULL_REQUEST,
    "create_pull_request",
    "Create a pull request",
    "Open a pull request from the head branch into the base branch (default: the default branch) of one repository. Title and body default to what the commits suggest. Fails when the head has no commit the base lacks (no_changes), the branches have no common history, or an open pull request has the same pair (pull_request_exists). Returns the pull request.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    UPDATE_PULL_REQUEST,
    "update_pull_request",
    "Update a pull request",
    "Change an open pull request: title, body, draft (true: turn into a draft, false: ready for review) and the base branch. Only the given fields change; the base needs a common history with the head. A draft cannot be merged. Returns the pull request.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    MERGE_PULL_REQUEST,
    "merge_pull_request",
    "Merge a pull request",
    "Merge an open pull request with style merge, squash, rebase or fast_forward_only (the repository decides which are allowed). delete_branch removes the head branch too. Needs write access. confirm must be owner/name#number. Pin the base with expected_base/expected_head; conflicts come back as status conflict and change nothing. Closes issues named by closing keywords (fixes #1). Branch protection can refuse with the code of the first blocker (see explain_protection); an administrator it does not bind may pass override_protection, which is recorded.",
    Effect::Destructive { idempotent: false },
    WRITE_SCOPES
);
spec!(
    CLOSE_PULL_REQUEST,
    "close_pull_request",
    "Close a pull request",
    "Close an open pull request without merging it: its author or a writer may. A merged pull request cannot be closed (conflict merged). Closing a closed one changes nothing. Reopen with reopen_pull_request.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    REOPEN_PULL_REQUEST,
    "reopen_pull_request",
    "Reopen a pull request",
    "Reopen a closed pull request. Refused (conflict) when it is merged (merged), its head branch (head_deleted) or base branch (base_missing) is gone, its head is already in the base (head_in_base) or another open pull request has the same branches (pull_request_exists).",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_PULL_REQUESTS, list_pull_requests)
        .add(GET_PULL_REQUEST, get_pull_request)
        .add(GET_PULL_REQUEST_DIFF, get_pull_request_diff)
        .add(LIST_PULL_REQUEST_COMMITS, list_pull_request_commits)
        .add(CREATE_PULL_REQUEST, create_pull_request)
        .add(UPDATE_PULL_REQUEST, update_pull_request)
        .add(MERGE_PULL_REQUEST, merge_pull_request)
        .add(CLOSE_PULL_REQUEST, close_pull_request)
        .add(REOPEN_PULL_REQUEST, reopen_pull_request);
}

/// Turns the services' errors into tool errors, with advice for the conflicts of pull requests.
pub(crate) fn tool_error(error: Error) -> ToolError {
    let advice = match &error {
        Error::Conflict { code } => match *code {
            pulls::codes::NOT_OPEN => {
                Some("The pull request is merged or closed. Read it with get_pull_request.")
            }
            pulls::codes::MERGED => Some("The pull request is merged; that cannot be undone here."),
            pulls::codes::DRAFT => {
                Some("A draft cannot be merged. Mark it ready with update_pull_request draft false.")
            }
            pulls::codes::HEAD_DELETED => Some(
                "The head branch does not exist. Create it again (create_branch) or close the pull request.",
            ),
            pulls::codes::BASE_MISSING => {
                Some("The base branch does not exist. Choose another base with update_pull_request.")
            }
            pulls::codes::HEAD_IN_BASE => {
                Some("The head is already part of the base: nothing is left to merge.")
            }
            pulls::codes::HEAD_CHANGED => Some(
                "The head branch moved since you looked. Read the pull request again (get_pull_request) and decide again.",
            ),
            pulls::codes::STYLE_NOT_ALLOWED => Some(
                "The repository does not allow this merge style. Omit style to use the default, or pick another.",
            ),
            pulls::codes::NOT_FAST_FORWARD => Some(
                "The base has commits the head lacks, so fast_forward_only is impossible. Use merge, squash or rebase.",
            ),
            pulls::codes::REBASE_NOT_POSSIBLE => {
                Some("The commits include a merge commit and cannot be rebased. Use merge or squash.")
            }
            pulls::codes::TOO_MANY_COMMITS => Some("Too many commits to rebase. Use merge or squash."),
            pulls::codes::UNRELATED => Some("The branches have no common history."),
            pulls::codes::PULL_REQUEST_EXISTS => {
                Some("An open pull request has the same head and base. Use that one (list_pull_requests).")
            }
            pulls::codes::NO_CHANGES => {
                Some("The head has no commit the base lacks: there is nothing to propose.")
            }
            cove_core::code_write::codes::BRANCH_CHANGED => Some(
                "The base branch moved since you looked. Read the pull request again (get_pull_request), then merge again.",
            ),
            cove_core::code_write::codes::DEFAULT_BRANCH => Some(
                "The head branch is the default branch and cannot be deleted; merge without delete_branch.",
            ),
            _ => None,
        },
        _ => None,
    };
    let tool = ToolError::from(error);
    match advice {
        Some(text) => tool.with_message(text),
        None => tool,
    }
}

// ---------------------------------------------------------------------------------------------------
// Shared pieces

/// The state of a pull request.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PullStateView {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Open,
    Merged,
    Closed,
}

impl From<PullState> for PullStateView {
    fn from(state: PullState) -> Self {
        match state {
            PullState::Open => Self::Open,
            PullState::Merged => Self::Merged,
            PullState::Closed => Self::Closed,
        }
    }
}

/// A pull request in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullItem {
    /// The id (the issue's id).
    pub id: i64,
    /// `owner/name` of the repository.
    pub repository: String,
    /// The number in the repository (shared with issues).
    pub number: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// `open`, `merged` or `closed` (not merged).
    pub state: PullStateView,
    /// A draft: cannot be merged.
    pub draft: bool,
    /// The head branch.
    pub head: String,
    /// The base branch.
    pub base: String,
    /// The author's user name; absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The number of comments.
    pub comment_count: u64,
    /// When it was merged (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    /// When it was opened (RFC 3339, UTC).
    pub created_at: String,
    /// The last change (RFC 3339, UTC).
    pub updated_at: String,
}

/// The mergeability of a pull request.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MergeabilityView {
    /// `checking` (not computed yet: ask again in a moment), `mergeable`, `conflict`, `already_merged`,
    /// `unrelated`, `unavailable` (the head branch is gone) or `closed`. The merge itself re-checks.
    pub state: &'static str,
    /// For `conflict`: the conflicting files (at most 30, sorted).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// For `conflict`: how many files conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

fn mergeability_view(m: Mergeability) -> MergeabilityView {
    let (state, files, total) = match m {
        Mergeability::Checking => ("checking", Vec::new(), None),
        Mergeability::Mergeable => ("mergeable", Vec::new(), None),
        Mergeability::Conflict { files, total } => (
            "conflict",
            files.into_iter().take(BRIEF_MAX).collect(),
            Some(total),
        ),
        Mergeability::AlreadyMerged => ("already_merged", Vec::new(), None),
        Mergeability::Unrelated => ("unrelated", Vec::new(), None),
        Mergeability::Unavailable => ("unavailable", Vec::new(), None),
        Mergeability::Closed => ("closed", Vec::new(), None),
        _ => ("checking", Vec::new(), None),
    };
    MergeabilityView { state, files, total }
}

/// A branch and the commit it was at when last looked at.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BranchView {
    /// The branch (short name).
    pub branch: String,
    /// The tip as tracked; for a deleted head branch the last known one.
    pub commit: String,
    /// The branch does not exist (a head branch that was deleted).
    #[serde(skip_serializing_if = "is_false")]
    pub deleted: bool,
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

/// The checks (commit statuses) of a pull request's head commit.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChecksView {
    /// `none` while no statuses exist, else the combined state: `pending`, `success` or `failure`.
    pub state: &'static str,
    /// The individual checks, by context, at most 20.
    pub items: Vec<CheckView>,
}

/// One check.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CheckView {
    /// What reported (user content).
    pub context: Untrusted,
    /// `pending`, `running`, `success`, `failure`, `error`, `warning` or `skipped`.
    pub state: &'static str,
}

/// The merge settings of the repository, for the caller to choose a style.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MergeStylesView {
    /// The styles the repository allows: `merge`, `squash`, `rebase`, `fast_forward_only`.
    pub allowed: Vec<&'static str>,
    /// The style used when `merge_pull_request` names none.
    pub default: &'static str,
}

/// A pull request.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullView {
    /// The id (the issue's id).
    pub id: i64,
    /// `owner/name` of the repository.
    pub repository: String,
    /// The number in the repository (shared with issues).
    pub number: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// The body (user content), cut when long.
    pub body: Untrusted,
    /// `open`, `merged` or `closed` (not merged).
    pub state: PullStateView,
    /// A draft: cannot be merged.
    pub draft: bool,
    /// The author's user name; absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The head branch.
    pub head: BranchView,
    /// The base branch.
    pub base: BranchView,
    /// The merge base of the tracked tips; absent for unrelated histories.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    /// Whether it merges, from the background check; the merge re-checks.
    pub mergeability: MergeabilityView,
    /// When it was merged (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    /// The commit that holds the work on the base branch, once merged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    /// The reference that follows the head: `refs/pull/<number>/head`.
    pub reference: String,
    /// The fork the head branch is in as `owner/name`; absent when it is in this repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository: Option<String>,
    /// The head repository was deleted; the pull request stays at its last head.
    pub head_repository_deleted: bool,
    /// For a pull request from a fork: people with write access here may change the head branch (set_maintainer_edits).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maintainer_edits: Option<bool>,
    /// How to check the pull request out: `git fetch origin pull/<n>/head:pr-<n>` then `git switch pr-<n>`.
    pub checkout: String,
    /// The commit statuses of the head commit.
    pub checks: ChecksView,
    /// What the protection rules of the base branch say stops a merge now (for you); `explain_protection`
    /// gives the details. Only get_pull_request fills it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<crate::tools::protection::BlockerView>,
    /// The number of comments.
    pub comment_count: u64,
    /// Label names.
    pub labels: Vec<String>,
    /// Assignee user names.
    pub assignees: Vec<String>,
    /// When it was opened (RFC 3339, UTC).
    pub created_at: String,
    /// The last change (RFC 3339, UTC).
    pub updated_at: String,
}

impl ToolOutput for PullView {}

pub(crate) async fn view(call: &ToolCall, pull: PullRequest) -> Result<PullView, ToolError> {
    let issue = pull.issue.clone();
    let repo = RepoRef::Id(issue.repository);
    let reference = IssueRef::new(repo.clone(), issue.number);
    let labels = issues::list_issue_labels(call.ctx(), call.actor(), reference.clone()).await?;
    let assignees = issues::list_assignees(call.ctx(), call.actor(), reference).await?;
    let state: PullStateView = pull.pull_state.into();
    let blockers = pull
        .blockers
        .iter()
        .map(crate::tools::protection::BlockerView::from)
        .collect();
    let checks = match pull.status {
        None => ChecksView {
            state: "none",
            items: Vec::new(),
        },
        Some(summary) => {
            let listed = cove_core::statuses::list_commit_statuses(
                call.ctx(),
                call.actor(),
                repo.clone(),
                &pull.head_commit,
                cove_core::PageRequest::first().with_limit(20),
            )
            .await?;
            ChecksView {
                state: summary.state.as_str(),
                items: listed
                    .items
                    .into_iter()
                    .map(|s| CheckView {
                        context: Untrusted::new(s.context),
                        state: s.state.as_str(),
                    })
                    .collect(),
            }
        }
    };
    Ok(PullView {
        id: issue.id.get(),
        repository: full_name(call, &repo).await?,
        number: issue.number,
        title: Untrusted::bounded(&issue.title, TEXT_BYTES),
        body: Untrusted::bounded(&issue.body, BODY_BYTES),
        state,
        draft: pull.draft,
        author: issue.author.as_ref().map(|user| user.name.clone()),
        reference: pull.pull_ref(),
        head_repository: pull.head_repository.as_ref().map(|h| h.full_name.clone()),
        head_repository_deleted: pull.head_repository.as_ref().is_some_and(|h| h.deleted),
        maintainer_edits: pull.head_repository.as_ref().map(|_| pull.allow_maintainer_edits),
        checkout: format!(
            "{} && {}",
            pull.checkout.fetch_command, pull.checkout.switch_command
        ),
        head: BranchView {
            branch: pull.head_branch,
            commit: pull.head_commit,
            deleted: pull.head_deleted,
        },
        base: BranchView {
            branch: pull.base_branch,
            commit: pull.base_commit,
            deleted: false,
        },
        merge_base: pull.merge_base,
        mergeability: mergeability_view(pull.mergeability),
        merged_at: pull.merged_at.map(|at| at.to_string()),
        merge_commit: pull.merge_commit,
        checks,
        blockers,
        comment_count: issue.comment_count,
        labels: labels.into_iter().take(BRIEF_MAX).map(|l| l.name).collect(),
        assignees: assignees.into_iter().take(BRIEF_MAX).map(|u| u.name).collect(),
        created_at: issue.created_at.to_string(),
        updated_at: issue.updated_at.to_string(),
    })
}

pub(crate) fn pull_ref(repository: RepositoryArg, number: i64) -> IssueRef {
    IssueRef::new(RepoRef::from(repository), number)
}

// ---------------------------------------------------------------------------------------------------
// list_pull_requests

/// The state filter of `list_pull_requests`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateFilterArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Open,
    Merged,
    Closed,
    Finished,
    All,
}

/// The review-state filter of `list_pull_requests`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFilterArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// Input of `list_pull_requests`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPullRequestsInput {
    /// One repository: its numeric id, or `{"owner": ..., "name": ...}`. Omit for every repository you may read.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// `open` (default), `merged`, `closed` (closed without merging), `finished` (merged or closed) or `all`.
    #[serde(default)]
    pub state: Option<StateFilterArg>,
    /// Only drafts (true) or only pull requests that are not drafts (false).
    #[serde(default)]
    pub draft: Option<bool>,
    /// Only pull requests from this head branch.
    #[serde(default)]
    pub head: Option<String>,
    /// Only pull requests into this base branch.
    #[serde(default)]
    pub base: Option<String>,
    /// Only pull requests opened by this user name.
    #[serde(default)]
    pub author: Option<String>,
    /// Word-prefix search over titles, bodies and comments (at most 100 characters).
    #[serde(default)]
    pub text: Option<String>,
    /// Only pull requests that carry all of these labels (names).
    #[serde(default)]
    pub labels: Vec<String>,
    /// Only pull requests assigned to this user name.
    #[serde(default)]
    pub assignee: Option<String>,
    /// Only pull requests in the milestone with this title.
    #[serde(default)]
    pub milestone: Option<String>,
    /// Only pull requests in this review state: `approved`, `changes_requested` or `review_required`.
    #[serde(default)]
    pub review: Option<ReviewFilterArg>,
    /// Only pull requests whose review is requested from you (or a team of yours).
    #[serde(default)]
    pub review_requested_from_me: bool,
    /// The next_cursor of the previous page; omit for the first page. Keep the filters the same.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most pull requests on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_pull_requests(
    call: ToolCall,
    input: ListPullRequestsInput,
) -> Result<Listing<PullItem>, ToolError> {
    let mut query = ListPullRequests::default();
    query.filters.repo = input.repository.map(RepoRef::from);
    query.filters.author = input.author;
    query.filters.text = input.text;
    query.filters.labels = input.labels;
    query.filters.assignee = input.assignee;
    query.filters.milestone = input.milestone;
    query.state = match input.state {
        None | Some(StateFilterArg::Open) => PullStateFilter::Open,
        Some(StateFilterArg::Merged) => PullStateFilter::Merged,
        Some(StateFilterArg::Closed) => PullStateFilter::Closed,
        Some(StateFilterArg::Finished) => PullStateFilter::Finished,
        Some(StateFilterArg::All) => PullStateFilter::All,
    };
    query.review = input.review.map(|r| match r {
        ReviewFilterArg::Approved => pulls::ReviewFilter::Approved,
        ReviewFilterArg::ChangesRequested => pulls::ReviewFilter::ChangesRequested,
        ReviewFilterArg::ReviewRequired => pulls::ReviewFilter::ReviewRequired,
    });
    query.review_requested_from_me = input.review_requested_from_me;
    query.draft = input.draft;
    query.head = input.head;
    query.base = input.base;
    call.page(
        input.cursor,
        input.limit,
        |page| pulls::list_pull_requests(call.ctx(), call.actor(), query.clone(), page),
        |item| {
            let issue = item.listed.issue;
            PullItem {
                id: issue.id.get(),
                repository: format!("{}/{}", item.listed.repository.owner, item.listed.repository.name),
                number: issue.number,
                title: Untrusted::bounded(&issue.title, TEXT_BYTES),
                state: item.pull_state.into(),
                draft: item.draft,
                head: item.head_branch,
                base: item.base_branch,
                author: issue.author.map(|user| user.name),
                comment_count: issue.comment_count,
                merged_at: item.merged_at.map(|at| at.to_string()),
                created_at: issue.created_at.to_string(),
                updated_at: issue.updated_at.to_string(),
            }
        },
    )
    .await
}

// ---------------------------------------------------------------------------------------------------
// get_pull_request

/// Input of `get_pull_request`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetPullRequestInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// The next_cursor of the timeline of the previous result; omit for its start.
    #[serde(default)]
    pub timeline_cursor: Option<String>,
    /// The most timeline entries, 1 to 10; 10 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 10))]
    pub timeline_limit: Option<u32>,
}

/// An entry of the timeline of a pull request.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullTimelineItem {
    /// The entry's id.
    pub id: i64,
    /// `comment`, `closed`, `reopened`, `pull_pushed`, `pull_force_pushed`, `pull_head_deleted`,
    /// `pull_head_restored`, `pull_base_changed`, `pull_converted_to_draft`, `pull_ready_for_review`,
    /// `pull_merged` or `other` (see get_issue for the issue-style entries).
    pub kind: &'static str,
    /// Who did it (user name); absent for the server or a deleted account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// When (RFC 3339, UTC).
    pub created_at: String,
    /// `comment`: the text (user content), cut when long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Untrusted>,
    /// A push: the head before; `pull_base_changed`: the base before; `pull_head_deleted`: the branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// A push: the head after; `pull_base_changed`: the base after; `pull_merged`: the merge commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// `pull_pushed`: how many commits the push added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commits: Option<u64>,
    /// `pull_merged`: the style (`merge`, `squash`, `rebase`, `fast_forward_only`, or `manual`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

fn timeline_item(entry: issues::TimelineEntry) -> PullTimelineItem {
    let mut item = PullTimelineItem {
        id: entry.id.get(),
        kind: "other",
        actor: entry.actor.map(|user| user.name),
        created_at: entry.created_at.to_string(),
        body: None,
        from: None,
        to: None,
        commits: None,
        style: None,
    };
    item.kind = match entry.event {
        TimelineEvent::Comment { body, .. } => {
            item.body = Some(Untrusted::bounded(&body, TEXT_BYTES));
            "comment"
        }
        TimelineEvent::Closed { .. } => "closed",
        TimelineEvent::Reopened => "reopened",
        TimelineEvent::PullPushed { from, to, commits } => {
            item.from = Some(from);
            item.to = Some(to);
            item.commits = Some(commits);
            "pull_pushed"
        }
        TimelineEvent::PullForcePushed { from, to } => {
            item.from = Some(from);
            item.to = Some(to);
            "pull_force_pushed"
        }
        TimelineEvent::PullHeadDeleted { branch } => {
            item.from = Some(branch);
            "pull_head_deleted"
        }
        TimelineEvent::PullHeadRestored { branch } => {
            item.to = Some(branch);
            "pull_head_restored"
        }
        TimelineEvent::PullBaseChanged { from, to } => {
            item.from = Some(from);
            item.to = Some(to);
            "pull_base_changed"
        }
        TimelineEvent::PullConvertedToDraft => "pull_converted_to_draft",
        TimelineEvent::PullReadyForReview => "pull_ready_for_review",
        TimelineEvent::PullMerged { style, commit } => {
            item.style = Some(style);
            item.to = Some(commit);
            "pull_merged"
        }
        _ => "other",
    };
    item
}

/// The result of `get_pull_request`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullDetail {
    /// The pull request.
    #[serde(flatten)]
    pub pull: PullView,
    /// The merge styles the repository allows and its default.
    pub merge_styles: MergeStylesView,
    /// The timeline, oldest first; `next_cursor` continues it (pass it as timeline_cursor).
    pub timeline: Listing<PullTimelineItem>,
}

impl ToolOutput for PullDetail {}

fn styles_view(settings: pulls::MergeSettings) -> MergeStylesView {
    MergeStylesView {
        allowed: settings.allowed.into_iter().map(MergeStyle::as_str).collect(),
        default: settings.default_style.as_str(),
    }
}

async fn get_pull_request(call: ToolCall, input: GetPullRequestInput) -> Result<PullDetail, ToolError> {
    let reference = pull_ref(input.repository, input.number);
    let pull = pulls::get_pull_request(call.ctx(), call.actor(), reference.clone())
        .await
        .map_err(tool_error)?;
    let page = issues::list_timeline(
        call.ctx(),
        call.actor(),
        reference,
        PageRequest {
            cursor: input.timeline_cursor.map(Cursor::from),
            limit: Some(input.timeline_limit.unwrap_or(10).clamp(1, 10)),
        },
    )
    .await
    .map_err(tool_error)?;
    let settings = pulls::get_merge_settings(call.ctx(), call.actor(), RepoRef::Id(pull.issue.repository))
        .await
        .map_err(tool_error)?;
    Ok(PullDetail {
        pull: view(&call, pull).await?,
        merge_styles: styles_view(settings),
        timeline: Listing {
            items: page.items.into_iter().map(timeline_item).collect(),
            next_cursor: page.next_cursor.map(|cursor| cursor.as_str().to_owned()),
            truncated: None,
        },
    })
}

// ---------------------------------------------------------------------------------------------------
// get_pull_request_diff, list_pull_request_commits

/// What part of the pull request to show.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    #[default]
    Whole,
    Commit,
    Range,
}

/// Input of `get_pull_request_diff`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetPullRequestDiffInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// `whole` (the default): what the head did since the merge base. `commit`: one commit (needs
    /// `commit`). `range`: the commits after `from` up to and including `to` (needs `to`).
    #[serde(default)]
    pub scope: ScopeArg,
    /// For scope commit: the commit id (a commit of the pull request, see list_pull_request_commits).
    #[serde(default)]
    pub commit: Option<String>,
    /// For scope range: where to start (exclusive); omit for the start of the pull request.
    #[serde(default)]
    pub from: Option<String>,
    /// For scope range: where to end (inclusive).
    #[serde(default)]
    pub to: Option<String>,
    /// `stats` (the default) or `patch`. Read statistics first, then ask for the patches of the files you
    /// need with `paths`.
    #[serde(default)]
    pub detail: DetailArg,
    /// Only these files or directories (at most 20).
    #[serde(default)]
    pub paths: Vec<String>,
    /// Ignore white space changes.
    #[serde(default)]
    pub ignore_whitespace: bool,
    /// Lines of context around each change, 0 to 25; 3 when omitted.
    #[serde(default)]
    #[schemars(range(min = 0, max = 25))]
    pub context: Option<u32>,
    /// The most files on the page, 1 to 100 (30 by default with `stats`, 10 with `patch`).
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub files: Option<u32>,
    /// With `patch`: the most diff lines on the page, 1 to 1000; 400 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 1000))]
    pub max_lines: Option<u32>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// The result of `get_pull_request_diff`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullDiffOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The pull request's number.
    pub number: i64,
    /// The head tip when the diff was read.
    pub head_commit: String,
    /// The base tip.
    pub base_commit: String,
    /// The changes.
    #[serde(flatten)]
    pub diff: DiffOutput,
}

impl ToolOutput for PullDiffOutput {
    fn links(&self) -> Vec<crate::output::ResourceLink> {
        self.diff.links(&self.repository)
    }
}

async fn get_pull_request_diff(
    call: ToolCall,
    input: GetPullRequestDiffInput,
) -> Result<PullDiffOutput, ToolError> {
    let reference = pull_ref(input.repository, input.number);
    let scope = match input.scope {
        ScopeArg::Whole => DiffScope::Whole,
        ScopeArg::Commit => DiffScope::Commit {
            commit: input
                .commit
                .clone()
                .ok_or_else(|| ToolError::invalid("commit", "required"))?,
        },
        ScopeArg::Range => DiffScope::Range {
            from: input.from.clone(),
            to: input
                .to
                .clone()
                .ok_or_else(|| ToolError::invalid("to", "required"))?,
        },
    };
    let options = DiffOptions {
        detail: input.detail,
        paths: input.paths,
        ignore_whitespace: input.ignore_whitespace,
        context: input.context,
        files: input.files,
        max_lines: input.max_lines,
        cursor: input.cursor,
    };
    let (answer, shrunk) = fit(&call, options.start_files(), 1, |files| {
        let request = PullDiffRequest {
            pull: reference.clone(),
            scope: scope.clone(),
            view: options.view(files),
        };
        async {
            let answer = pulls::get_pull_diff(call.ctx(), call.actor(), request)
                .await
                .map_err(explain_pull)?;
            Ok((answer.head_commit, answer.base_commit, diff_output(answer.diff)))
        }
    })
    .await?;
    let (head_commit, base_commit, mut diff) = answer;
    diff.truncated = truncated(shrunk);
    diff.hint = options.hint(&diff);
    let repo = RepoRef::Id(
        pulls::get_pull_request(call.ctx(), call.actor(), reference)
            .await
            .map_err(tool_error)?
            .issue
            .repository,
    );
    Ok(PullDiffOutput {
        repository: full_name(&call, &repo).await?,
        number: input.number,
        head_commit,
        base_commit,
        diff,
    })
}

fn explain_pull(error: Error) -> ToolError {
    let tool = explain(tool_error(error));
    let not_in_pull = tool
        .fields()
        .first()
        .is_some_and(|f| matches!(&*f.field, "commit" | "from" | "to") && f.code == "not_in_pull");
    if not_in_pull {
        tool.with_message(
            "That commit does not belong to the pull request. List them with list_pull_request_commits.",
        )
    } else {
        tool
    }
}

/// Input of `list_pull_request_commits`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPullRequestCommitsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// Also return the number of commits.
    #[serde(default)]
    pub with_total: bool,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most commits on the page, 1 to 100; 30 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// The result of `list_pull_request_commits`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullCommitsOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The pull request's number.
    pub number: i64,
    /// The commits, newest first.
    pub commits: Vec<CommitView>,
    /// The number of commits, with `with_total` when it could be counted in time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// Pass this as `cursor` to get the next page. Absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Present when the page is shorter than asked because of the output budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncation>,
}

impl ToolOutput for PullCommitsOutput {}

async fn list_pull_request_commits(
    call: ToolCall,
    input: ListPullRequestCommitsInput,
) -> Result<PullCommitsOutput, ToolError> {
    let reference = pull_ref(input.repository, input.number);
    let (list, shrunk) = fit(&call, input.limit.unwrap_or(30), 1, |limit| {
        let service = ListPullCommits {
            pull: reference.clone(),
            with_total: input.with_total,
            page: PageRequest {
                cursor: input.cursor.clone().map(Cursor::from),
                limit: Some(limit),
            },
        };
        async {
            pulls::list_pull_commits(call.ctx(), call.actor(), service)
                .await
                .map_err(explain_pull)
        }
    })
    .await?;
    let pull = pulls::get_pull_request(call.ctx(), call.actor(), reference)
        .await
        .map_err(tool_error)?;
    let list: code::CommitList = list;
    Ok(PullCommitsOutput {
        repository: full_name(&call, &RepoRef::Id(pull.issue.repository)).await?,
        number: input.number,
        total: list.total.map(|t| t.count),
        next_cursor: list.commits.next_cursor.map(|c| c.as_str().to_owned()),
        commits: list.commits.items.into_iter().map(CommitView::from).collect(),
        truncated: truncated(shrunk),
    })
}

// ---------------------------------------------------------------------------------------------------
// create, update, close, reopen

/// Input of `create_pull_request`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePullRequestInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The repository that holds the head branch: a fork of this repository (or the repository the fork
    /// came from) that you may read; omit when the head branch is in this repository.
    #[serde(default)]
    pub head_repository: Option<RepositoryArg>,
    /// The head branch: the one with the commits to merge (short name).
    pub head: String,
    /// The base branch to merge into (short name); the default branch when omitted.
    #[serde(default)]
    pub base: Option<String>,
    /// The title, 1 to 255 characters on one line; suggested from the commits when omitted.
    #[serde(default)]
    pub title: Option<String>,
    /// The body, at most 65,536 characters; suggested from the commits when omitted.
    #[serde(default)]
    pub body: Option<String>,
    /// Open it as a draft, which cannot be merged until marked ready.
    #[serde(default)]
    pub draft: bool,
}

async fn create_pull_request(call: ToolCall, input: CreatePullRequestInput) -> Result<PullView, ToolError> {
    let pull = pulls::create_pull_request(
        call.ctx(),
        call.actor(),
        CreatePullRequest {
            repo: input.repository.into(),
            head_repo: input.head_repository.map(RepoRef::from),
            head: input.head,
            base: input.base,
            title: input.title,
            body: input.body,
            draft: input.draft,
        },
    )
    .await
    .map_err(tool_error)?;
    view(&call, pull).await
}

/// Input of `update_pull_request`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePullRequestInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new body.
    #[serde(default)]
    pub body: Option<String>,
    /// true: turn it into a draft; false: mark it ready for review.
    #[serde(default)]
    pub draft: Option<bool>,
    /// Another base branch (short name) of the same repository.
    #[serde(default)]
    pub base: Option<String>,
}

async fn update_pull_request(call: ToolCall, input: UpdatePullRequestInput) -> Result<PullView, ToolError> {
    let pull = pulls::update_pull_request(
        call.ctx(),
        call.actor(),
        UpdatePullRequest {
            pull: pull_ref(input.repository, input.number),
            title: input.title,
            body: input.body,
            draft: input.draft,
            base: input.base,
        },
    )
    .await
    .map_err(tool_error)?;
    view(&call, pull).await
}

/// The merge style argument.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StyleArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Merge,
    Squash,
    Rebase,
    FastForwardOnly,
}

impl From<StyleArg> for MergeStyle {
    fn from(style: StyleArg) -> MergeStyle {
        match style {
            StyleArg::Merge => MergeStyle::Merge,
            StyleArg::Squash => MergeStyle::Squash,
            StyleArg::Rebase => MergeStyle::Rebase,
            StyleArg::FastForwardOnly => MergeStyle::FastForwardOnly,
        }
    }
}

/// Input of `merge_pull_request`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergePullRequestInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// `merge`, `squash`, `rebase` or `fast_forward_only`; the repository's default when omitted. The
    /// repository may allow only some (get_pull_request lists them).
    #[serde(default)]
    pub style: Option<StyleArg>,
    /// Replaces the subject line of a merge or squash commit (ignored by rebase and fast_forward_only).
    #[serde(default)]
    pub title: Option<String>,
    /// Replaces the body of a merge or squash commit (ignored by rebase and fast_forward_only).
    #[serde(default)]
    pub message: Option<String>,
    /// Delete the head branch in the same step (not the default branch).
    #[serde(default)]
    pub delete_branch: bool,
    /// The head commit you looked at: refuse (conflict head_changed) when the head moved.
    #[serde(default)]
    pub expected_head: Option<String>,
    /// The base commit you looked at: refuse (conflict branch_changed) when the base moved.
    #[serde(default)]
    pub expected_base: Option<String>,
    /// Merge although protection rules name blockers (approvals, checks, ...). Only an administrator the
    /// rule does not bind may; what was overridden is recorded in the timeline.
    #[serde(default)]
    pub override_protection: bool,
    /// Must be `owner/name#number` of the pull request (the repository without regard to case).
    pub confirm: String,
}

/// The result of `merge_pull_request`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MergeOutput {
    /// `merged`, or `conflict`: the merge conflicts, nothing was changed.
    pub status: &'static str,
    /// What happened and what to do next.
    pub message: String,
    /// When merged: the pull request as it is now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullView>,
    /// When merged: the style used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<&'static str>,
    /// When merged: the commit that is the tip of the base branch now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// When merged: the head branch was deleted.
    #[serde(skip_serializing_if = "is_false")]
    pub head_branch_deleted: bool,
    /// When merged: numbers of the issues closed by closing keywords.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub closed_issues: Vec<i64>,
    /// When merged: numbers of pull requests that had the deleted head branch as base and now have this
    /// one's base.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub retargeted: Vec<i64>,
    /// When conflicting: the conflicting files (at most 30, sorted).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// When conflicting: how many files conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_total: Option<u64>,
}

impl ToolOutput for MergeOutput {}

async fn merge_pull_request(call: ToolCall, input: MergePullRequestInput) -> Result<MergeOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let name = full_name(&call, &repo).await?;
    check_confirm(&input.confirm, &format!("{name}#{}", input.number))?;
    let outcome = pulls::merge_pull_request(
        call.ctx(),
        call.actor(),
        MergePullRequest {
            pull: IssueRef::new(repo, input.number),
            style: input.style.map(MergeStyle::from),
            title: input.title,
            message: input.message,
            delete_branch: input.delete_branch,
            expected_head: input.expected_head,
            expected_base: input.expected_base,
            override_protection: input.override_protection,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(match outcome {
        MergeOutcome::Merged(done) => {
            let done = *done;
            MergeOutput {
                status: "merged",
                message: format!("Merged with style {}; the base is at {}.", done.style.as_str(), done.commit),
                style: Some(done.style.as_str()),
                commit: Some(done.commit),
                head_branch_deleted: done.head_branch_deleted,
                closed_issues: done.closed_issues,
                retargeted: done.retargeted,
                pull_request: Some(view(&call, done.pull).await?),
                conflicts: Vec::new(),
                conflict_total: None,
            }
        }
        MergeOutcome::Conflicts { files, total } => MergeOutput {
            status: "conflict",
            message: "The merge conflicts; nothing was changed. Resolve the files on the head branch (commit_files or apply_patch), then merge again.".to_owned(),
            pull_request: None,
            style: None,
            commit: None,
            head_branch_deleted: false,
            closed_issues: Vec::new(),
            retargeted: Vec::new(),
            conflicts: files.into_iter().take(BRIEF_MAX).collect(),
            conflict_total: Some(total),
        },
        _ => return Err(ToolError::internal()),
    })
}

/// Input of `close_pull_request` and `reopen_pull_request`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PullRefInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
}

async fn close_pull_request(call: ToolCall, input: PullRefInput) -> Result<PullView, ToolError> {
    let pull = pulls::close_pull_request(call.ctx(), call.actor(), pull_ref(input.repository, input.number))
        .await
        .map_err(tool_error)?;
    view(&call, pull).await
}

async fn reopen_pull_request(call: ToolCall, input: PullRefInput) -> Result<PullView, ToolError> {
    let pull = pulls::reopen_pull_request(call.ctx(), call.actor(), pull_ref(input.repository, input.number))
        .await
        .map_err(tool_error)?;
    view(&call, pull).await
}
