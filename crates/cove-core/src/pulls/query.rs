//! Reading pull requests (E11.6): lists, commits, diffs.
//!
//! # Lists
//!
//! [`list_pull_requests`] is `issues::list_issues` for pull requests: the same filters (author, text, labels,
//! milestone, assignee, mentions, dates, projects, due dates), sort, cursors and visibility rules, plus
//! [`PullStateFilter`] (open, merged, closed without merging, closed or merged, all), the draft flag, the head
//! and the base branch; `IssueQuery::kind` and `IssueQuery::state` are overwritten. One more query adds the
//! pull request columns for the whole page. The count of open and closed is [`count_pull_requests`].
//!
//! **Reviews (E11.9, E11.10):** [`ListPullRequests::review`] (`approved`, `changes_requested`,
//! `review_required`) and [`ListPullRequests::review_requested_from_me`] are conditions of
//! `cove_store::pulls::PullFilter` (`EXISTS` over the tables of reviews and review requests); the issue
//! filters and the cursors stay as they are.
//!
//! # Commits and diffs
//!
//! [`list_pull_commits`] is `code::list_commits` of the head tip without what the merge base reaches, newest
//! first, with the cursor of that service (tied to the tips: a push between two pages makes the old cursor
//! `Invalid`; start again). [`get_pull_diff`] answers through the structured diff model of `code::compare` and
//! `code::get_diff`, for a [`DiffScope`]: the whole pull request (three-dot, base tip to head tip: what the
//! head did since the merge base), one commit (against its first parent) or a range of commits. The viewer
//! needs read access to the code unit as well (the pull request unit alone is not enough to read files).
//! Commits are checked to belong to the pull request (`Invalid commit not_in_pull`).
//!
//! The timeline with pushes and force pushes is `issues::list_timeline` (entries `PullPushed`,
//! `PullForcePushed`, `PullHeadDeleted`, `PullHeadRestored`, `PullBaseChanged`, drafts).

use cove_store::ids::IssueId;
use cove_store::pulls::{self as store, PullRow};
use serde::{Deserialize, Serialize};

use super::{PullRequest, PullState, state_of};
use crate::actor::Actor;
use crate::code::{self, Compare, CompareMode, Diff, DiffView, GIT_TIMEOUT, GetDiff, ListCommits, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::issues::{
    self, IssueCounts, IssueKind, IssueQuery, IssueRef, ListedIssue, PullConditions, StateFilter,
};
use crate::page::{Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::Resolver;

/// Which pull requests by state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullStateFilter {
    /// Open ones. The default.
    #[default]
    Open,
    /// Merged ones.
    Merged,
    /// Closed without merging.
    Closed,
    /// Closed or merged.
    Finished,
    /// All.
    All,
}

/// Input of [`list_pull_requests`] and [`count_pull_requests`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ListPullRequests {
    /// The issue filters, the sort and the order. Its `kind` and `state` are not used.
    pub filters: IssueQuery,
    /// The state; open by default (ignored by [`count_pull_requests`]).
    pub state: PullStateFilter,
    /// Only drafts (`true`) or only pull requests that are not drafts (`false`).
    pub draft: Option<bool>,
    /// Only pull requests from this head branch.
    pub head: Option<String>,
    /// Only pull requests into this base branch.
    pub base: Option<String>,
    /// Only pull requests in this review state (E11.9).
    pub review: Option<ReviewFilter>,
    /// Only pull requests a review is requested for from the actor or one of their teams (E11.10).
    pub review_requested_from_me: bool,
}

/// The review state a list of pull requests is filtered by. The rule is the one of the review summary
/// (`reviews::get_review_summary`): per reviewer the latest decisive review that is not dismissed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFilter {
    /// At least one approval and no change request.
    Approved,
    /// At least one change request.
    ChangesRequested,
    /// Neither: nobody has decided (or every decision was dismissed).
    ReviewRequired,
}

impl ListPullRequests {
    /// All open pull requests of one repository.
    pub fn in_repo(repo: impl Into<RepoRef>) -> Self {
        let mut query = Self::default();
        query.filters.repo = Some(repo.into());
        query
    }

    fn issue_query(&self, ctx: &Ctx, with_state: bool, me: Option<crate::UserId>) -> IssueQuery {
        let mut query = self.filters.clone();
        query.kind = IssueKind::PullRequest;
        let (state, merged) = match (with_state, self.state) {
            (false, _) | (_, PullStateFilter::All) => (StateFilter::All, None),
            (_, PullStateFilter::Open) => (StateFilter::Open, None),
            (_, PullStateFilter::Merged) => (StateFilter::Closed, Some(true)),
            (_, PullStateFilter::Closed) => (StateFilter::Closed, Some(false)),
            (_, PullStateFilter::Finished) => (StateFilter::Closed, None),
        };
        query.state = state;
        query.pull = PullConditions {
            merged,
            draft: self.draft,
            draft_prefixes: ctx.draft_prefixes().to_vec(),
            head: self
                .head
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(str::to_owned),
            base: self
                .base
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .map(str::to_owned),
            review: self.review.map(|r| match r {
                ReviewFilter::Approved => cove_store::reviews::ReviewStateFilter::Approved,
                ReviewFilter::ChangesRequested => cove_store::reviews::ReviewStateFilter::ChangesRequested,
                ReviewFilter::ReviewRequired => cove_store::reviews::ReviewStateFilter::ReviewRequired,
            }),
            requested_from: me.filter(|_| self.review_requested_from_me),
        };
        query
    }
}

/// Alias kept for readability: [`count_pull_requests`] takes the same input.
pub type CountPullRequests = ListPullRequests;

/// A pull request of a list: the issue with its repository, and the pull request columns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ListedPullRequest {
    /// The issue and its repository.
    #[serde(flatten)]
    pub listed: ListedIssue,
    /// Open, merged or closed.
    pub pull_state: PullState,
    /// A draft.
    pub draft: bool,
    /// The head branch.
    pub head_branch: String,
    /// The base branch.
    pub base_branch: String,
    /// The head tip as tracked.
    pub head_commit: String,
    /// The head branch does not exist.
    pub head_deleted: bool,
    /// When it was merged.
    pub merged_at: Option<cove_store::Timestamp>,
}

/// One page of pull requests in the order of the query: those of one repository, or of every repository
/// the actor may read.
///
/// Errors: as for [`issues::list_issues`] (`NotFound` for a repository or unit that may not be seen,
/// `Invalid` on `text` and `cursor`).
pub async fn list_pull_requests(
    ctx: &Ctx,
    actor: &Actor,
    query: ListPullRequests,
    page: PageRequest,
) -> Result<Page<ListedPullRequest>, Error> {
    let me = requested_user(actor, &query)?;
    let found = issues::list_issues(ctx, actor, query.issue_query(ctx, true, me), page).await?;
    let ids: Vec<IssueId> = found.items.iter().map(|item| item.issue.id).collect();
    let rows = store::get_many(ctx.store().reader(), &ids).await?;
    let items = found
        .items
        .into_iter()
        .map(|listed| {
            let pull = rows
                .iter()
                .find(|row| row.issue_id == listed.issue.id)
                .cloned()
                .ok_or(Error::Internal)?;
            Ok(listed_pull(ctx, listed, pull))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page {
        items,
        next_cursor: found.next_cursor,
    })
}

fn listed_pull(ctx: &Ctx, listed: ListedIssue, pull: PullRow) -> ListedPullRequest {
    ListedPullRequest {
        pull_state: state_of(listed.issue.state == issues::IssueState::Closed, &pull),
        draft: pull.is_draft || super::title_prefix(&listed.issue.title, ctx.draft_prefixes()).is_some(),
        head_branch: pull.head_branch,
        base_branch: pull.base_branch,
        head_commit: pull.head_commit,
        head_deleted: pull.head_deleted,
        merged_at: pull.merged_at,
        listed,
    }
}

/// The numbers of open and of closed (merged included) pull requests for the filters of `query` (its
/// `state` and the sort are ignored), with the visibility of [`list_pull_requests`].
///
/// Errors: as for [`list_pull_requests`] but for the cursor.
pub async fn count_pull_requests(
    ctx: &Ctx,
    actor: &Actor,
    query: ListPullRequests,
) -> Result<IssueCounts, Error> {
    let me = requested_user(actor, &query)?;
    issues::count_issues(ctx, actor, query.issue_query(ctx, false, me)).await
}

/// The user "review requested from me" means: the actor, who must be a user then.
fn requested_user(actor: &Actor, query: &ListPullRequests) -> Result<Option<crate::UserId>, Error> {
    if !query.review_requested_from_me {
        return Ok(None);
    }
    actor.user_id().map(Some).ok_or(Error::Unauthenticated)
}

/// Input of [`list_pull_commits`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListPullCommits {
    /// The pull request.
    pub pull: IssueRef,
    /// Also count the commits (cached; unknown when it takes long).
    pub with_total: bool,
    /// The page (30 commits by default, at most 100).
    pub page: PageRequest,
}

/// The pull request and its tips, for the services that read git: the pull request `pull` names, read for
/// the pull requests unit.
async fn load(ctx: &Ctx, actor: &Actor, pull: &IssueRef) -> Result<PullRequest, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (_granted, _row, kind) = issues::read_issue(ctx, &mut resolver, pull).await?;
    if kind != IssueKind::PullRequest {
        return Err(Error::NotFound);
    }
    super::get_pull_request(ctx, actor, pull.clone()).await
}

/// The commits of a pull request, newest first: the head tip without what the merge base reaches.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (also: no read access to the code unit);
/// `Invalid` on `cursor`; `DeadlineExceeded`.
pub async fn list_pull_commits(
    ctx: &Ctx,
    actor: &Actor,
    input: ListPullCommits,
) -> Result<code::CommitList, Error> {
    let pull = load(ctx, actor, &input.pull).await?;
    let repo = pull.issue.repository;
    // The code unit too: the commits are code.
    code::authorize(ctx, actor, &RepoRef::Id(repo)).await?;
    let mut list = ListCommits::new(RepoRef::Id(repo), Some(pull.head_commit.clone()));
    list.exclude = vec![
        pull.merge_base
            .clone()
            .unwrap_or_else(|| pull.base_commit.clone()),
    ];
    list.with_total = input.with_total;
    list.page = input.page;
    code::list_commits_for(ctx, repo, list).await
}

/// What part of a pull request a diff shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum DiffScope {
    /// The whole pull request: what the head did since the merge base (`base...head`).
    #[default]
    Whole,
    /// One commit of the pull request, against its first parent.
    Commit {
        /// The commit (hexadecimal id).
        commit: String,
    },
    /// The changes of the commits after `from` up to and including `to`: the difference between the tree
    /// of `from` (the merge base when absent) and the tree of `to`. Both belong to the pull request, and
    /// `from` is reachable from `to`.
    Range {
        /// Where to start (exclusive); `None`: the start of the pull request.
        from: Option<String>,
        /// Where to end (inclusive).
        to: String,
    },
}

/// Input of [`get_pull_diff`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullDiffRequest {
    /// The pull request.
    pub pull: IssueRef,
    /// What part to show.
    pub scope: DiffScope,
    /// What to show of the diff and which page of it.
    pub view: DiffView,
}

/// The diff of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullDiff {
    /// The scope that was shown.
    pub scope: DiffScope,
    /// The head tip of the pull request when the diff was read.
    pub head_commit: String,
    /// The base tip.
    pub base_commit: String,
    /// The merge base.
    pub merge_base: Option<String>,
    /// The structured diff (statistics, files, hunks, cursors: `code::Diff`).
    pub diff: Diff,
}

fn is_hex_id(text: &str) -> bool {
    (4..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Checks that `commits` (full or abbreviated ids as given) belong to the pull request; returns them
/// resolved to full ids.
pub(super) async fn members(
    ctx: &Ctx,
    pull: &PullRequest,
    field: &'static str,
    commits: &[&str],
) -> Result<Vec<String>, Error> {
    let repo = pull.issue.repository;
    let mut full = Vec::with_capacity(commits.len());
    for given in commits {
        if !is_hex_id(given) {
            return Err(Error::invalid(field, codes::INVALID));
        }
        let revision = ctx
            .repos()
            .resolve_revision(repo.get(), given, library_deadline(GIT_TIMEOUT))
            .await
            .map_err(|e| match e {
                cove_git::GitError::RevisionNotFound => Error::invalid(field, codes::UNKNOWN),
                other => git_error(repo, "resolve a commit", other),
            })?;
        full.push(revision.commit.to_hex());
    }
    let inside = ctx
        .repos()
        .pull_contains(
            repo.get(),
            &pull.head_commit,
            pull.merge_base.as_deref(),
            full.clone(),
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "check the commits of a pull request", e))?;
    if inside.iter().any(|inside| !inside) {
        return Err(Error::invalid(field, "not_in_pull"));
    }
    Ok(full)
}

/// The diff of a pull request, a commit of it or a range of its commits, through the structured diff
/// model.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no read access to the code unit either);
/// `Invalid` on `commit`, `from` and `to` (`invalid`, `unknown`, `not_in_pull`), `range` (`order`: `from`
/// is not reachable from `to`), `base` (`no_merge_base`), `paths`, `cursor`; `DeadlineExceeded`.
pub async fn get_pull_diff(ctx: &Ctx, actor: &Actor, input: PullDiffRequest) -> Result<PullDiff, Error> {
    let pull = load(ctx, actor, &input.pull).await?;
    let repo = RepoRef::Id(pull.issue.repository);
    let diff = match &input.scope {
        DiffScope::Whole => {
            code::compare(
                ctx,
                actor,
                Compare {
                    repo,
                    base: pull.base_commit.clone(),
                    head: Some(pull.head_commit.clone()),
                    mode: CompareMode::ThreeDot,
                    view: input.view,
                    commits: Some(1),
                    with_counts: false,
                },
            )
            .await?
            .diff
        }
        DiffScope::Commit { commit } => {
            let full = members(ctx, &pull, "commit", &[commit]).await?;
            code::get_diff(
                ctx,
                actor,
                GetDiff {
                    repo,
                    rev: Some(full[0].clone()),
                    parent: None,
                    view: input.view,
                },
            )
            .await?
        }
        DiffScope::Range { from, to } => {
            let mut given = vec![to.as_str()];
            given.extend(from.as_deref());
            let full = members(ctx, &pull, "to", &given).await?;
            let (to_full, from_full) = (full[0].clone(), full.get(1).cloned());
            if let Some(from_full) = &from_full {
                let ordered = ctx
                    .repos()
                    .is_ancestor_of(
                        pull.issue.repository.get(),
                        from_full,
                        &to_full,
                        library_deadline(GIT_TIMEOUT),
                    )
                    .await
                    .map_err(|e| git_error(pull.issue.repository, "order two commits", e))?;
                if !ordered {
                    return Err(Error::invalid("range", "order"));
                }
            }
            let start = from_full
                .or_else(|| pull.merge_base.clone())
                .unwrap_or_else(|| pull.base_commit.clone());
            code::compare(
                ctx,
                actor,
                Compare {
                    repo,
                    base: start,
                    head: Some(to_full),
                    mode: CompareMode::TwoDot,
                    view: input.view,
                    commits: Some(1),
                    with_counts: false,
                },
            )
            .await?
            .diff
        }
    };
    Ok(PullDiff {
        scope: input.scope,
        head_commit: pull.head_commit,
        base_commit: pull.base_commit,
        merge_base: pull.merge_base,
        diff,
    })
}
