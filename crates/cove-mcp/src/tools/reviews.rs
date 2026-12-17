//! The `reviews` toolset (E11.13): `start_review`, `add_review_comment`, `submit_review`,
//! `list_review_threads`, `reply_to_thread`, `resolve_thread`, `request_reviewers` and
//! `update_pull_request_branch`, over `cove_core::pulls`. The rules (pending reviews are private, who may
//! resolve, who may ask for a review, when a push makes a thread outdated) are in the services.
//!
//! A pull request is named like in the `pulls` toolset: repository and number. Comment texts, review texts
//! and the code lines quoted from the diff are user content and returned [`Untrusted`].

use cove_core::issues::IssueRef;
use cove_core::pulls::{
    self, CreateReviewComment, DiffSide, ListReviewThreads, ReplyToThread, ReviewComment,
    ReviewRequestChange, ReviewState, ReviewTarget, ReviewThread, ReviewVerdict, SubmitReview, ThreadFilter,
    ThreadRef, UpdateBranch, UpdateMethod, UpdateOutcome,
};
use cove_core::repos::RepoRef;
use cove_core::users::UserRef;
use cove_core::{Access, Error, ReviewThreadId, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;

const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];
const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];

/// The most bytes of a comment or review text in a result.
const TEXT_BYTES: usize = 4_000;
/// The most bytes of quoted code in a result.
const CODE_BYTES: usize = 1_500;
/// The most conflicting files listed.
const FILES_MAX: usize = 30;

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "reviews",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    START_REVIEW,
    "start_review",
    "Start a review",
    "Start your pending review of a pull request, or get the one you have. Comments added with review set (add_review_comment) stay invisible to others until submit_review. Starting is optional: a comment made without a pending review is published at once.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    ADD_REVIEW_COMMENT,
    "add_review_comment",
    "Comment on a line of a pull request",
    "Open a thread on a line (or the range start_line to line) of a file in the diff of a pull request. side new (default) is the head's file, old the merge base's. Without a pending review the comment is published at once; with one it waits for submit_review. The thread follows its lines when the head changes and is marked outdated when they are gone.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    SUBMIT_REVIEW,
    "submit_review",
    "Submit a review",
    "Publish your pending review (started or implied by add_review_comment) with a verdict: approve, request_changes or comment. The author of the pull request can only comment. request_changes and comment need a body or at least one inline comment. Answers the review requests addressed to you.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    LIST_REVIEW_THREADS,
    "list_review_threads",
    "List review threads",
    "List the inline comment threads of a pull request with their comments, the code they were made on, their place now and whether they are outdated or resolved. filter: all (default), unresolved, resolved or outdated. Your own pending comments are included; those of others are not until submitted.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    REPLY_TO_THREAD,
    "reply_to_thread",
    "Reply to a review thread",
    "Add a comment to a review thread. Without a pending review of yours it is published at once.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    RESOLVE_THREAD,
    "resolve_thread",
    "Resolve or reopen a review thread",
    "Mark a review thread resolved (default) or, with reopen true, unresolved again. The author of the thread, the author of the pull request and writers may.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    REQUEST_REVIEWERS,
    "request_reviewers",
    "Request reviews",
    "Ask users (user names with read access) and teams (names of teams of the repository's organization that can read its pull requests) to review a pull request; with remove true take the requests back. Asking again after changes notifies again. A review answers the request. Needs write access or being the author.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    UPDATE_PULL_REQUEST_BRANCH,
    "update_pull_request_branch",
    "Update the branch of a pull request",
    "Bring the head branch of an open pull request up to date with its base: method merge (merge commit on the head, default) or rebase (the head's commits replayed on the base; rewrites the head branch). Conflicts come back as status conflict with the files and change nothing. Pin the head you looked at with expected_head.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(START_REVIEW, start_review)
        .add(ADD_REVIEW_COMMENT, add_review_comment)
        .add(SUBMIT_REVIEW, submit_review)
        .add(LIST_REVIEW_THREADS, list_review_threads)
        .add(REPLY_TO_THREAD, reply_to_thread)
        .add(RESOLVE_THREAD, resolve_thread)
        .add(REQUEST_REVIEWERS, request_reviewers)
        .add(UPDATE_PULL_REQUEST_BRANCH, update_pull_request_branch);
}

fn tool_error(error: Error) -> ToolError {
    let advice = match &error {
        Error::Conflict { code } => match *code {
            pulls::codes::NOT_OPEN => Some("The pull request is merged or closed."),
            pulls::codes::OWN_PULL_REQUEST => Some(
                "You opened this pull request: you can only comment on it, not approve or ask for changes.",
            ),
            pulls::codes::HEAD_CHANGED => Some(
                "The head branch moved since you looked. Read the pull request again (get_pull_request) and decide again.",
            ),
            pulls::codes::NOT_DISMISSABLE | pulls::codes::ALREADY_DISMISSED => None,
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

fn pull_ref(repository: RepositoryArg, number: i64) -> IssueRef {
    IssueRef::new(RepoRef::from(repository), number)
}

// ---------------------------------------------------------------------------------------------------
// Views

/// A user and the time something happened.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommentView {
    /// The id.
    pub id: i64,
    /// The author's user name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The text (user content).
    pub body: Untrusted,
    /// The commit the comment was made on.
    pub commit: String,
    /// The comment holds a suggested change (apply_suggestions).
    #[serde(skip_serializing_if = "is_false")]
    pub suggestion: bool,
    /// Not published yet: part of your pending review.
    #[serde(skip_serializing_if = "is_false")]
    pub pending: bool,
    /// When it was written (RFC 3339, UTC).
    pub created_at: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn comment_view(comment: ReviewComment) -> CommentView {
    CommentView {
        id: comment.id.get(),
        author: comment.author.map(|u| u.name),
        suggestion: cove_core::pulls::suggestion_of(&comment.body).is_some(),
        body: Untrusted::bounded(&comment.body, TEXT_BYTES),
        commit: comment.commit_id,
        pending: comment.pending,
        created_at: comment.created_at.to_string(),
    }
}

/// A review thread.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadView {
    /// The id (for reply_to_thread and resolve_thread).
    pub id: i64,
    /// The file.
    pub path: String,
    /// `old` (the merge base's file) or `new` (the head's).
    pub side: &'static str,
    /// The first line now; the last known one while outdated.
    pub start_line: u32,
    /// The last line now; the same as start_line for one line.
    pub line: u32,
    /// The lines changed or are gone: the thread does not belong to the current diff any more.
    pub outdated: bool,
    /// Resolved, by whom.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    /// The thread is resolved.
    pub resolved: bool,
    /// The line number of the first quoted line.
    pub code_first_line: u32,
    /// The code the thread was made on (user content), the lines before and the commented ones.
    pub code: Untrusted,
    /// The comments you may see, oldest first.
    pub comments: Vec<CommentView>,
}

impl ToolOutput for ThreadView {}

fn side_name(side: DiffSide) -> &'static str {
    match side {
        DiffSide::Old => "old",
        _ => "new",
    }
}

fn thread_view(thread: ReviewThread) -> ThreadView {
    ThreadView {
        id: thread.id.get(),
        path: thread.path,
        side: side_name(thread.side),
        start_line: thread.start_line,
        line: thread.line,
        outdated: thread.outdated,
        resolved: thread.resolved.is_some(),
        resolved_by: thread.resolved.and_then(|r| r.by).map(|u| u.name),
        code_first_line: thread.code.first_line,
        code: Untrusted::bounded(&thread.code.lines.join("\n"), CODE_BYTES),
        comments: thread.comments.into_iter().map(comment_view).collect(),
    }
}

fn state_name(state: ReviewState) -> &'static str {
    match state {
        ReviewState::Pending => "pending",
        ReviewState::Approved => "approved",
        ReviewState::ChangesRequested => "changes_requested",
        _ => "commented",
    }
}

/// A review.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReviewView {
    /// The id.
    pub id: i64,
    /// `pending`, `approved`, `changes_requested` or `commented`.
    pub state: &'static str,
    /// The reviewer's user name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// The text (user content).
    pub body: Untrusted,
    /// The head commit the review was made on.
    pub commit: String,
    /// The number of inline comments.
    pub comment_count: u64,
    /// When it was submitted (RFC 3339, UTC); absent while pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submitted_at: Option<String>,
    /// The overall state of the pull request after this call (approved, changes_requested,
    /// review_required); present after submit_review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<&'static str>,
}

impl ToolOutput for ReviewView {}

pub(crate) fn review_view(review: pulls::Review) -> ReviewView {
    ReviewView {
        id: review.id.get(),
        state: state_name(review.state),
        reviewer: review.reviewer.map(|u| u.name),
        body: Untrusted::bounded(&review.body, TEXT_BYTES),
        commit: review.commit_id,
        comment_count: review.comment_count,
        submitted_at: review.submitted_at.map(|at| at.to_string()),
        decision: None,
    }
}

// ---------------------------------------------------------------------------------------------------
// start_review

/// Input of `start_review`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PullInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
}

async fn start_review(call: ToolCall, input: PullInput) -> Result<ReviewView, ToolError> {
    let review = pulls::start_review(
        call.ctx(),
        call.actor(),
        ReviewTarget {
            pull: pull_ref(input.repository, input.number),
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(review_view(review))
}

// ---------------------------------------------------------------------------------------------------
// add_review_comment

/// The side of a diff.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SideArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Old,
    New,
}

/// Input of `add_review_comment`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddReviewCommentInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// The file, as in the diff (for `old` the path in the base).
    pub path: String,
    /// `new` (default): a line of the head's file; `old`: a line of the merge base's file.
    #[serde(default)]
    pub side: Option<SideArg>,
    /// The line (1-based); the last line of a range.
    #[schemars(range(min = 1))]
    pub line: u32,
    /// The first line of a range; omit for a single line.
    #[serde(default)]
    pub start_line: Option<u32>,
    /// The comment (Markdown), at most 65,536 bytes.
    pub body: String,
    /// The commit whose file the line numbers refer to; default the current head. Older ones are mapped
    /// to the head.
    #[serde(default)]
    pub commit: Option<String>,
}

async fn add_review_comment(call: ToolCall, input: AddReviewCommentInput) -> Result<ThreadView, ToolError> {
    let thread = pulls::create_review_comment(
        call.ctx(),
        call.actor(),
        CreateReviewComment {
            pull: pull_ref(input.repository, input.number),
            review: None,
            path: input.path,
            side: match input.side {
                Some(SideArg::Old) => DiffSide::Old,
                _ => DiffSide::New,
            },
            line: input.line,
            start_line: input.start_line,
            commit: input.commit,
            body: input.body,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(thread_view(thread))
}

// ---------------------------------------------------------------------------------------------------
// submit_review

/// The verdict of a review.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerdictArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Approve,
    RequestChanges,
    Comment,
}

/// Input of `submit_review`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitReviewInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// `approve`, `request_changes` or `comment`.
    pub verdict: VerdictArg,
    /// The summary of the review (Markdown); optional for approve.
    #[serde(default)]
    pub body: Option<String>,
}

async fn submit_review(call: ToolCall, input: SubmitReviewInput) -> Result<ReviewView, ToolError> {
    let pull = pull_ref(input.repository, input.number);
    let review = pulls::submit_review(
        call.ctx(),
        call.actor(),
        SubmitReview {
            pull: pull.clone(),
            review: None,
            verdict: match input.verdict {
                VerdictArg::Approve => ReviewVerdict::Approve,
                VerdictArg::RequestChanges => ReviewVerdict::RequestChanges,
                VerdictArg::Comment => ReviewVerdict::Comment,
            },
            body: input.body.unwrap_or_default(),
        },
    )
    .await
    .map_err(tool_error)?;
    let mut view = review_view(review);
    let summary = pulls::get_review_summary(call.ctx(), call.actor(), pull)
        .await
        .map_err(tool_error)?;
    view.decision = Some(match summary.decision {
        pulls::ReviewDecision::Approved => "approved",
        pulls::ReviewDecision::ChangesRequested => "changes_requested",
        _ => "review_required",
    });
    Ok(view)
}

// ---------------------------------------------------------------------------------------------------
// list_review_threads

/// The filter of `list_review_threads`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadFilterArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    All,
    Unresolved,
    Resolved,
    Outdated,
}

/// Input of `list_review_threads`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListThreadsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// `all` (default), `unresolved`, `resolved` or `outdated`.
    #[serde(default)]
    pub filter: Option<ThreadFilterArg>,
    /// Only threads on this file.
    #[serde(default)]
    pub path: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most threads on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_review_threads(
    call: ToolCall,
    input: ListThreadsInput,
) -> Result<Listing<ThreadView>, ToolError> {
    let query = ListReviewThreads {
        pull: pull_ref(input.repository, input.number),
        filter: match input.filter {
            None | Some(ThreadFilterArg::All) => ThreadFilter::All,
            Some(ThreadFilterArg::Unresolved) => ThreadFilter::Unresolved,
            Some(ThreadFilterArg::Resolved) => ThreadFilter::Resolved,
            Some(ThreadFilterArg::Outdated) => ThreadFilter::Outdated,
        },
        path: input.path,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| pulls::list_review_threads(call.ctx(), call.actor(), query.clone(), page),
        thread_view,
    )
    .await
}

// ---------------------------------------------------------------------------------------------------
// reply_to_thread, resolve_thread

/// Input of `reply_to_thread`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// The thread's id (list_review_threads).
    pub thread: i64,
    /// The reply (Markdown).
    pub body: String,
}

async fn reply_to_thread(call: ToolCall, input: ReplyInput) -> Result<ThreadView, ToolError> {
    let thread = pulls::reply_to_thread(
        call.ctx(),
        call.actor(),
        ReplyToThread {
            pull: pull_ref(input.repository, input.number),
            thread: ReviewThreadId::new(input.thread),
            review: None,
            body: input.body,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(thread_view(thread))
}

/// Input of `resolve_thread`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// The thread's id (list_review_threads).
    pub thread: i64,
    /// Mark it unresolved again instead.
    #[serde(default)]
    pub reopen: bool,
}

async fn resolve_thread(call: ToolCall, input: ResolveInput) -> Result<ThreadView, ToolError> {
    let target = ThreadRef {
        pull: pull_ref(input.repository, input.number),
        thread: ReviewThreadId::new(input.thread),
    };
    let thread = if input.reopen {
        pulls::reopen_thread(call.ctx(), call.actor(), target).await
    } else {
        pulls::resolve_thread(call.ctx(), call.actor(), target).await
    }
    .map_err(tool_error)?;
    Ok(thread_view(thread))
}

// ---------------------------------------------------------------------------------------------------
// request_reviewers

/// Input of `request_reviewers`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestReviewersInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// User names to ask (they need read access to the repository).
    #[serde(default)]
    pub users: Vec<String>,
    /// Team names of the repository's organization to ask.
    #[serde(default)]
    pub teams: Vec<String>,
    /// Take the requests back instead of making them.
    #[serde(default)]
    pub remove: bool,
}

/// The open review requests of a pull request.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RequestsView {
    /// The users asked and not answered yet.
    pub users: Vec<String>,
    /// The teams asked and not answered yet.
    pub teams: Vec<String>,
}

impl ToolOutput for RequestsView {}

async fn request_reviewers(call: ToolCall, input: RequestReviewersInput) -> Result<RequestsView, ToolError> {
    let change = ReviewRequestChange {
        pull: pull_ref(input.repository, input.number),
        users: input.users.into_iter().map(UserRef::from).collect(),
        teams: input.teams,
    };
    let open = if input.remove {
        pulls::remove_review_requests(call.ctx(), call.actor(), change).await
    } else {
        pulls::request_reviews(call.ctx(), call.actor(), change).await
    }
    .map_err(tool_error)?;
    let mut view = RequestsView {
        users: Vec::new(),
        teams: Vec::new(),
    };
    for request in open {
        if let Some(user) = request.user {
            view.users.push(user.name);
        }
        if let Some(team) = request.team {
            view.teams.push(team.name);
        }
    }
    Ok(view)
}

// ---------------------------------------------------------------------------------------------------
// update_pull_request_branch

/// The method of `update_pull_request_branch`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MethodArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Merge,
    Rebase,
}

/// Input of `update_pull_request_branch`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateBranchInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The pull request's number in the repository.
    pub number: i64,
    /// `merge` (default) or `rebase`.
    #[serde(default)]
    pub method: Option<MethodArg>,
    /// The head commit you looked at; a head elsewhere is refused (head_changed).
    #[serde(default)]
    pub expected_head: Option<String>,
}

/// The result of `update_pull_request_branch`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UpdateBranchView {
    /// `updated`, or `conflict` (nothing changed).
    pub status: &'static str,
    /// The head branch's tip now (after `updated`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// The tip before (after `updated`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_head: Option<String>,
    /// The method used (after `updated`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<&'static str>,
    /// For `conflict`: the conflicting files (at most 30).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// For `conflict`: how many files conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_total: Option<u64>,
}

impl ToolOutput for UpdateBranchView {}

async fn update_pull_request_branch(
    call: ToolCall,
    input: UpdateBranchInput,
) -> Result<UpdateBranchView, ToolError> {
    let outcome = pulls::try_update_branch(
        call.ctx(),
        call.actor(),
        UpdateBranch {
            pull: pull_ref(input.repository, input.number),
            method: match input.method {
                Some(MethodArg::Rebase) => UpdateMethod::Rebase,
                _ => UpdateMethod::Merge,
            },
            expected_head: input.expected_head,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(match outcome {
        UpdateOutcome::Updated(done) => UpdateBranchView {
            status: "updated",
            head: Some(done.head),
            old_head: Some(done.old_head),
            method: Some(match done.method {
                UpdateMethod::Rebase => "rebase",
                _ => "merge",
            }),
            conflicts: Vec::new(),
            conflict_total: None,
        },
        UpdateOutcome::Conflicts { files, total } => UpdateBranchView {
            status: "conflict",
            head: None,
            old_head: None,
            method: None,
            conflicts: files.into_iter().take(FILES_MAX).collect(),
            conflict_total: Some(total),
        },
        _ => return Err(ToolError::internal()),
    })
}
