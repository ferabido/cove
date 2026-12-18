//! Pull requests (E11.1 to E11.3, E11.6; docs/dev/pulls.md).
//!
//! A pull request **is an issue** (`IssueKind::PullRequest`): it shares the numbers of its repository,
//! the title and body, comments, labels, milestone, assignees, reactions, the timeline and the issue
//! filters with issues, and every function of [`crate::issues`] works on it (the unit that applies is the
//! pull requests unit). This module adds what is specific: the head and the base branch, the tracked tips
//! and merge base, the draft flag, the merge facts, `refs/pull/<n>/head`, the mergeability and the
//! queries on commits and diffs.
//!
//! | Function | What |
//! |---|---|
//! | [`create_pull_request`], [`suggest_pull_request`] | open one from two branches; the title and body the commits suggest |
//! | [`list_pull_requests`], [`count_pull_requests`] | the issue filters plus state, draft, head and base |
//! | [`list_pull_commits`], [`get_pull_diff`] | the commits and the structured diff of a pull request |
//! | [`get_pull_request`], [`update_pull_request`] | read; edit title, body, draft flag and base branch |
//! | [`update_branch`], [`try_update_branch`] | bring the head up to date with the base by merge or rebase |
//! | [`pull_requests_enabled`], [`set_pull_requests_enabled`] | the switch of the unit |
//! | [`sync_pull_request`] | looks at the branches again (after a merge service moved them, or to repair) |
//! | [`schedule_auto_merge`], [`cancel_auto_merge`], [`get_auto_merge`] | merge when every requirement is met (E11.28) |
//! | [`mergeability::run_job`] | the job `pulls.mergeability`: the in-memory merge check |
//!
//! # State
//!
//! [`PullState`]: `open`; `merged` (closed, with the merge facts set by the merge services of E11.4); `closed`
//! (closed without merging). The issue's own state is open or closed; merged is closed plus `merged_at`.
//!
//! # Tracking
//!
//! The tips of the head and base branch and their merge base are stored. Every push (and every service
//! that moves a branch: they all go through `git_receive::ReceiveHooks::record`) looks at the **open**
//! pull requests whose head or base branch changed (`track.rs`): `refs/pull/<n>/head` follows the head
//! branch, the new tips are stored, the timeline gets an entry for a push or a force push (`PullPushed`,
//! `PullForcePushed`), the event [`Event::PullRequestHeadMoved`](crate::Event) is published and a
//! mergeability job is queued. Deleting the head branch keeps the pull request, its last head and
//! `refs/pull/<n>/head`; making the branch again resumes tracking. Closed and merged pull requests are not
//! tracked (the reference stays where it was); a service that reopens one calls [`sync_pull_request`].

mod agit;
mod auto_merge;
mod blockers;
mod codeowners;
mod conflicts;
mod create;
mod hint;
mod maintainer;
mod merge;
mod merge_template;
pub mod mergeability;
mod pick;
mod propose;
mod query;
mod recent;
mod review_anchor;
mod review_comments;
mod review_requests;
mod review_timeline;
mod reviews;
mod state;
mod suggestions;
mod track;
mod undismiss;
mod update;
mod update_branch;
mod viewed;

pub(crate) use agit::receive as agit_receive;
pub use auto_merge::{
    AutoMerge, AutoMergeOutcome, ScheduleAutoMerge, cancel_auto_merge, get_auto_merge, schedule_auto_merge,
};
pub(crate) use auto_merge::{
    after_change as auto_merge_after_change, after_status as auto_merge_after_status,
};
pub use blockers::{MergeBlocker, MergeExplanation, explain_merge};
#[cfg(test)]
pub(crate) use codeowners::parse as codeowners_parse;
pub use codeowners::{
    CodeOwners, GroupState, OwnerGroup, Problem as CodeOwnersProblem, RequestedOwners, get_code_owners,
    request_code_owner_reviews,
};
pub use conflicts::{
    ConflictFile, ConflictFiles, FileResolution, ResolutionChoice, ResolveConflicts, ResolvedConflicts,
    get_merge_conflicts, resolve_conflicts,
};
pub use create::{
    CreatePullRequest, PullSuggestion, SuggestPullRequest, create_pull_request, suggest_pull_request,
};
pub(crate) use hint::push_hints;
pub use maintainer::set_maintainer_edits;
pub(crate) use maintainer::{maintainer_branches, may_edit_branch};
pub use merge::{
    MergeOutcome, MergePullRequest, MergeResult, MergeSettings, MergeStyle, get_merge_settings,
    merge_pull_request, set_merge_settings,
};
pub use merge_template::template_path;
pub use mergeability::{Mergeability, MergeabilityFailure};
pub use pick::{
    PickCommit, PickKind, PickOutcome, PickedBranch, RevertPullRequest, pick_commit, revert_pull_request,
};
pub use propose::{ProposeChange, ProposeOutcome, Proposed, propose_change, propose_codes};
pub use query::{
    CountPullRequests, DiffScope, ListPullCommits, ListPullRequests, ListedPullRequest, PullDiff,
    PullDiffRequest, PullStateFilter, ReviewFilter, count_pull_requests, get_pull_diff, list_pull_commits,
    list_pull_requests,
};
pub use recent::{RECENT_MAX, RECENT_WINDOW, RecentBranch, list_recent_branches};
pub use review_comments::{
    CodeContext, CreateReviewComment, DiffSide, ListReviewThreads, ReplyToThread, Resolution, ReviewComment,
    ReviewThread, ThreadFilter, ThreadOrigin, ThreadRef, TimelineThread, create_review_comment,
    get_review_thread, list_review_threads, reopen_thread, reply_to_thread, resolve_thread,
};
pub use review_requests::{
    RequestedTeam, ReviewRequestChange, ReviewRequestView, list_review_requests, remove_review_requests,
    request_reviews,
};
pub(crate) use review_timeline::timeline_details;
pub use reviews::{
    DismissReason, DismissReview, Dismissal, Review, ReviewDecision, ReviewSettings, ReviewState,
    ReviewSummary, ReviewTarget, ReviewVerdict, ReviewerState, ReviewerStatus, SubmitReview, discard_review,
    dismiss_review, get_review_settings, get_review_summary, list_reviews, set_review_settings, start_review,
    submit_review,
};
pub use state::{close_pull_request, reopen_pull_request};
pub use suggestions::{
    AppliedSuggestions, ApplySuggestions, MAX_SUGGESTIONS, apply_suggestions, suggestion_codes, suggestion_of,
};
pub use track::sync_pull_request;
pub(crate) use track::track_push;
pub use undismiss::{UndismissReview, undismiss_review};
pub use update::{UpdatePullRequest, update_pull_request};
pub use update_branch::{
    UpdateBranch, UpdateMethod, UpdateOutcome, UpdatedBranch, try_update_branch, update_branch,
};

pub use viewed::{SetFileViewed, VIEWED_MAX, ViewedFile, list_viewed_files, set_file_viewed};

use cove_store::Timestamp;
use cove_store::pulls::{self as store, PullRow};
use cove_store::repos as repo_store;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, RepositoryUpdated};
use crate::issues::{self, Issue, IssueKind, IssueRef, IssueState};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

/// Stable codes of this module (next to those of [`crate::codes`]).
pub mod codes {
    /// Head and base are the same branch.
    pub const SAME_BRANCH: &str = "same_branch";
    /// The two branches have no common history.
    pub const NO_MERGE_BASE: &str = "no_merge_base";
    /// The head has no commit the base lacks: nothing to merge.
    pub const NO_CHANGES: &str = "no_changes";
    /// An open pull request from the same head to the same base exists.
    pub const PULL_REQUEST_EXISTS: &str = "pull_request_exists";
    /// The pull request is merged or closed and cannot be changed this way.
    pub const NOT_OPEN: &str = "not_open";
    /// The pull request is inside one repository: maintainer edits only concern pull requests from forks.
    pub const SAME_REPOSITORY: &str = "same_repository";
    /// A conflicted file has no resolution, or a resolution names a file that does not conflict.
    pub const UNRESOLVED_CONFLICTS: &str = "unresolved_conflicts";
    /// The pull request is not merged (a revert needs the merge).
    pub const NOT_MERGED: &str = "not_merged";
    /// The pull request is merged (it cannot be closed, reopened or merged again).
    pub const MERGED: &str = "merged";
    /// The pull request is a draft and cannot be merged.
    pub const DRAFT: &str = "draft";
    /// The head branch does not exist.
    pub const HEAD_DELETED: &str = "head_deleted";
    /// The base branch does not exist.
    pub const BASE_MISSING: &str = "base_missing";
    /// The head is reachable from the base: nothing is left to merge or to propose.
    pub const HEAD_IN_BASE: &str = "head_in_base";
    /// The head moved since the caller looked (`expected_head`).
    pub const HEAD_CHANGED: &str = "head_changed";
    /// The merge style is not allowed in this repository.
    pub const STYLE_NOT_ALLOWED: &str = "style_not_allowed";
    /// The base is not a fast-forward of the head (style `fast_forward_only`).
    pub const NOT_FAST_FORWARD: &str = "not_fast_forward";
    /// The commits include a merge commit (style `rebase`).
    pub const REBASE_NOT_POSSIBLE: &str = "rebase_not_possible";
    /// More commits than a rebase replays.
    pub const TOO_MANY_COMMITS: &str = "too_many_commits";
    /// The two branches have no common history.
    pub const UNRELATED: &str = "unrelated";
    /// Updating the head branch conflicts in some files (the files come with `try_update_branch`).
    pub const MERGE_CONFLICTS: &str = "merge_conflicts";
    /// The head already contains the base: nothing to update.
    pub const UP_TO_DATE: &str = "up_to_date";
    /// The pull request is from a repository of the base's fork network, and `head_repo` names a repository
    /// that is not in it or that is not the base's own (E11.14).
    pub const HEAD_REPOSITORY_UNRELATED: &str = "head_repository_unrelated";
    /// The pull request is from another repository: the head branch cannot be updated from here (E11.14).
    pub const CROSS_REPOSITORY: &str = "cross_repository";
    /// The author of a pull request cannot approve it or ask for changes on it (E11.9).
    pub const OWN_PULL_REQUEST: &str = "own_pull_request";
    /// Only an approval or a change request can be dismissed (E11.9).
    pub const NOT_DISMISSABLE: &str = "not_dismissable";
    /// The review is dismissed already (E11.9).
    pub const ALREADY_DISMISSED: &str = "already_dismissed";
    /// The user or team cannot be asked to review: no access to the pull requests (E11.10).
    pub const NOT_REQUESTABLE: &str = "not_requestable";
    /// The file is no part of the diff of the pull request on that side (E11.8).
    pub const NOT_IN_DIFF: &str = "not_in_diff";
    /// The file is not text, so lines cannot be commented (E11.8).
    pub const NOT_TEXT: &str = "not_text";
}

/// The title prefixes that make a pull request a draft unless the context says otherwise (Gitea's).
pub const DEFAULT_DRAFT_PREFIXES: [&str; 2] = ["WIP:", "[WIP]"];

/// The length in bytes of the draft prefix `title` starts with (case-insensitive, after leading white
/// space), `None` when it has none.
pub(crate) fn title_prefix(title: &str, prefixes: &[String]) -> Option<usize> {
    let trimmed = title.trim_start();
    let lead = title.len() - trimmed.len();
    prefixes.iter().find_map(|prefix| {
        let head = trimmed.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix).then_some(lead + prefix.len())
    })
}

/// `title` without its draft prefixes (as many as it starts with) and the white space after them.
pub(crate) fn strip_draft_prefixes(title: &str, prefixes: &[String]) -> String {
    let mut rest = title;
    while let Some(n) = title_prefix(rest, prefixes) {
        rest = rest[n..].trim_start();
    }
    rest.trim().to_owned()
}

/// The state of a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    /// Open.
    Open,
    /// Merged: closed and its work is on the base branch.
    Merged,
    /// Closed without merging.
    Closed,
}

/// A pull request: the issue it is and what it adds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullRequest {
    /// The issue: number, title, body, author, labels' owner, comment count, times. Its `state` is open
    /// or closed (merged is closed).
    #[serde(flatten)]
    pub issue: Issue,
    /// Open, merged or closed.
    pub pull_state: PullState,
    /// A draft.
    pub draft: bool,
    /// How the pull request got its head: from a branch, or by an AGit push (`refs/for/...`, no head branch:
    /// `head_branch` is then `<user>/<topic>` and the head is [`PullRequest::pull_ref`]).
    pub flow: PullFlow,
    /// The head branch (short name).
    pub head_branch: String,
    /// The head tip as tracked (the last known one while the branch does not exist).
    pub head_commit: String,
    /// The head branch does not exist (deleted after the pull request was opened).
    pub head_deleted: bool,
    /// The base branch (short name).
    pub base_branch: String,
    /// The base tip as tracked.
    pub base_commit: String,
    /// The merge base of the two tracked tips; `None`: unrelated histories.
    pub merge_base: Option<String>,
    /// When it was merged.
    pub merged_at: Option<Timestamp>,
    /// The commit that holds the work on the base branch (set by the merge services).
    pub merge_commit: Option<String>,
    /// Whether the head merges into the base without conflicts, from the cache of the job.
    pub mergeability: Mergeability,
    /// The combined commit status of the head commit, when anything was reported for it (E12.3).
    pub status: Option<crate::statuses::CommitStatusSummary>,
    /// The repository of the head branch when it is not the base repository (a fork or its parent).
    pub head_repository: Option<PullHeadRepository>,
    /// How to check the pull request out with git.
    pub checkout: PullCheckout,
    /// What stops the merge under the protection rules of the base branch (E11.17, E11.18), for the actor
    /// who asked. Filled by [`get_pull_request`] for open pull requests; empty in lists.
    pub blockers: Vec<MergeBlocker>,
    /// The schedule that merges the pull request when it is ready (E11.28). Filled by [`get_pull_request`]
    /// for open pull requests; `None` in lists.
    pub auto_merge: Option<AutoMerge>,
    /// For a pull request from another repository: people with write access to the base repository may change
    /// the head branch (E11.32). Always true for a pull request inside one repository (nothing to allow).
    pub allow_maintainer_edits: bool,
}

/// How a pull request got its head (Gitea's `PullRequestFlow`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PullFlow {
    /// From a branch of this or another repository.
    Branch,
    /// By `git push origin HEAD:refs/for/<target>` (E02.15): no branch, the head lives in `refs/pull/<n>/head`.
    Agit,
}

/// The repository the head branch of a cross-repository pull request lives in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullHeadRepository {
    /// The repository; `None` after it was deleted (the pull request keeps working: its commits are in
    /// the base repository).
    pub id: Option<cove_store::ids::RepoId>,
    /// `owner/name`, as of now while the repository exists, else as of the last look.
    pub full_name: String,
    /// The repository was deleted.
    pub deleted: bool,
}

/// How to check a pull request out: the reference of the base repository that follows its head, and the git
/// commands (the remote is assumed to be called `origin`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullCheckout {
    /// `refs/pull/<number>/head`; readable by whoever may read the base repository.
    pub reference: String,
    /// The local branch the commands create, `pr-<number>`.
    pub branch: String,
    /// `git fetch origin pull/<number>/head:pr-<number>`.
    pub fetch_command: String,
    /// `git switch pr-<number>`.
    pub switch_command: String,
}

impl PullCheckout {
    /// The checkout hints of pull request `number`.
    #[must_use]
    pub fn of(number: i64) -> Self {
        Self {
            reference: cove_git::pulls::pull_head_ref(number),
            branch: format!("pr-{number}"),
            fetch_command: format!("git fetch origin pull/{number}/head:pr-{number}"),
            switch_command: format!("git switch pr-{number}"),
        }
    }
}

impl PullRequest {
    /// The reference that follows the head: `refs/pull/<number>/head`.
    pub fn pull_ref(&self) -> String {
        cove_git::pulls::pull_head_ref(self.issue.number)
    }

    /// The head lives in another repository (also when that was deleted).
    pub fn is_cross_repository(&self) -> bool {
        self.head_repository.is_some()
    }

    /// The head is not a branch of this repository (a fork's branch, or an AGit push): it is read from
    /// `refs/pull/<n>/head`, and this repository cannot move or delete it.
    pub fn head_is_elsewhere(&self) -> bool {
        self.head_repository.is_some() || self.flow == PullFlow::Agit
    }
}

pub(crate) fn state_of(issue_closed: bool, pull: &PullRow) -> PullState {
    match (issue_closed, pull.merged_at) {
        (false, _) => PullState::Open,
        (true, Some(_)) => PullState::Merged,
        (true, None) => PullState::Closed,
    }
}

/// Builds the output from the rows (`mergeability` decided by the caller, see [`mergeability::of`]).
pub(crate) fn pull_from_rows(
    ctx: &Ctx,
    issue: Issue,
    pull: PullRow,
    mergeability: Mergeability,
) -> PullRequest {
    let head_repository = pull
        .head_repository_label
        .as_ref()
        .map(|label| PullHeadRepository {
            id: pull.head_repository_id,
            full_name: label.clone(),
            deleted: pull.head_repository_id.is_none(),
        });
    PullRequest {
        pull_state: state_of(issue.state == IssueState::Closed, &pull),
        draft: pull.is_draft || title_prefix(&issue.title, ctx.draft_prefixes()).is_some(),
        checkout: PullCheckout::of(issue.number),
        head_repository,
        issue,
        flow: if pull.is_agit() {
            PullFlow::Agit
        } else {
            PullFlow::Branch
        },
        head_branch: pull.head_branch,
        head_commit: pull.head_commit,
        head_deleted: pull.head_deleted,
        base_branch: pull.base_branch,
        base_commit: pull.base_commit,
        merge_base: pull.merge_base,
        merged_at: pull.merged_at,
        merge_commit: pull.merge_commit,
        mergeability,
        status: None,
        blockers: Vec::new(),
        auto_merge: None,
        allow_maintainer_edits: pull.allow_maintainer_edits,
    }
}

/// The pull request `pull` names.
///
/// Errors: `NotFound` (also for an issue that is no pull request, a unit that is off and a number that does
/// not exist), `Unauthenticated`, `Forbidden`.
pub async fn get_pull_request(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<PullRequest, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, kind) = issues::read_issue(ctx, &mut resolver, &pull).await?;
    if kind != IssueKind::PullRequest {
        return Err(Error::NotFound);
    }
    let pull_row = store::get(ctx.store().reader(), row.id).await?.ok_or_else(|| {
        tracing::error!(issue = %row.id, "a pull request issue has no pull request row");
        Error::Internal
    })?;
    let mergeability = mergeability::of(ctx, row.is_closed, &pull_row).await?;
    let repository = row.repository_id;
    let issue_id = row.id;
    let closed = row.is_closed;
    let mut found = pull_from_rows(ctx, issues::issue_from_row(row)?, pull_row, mergeability);
    if !closed {
        found.blockers = blockers::evaluate(
            ctx,
            actor,
            repository,
            issue_id,
            &found.base_branch,
            &found.base_commit,
            &found.head_commit,
        )
        .await?
        .blockers;
    }
    if !closed
        && let Some(scheduled) = cove_store::pull_auto_merge::get(ctx.store().reader(), issue_id).await?
    {
        found.auto_merge = Some(auto_merge::view(ctx, found.issue.number, scheduled).await?);
    }
    found.status = crate::statuses::summaries_of_commits(ctx, repository, &[found.head_commit.clone()])
        .await?
        .into_iter()
        .next()
        .flatten();
    // The name of a head repository that exists is its current one (it may have been renamed or moved).
    if let Some(head) = found.head_repository.as_mut()
        && let Some(id) = head.id
        && let Some(live) = repo_store::get(ctx.store().reader(), id).await?
    {
        head.full_name = format!("{}/{}", live.owner_name, live.name);
    }
    Ok(found)
}

/// Whether the pull requests unit of a repository is on. Whoever may see the repository may ask.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository).
pub async fn pull_requests_enabled(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<bool, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(granted.row().pull_requests_enabled)
}

/// Switches the pull requests unit of a repository on or off (admins of the repository; also while
/// archived). Off, every pull request service answers `NotFound` for it, pushes stop tracking its pull
/// requests and no hint is printed; the pull requests stay stored. Setting the current state changes
/// nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository). Publishes
/// [`Event::RepositoryUpdated`] with `pull_requests_enabled` when it changed.
pub async fn set_pull_requests_enabled(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    enabled: bool,
) -> Result<bool, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let row = granted.into_row();
    if row.pull_requests_enabled == enabled {
        return Ok(enabled);
    }
    let now = uow.now();
    repo_store::set_pull_requests_enabled(uow.tx(), row.id, enabled, now).await?;
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        row.id,
        row.owner_id,
        row.name,
        None,
        vec!["pull_requests_enabled"],
    )));
    uow.commit().await?;
    Ok(enabled)
}

/// The unit the pull request services check.
pub(crate) const UNIT: Unit = Unit::PullRequests;
