//! Issue queries (E10.2): [`list_issues`] and [`count_issues`], for one repository or across every
//! repository the actor may read ("my issues").
//!
//! # What is shown
//!
//! - **One repository** (`repo` set): the access check of the repository for the unit of `kind` (as for
//!   [`super::get_issue`]); a repository that may not be read or whose unit is off is `NotFound`.
//! - **Across repositories** (`repo` not set): exactly the issues of the repositories the actor may read
//!   (`repos::access::Resolver::listing`, the SQL twin of the access decision) whose issues unit is on;
//!   a token needs `read:issue` (`read:repository` for pull requests) and keeps its repository
//!   restriction. Anonymous actors see the public ones, unless the instance requires signing in.
//!
//! # Filters
//!
//! `kind` (issues by default), `state` (open by default), `author` (a user name), `text` (words, at most [`TEXT_MAX_LEN`]
//! characters), `created_from`/`created_until` and `updated_from`/`updated_until` (from inclusive, until
//! exclusive), `labels` (all of them, by name), `milestone` (by title) or `no_milestone`, `assignee` or
//! `no_assignee` (by user name), `mentioned` (a user name; E10.4 to E10.6), `due_before`/`due_after`, `overdue` (open and past due now) and
//! `no_due_date` (E10.16), `project` or `no_project` (E21.4). All given filters apply together. `text` is a full-text search (SQLite FTS5, migration 0019) over
//! titles, bodies and comments: every word of the text must occur somewhere in the issue, as the start of
//! a word, without regard to case or accents; punctuation separates words and never reaches the FTS5
//! syntax; a text without a word matches nothing, a blank one is no filter.
//!
//! # Order and cursors
//!
//! [`IssueSort`] (`updated` by default, also `created` and `comments`) in the direction [`SortOrder`]
//! (newest or largest first by default). The cursor holds the sort, the direction and the key and id of
//! the last item; the next page starts after exactly that `(key, id)`, so it is stable while issues are
//! added or changed. A cursor of another sort or direction, or of another list, is `Invalid` on `cursor`.
//! The filters are not part of the cursor: keep them the same while paging.
//!
//! # Cost
//!
//! A page of one repository is two queries (the repository with the actor's grants, the page); a page
//! across repositories is one. [`count_issues`] answers the number of open and of closed issues for the
//! same filters (the state ignored), in the same number of queries.

use cove_store::Timestamp;
use cove_store::ids::{IssueId, ProjectId, RepoId};
use cove_store::issues::{self as store, IssueFilter, ListIssues, ListedIssue as StoredIssue, Where};
use serde::{Deserialize, Serialize};

use super::{Issue, IssueKind, IssueUser, issue_from_row};
use crate::actor::{Access, Actor, Scope};
use crate::ctx::Ctx;
use crate::discovery::SortOrder;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// The list name inside the cursors of [`list_issues`].
const ISSUES_LIST: &str = "issues";

/// The longest search text, in characters.
pub const TEXT_MAX_LEN: usize = 100;

/// Which issues by state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateFilter {
    /// Open ones. The default.
    #[default]
    Open,
    /// Closed ones.
    Closed,
    /// Both.
    All,
}

/// What a list is ordered by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSort {
    /// By creation time.
    Created,
    /// By the time of the last change of the issue or its timeline. The default.
    #[default]
    Updated,
    /// By the number of comments.
    Comments,
}

/// What [`list_issues`] and [`count_issues`] select. Every field narrows the result. Later work adds
/// fields (labels, milestone, assignee, mentions); a missing field in JSON is its default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct IssueQuery {
    /// One repository; `None`: every repository the actor may read.
    pub repo: Option<RepoRef>,
    /// Issues (the default) or pull requests.
    pub kind: IssueKind,
    /// The state; open by default.
    pub state: StateFilter,
    /// Only issues opened by this user (by name, without regard to case).
    pub author: Option<String>,
    /// Only issues whose title or body contains this text.
    pub text: Option<String>,
    /// Created at or after this time.
    pub created_from: Option<Timestamp>,
    /// Created before this time.
    pub created_until: Option<Timestamp>,
    /// Last changed at or after this time.
    pub updated_from: Option<Timestamp>,
    /// Last changed before this time.
    pub updated_until: Option<Timestamp>,
    /// Only issues that carry every one of these labels (by name, without regard to case; in a list
    /// across repositories each repository's label of that name counts).
    pub labels: Vec<String>,
    /// Only issues in the milestone with this title (without regard to case).
    pub milestone: Option<String>,
    /// Only issues without a milestone (`milestone` is then ignored).
    pub no_milestone: bool,
    /// Only issues assigned to this user (by name, without regard to case).
    pub assignee: Option<String>,
    /// Only issues with no assignee (`assignee` is then ignored).
    pub no_assignee: bool,
    /// Only issues that mention this user (by name) in the body or a comment, who could read them.
    pub mentioned: Option<String>,
    /// Only issues due before this time (E10.16).
    pub due_before: Option<Timestamp>,
    /// Only issues due at or after this time (E10.16).
    pub due_after: Option<Timestamp>,
    /// Only open issues that are past their due date now (E10.16).
    pub overdue: bool,
    /// Only issues without a due date (E10.16).
    pub no_due_date: bool,
    /// Only issues on the board of this project (E21.4); a project the actor may not see is `NotFound`.
    pub project: Option<ProjectId>,
    /// Only issues on no project board (`project` is then ignored).
    pub no_project: bool,
    /// The sort key ([`list_issues`] only).
    pub sort: IssueSort,
    /// The direction; `None`: descending (newest or largest first).
    pub order: Option<SortOrder>,
    /// What only pull requests have (E11.6); set by `crate::pulls`, ignored for issues.
    #[serde(skip)]
    pub(crate) pull: PullConditions,
}

/// The conditions of a list of pull requests that are not issue filters (`crate::pulls::list_pull_requests`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PullConditions {
    /// `Some(true)`: merged; `Some(false)`: not merged.
    pub(crate) merged: Option<bool>,
    /// Drafts or not.
    pub(crate) draft: Option<bool>,
    /// The title prefixes that make a pull request a draft.
    pub(crate) draft_prefixes: Vec<String>,
    /// From this head branch.
    pub(crate) head: Option<String>,
    /// Into this base branch.
    pub(crate) base: Option<String>,
    /// In this review state (E11.9).
    pub(crate) review: Option<cove_store::reviews::ReviewStateFilter>,
    /// A review is requested from this user or one of their teams (E11.10).
    pub(crate) requested_from: Option<crate::UserId>,
}

impl Default for IssueQuery {
    fn default() -> Self {
        Self {
            repo: None,
            kind: IssueKind::Issue,
            state: StateFilter::Open,
            author: None,
            text: None,
            created_from: None,
            created_until: None,
            updated_from: None,
            updated_until: None,
            labels: Vec::new(),
            milestone: None,
            no_milestone: false,
            assignee: None,
            no_assignee: false,
            mentioned: None,
            due_before: None,
            due_after: None,
            overdue: false,
            no_due_date: false,
            project: None,
            no_project: false,
            sort: IssueSort::Updated,
            order: None,
            pull: PullConditions::default(),
        }
    }
}

/// The repository of a listed issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueRepository {
    /// The id.
    pub id: RepoId,
    /// The name of its owner.
    pub owner: String,
    /// Its name.
    pub name: String,
}

/// An issue of a list, with its repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ListedIssue {
    /// The repository.
    pub repository: IssueRepository,
    /// The issue.
    #[serde(flatten)]
    pub issue: Issue,
}

/// The numbers of open and closed issues for a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct IssueCounts {
    /// Open issues.
    pub open: u64,
    /// Closed issues.
    pub closed: u64,
}

/// The cursor key: sort, direction, sort key and id of the last item.
#[derive(Serialize, Deserialize)]
struct Position(IssueSort, bool, i64, i64);

/// The query checked and turned into what the store needs, but for the scope.
struct Prepared {
    author: Option<String>,
    text: Option<String>,
    labels: Vec<String>,
    milestone: Option<String>,
    assignee: Option<String>,
    mentioned: Option<String>,
    overdue_at: Option<Timestamp>,
}

/// A name filter: trimmed, lowercase, `None` when empty.
fn lower(name: &Option<String>) -> Option<String> {
    name.as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_lowercase)
}

fn prepare(query: &IssueQuery, now: Timestamp) -> Result<Prepared, Error> {
    let text = query.text.as_deref().map(str::trim).unwrap_or_default();
    if text.chars().count() > TEXT_MAX_LEN {
        return Err(Error::invalid("text", codes::TOO_LONG));
    }
    let author = query.author.as_deref().map(str::trim).filter(|a| !a.is_empty());
    Ok(Prepared {
        author: author.map(str::to_ascii_lowercase),
        text: (!text.is_empty()).then(|| text.to_owned()),
        labels: query
            .labels
            .iter()
            .map(|label| label.trim().to_lowercase())
            .filter(|label| !label.is_empty())
            .collect(),
        milestone: lower(&query.milestone),
        assignee: lower(&query.assignee).map(|name| name.to_ascii_lowercase()),
        mentioned: lower(&query.mentioned).map(|name| name.to_ascii_lowercase()),
        overdue_at: query.overdue.then_some(now),
    })
}

fn filter<'a>(query: &'a IssueQuery, prepared: &'a Prepared, scope: Where<'a>) -> IssueFilter<'a> {
    let mut filter = IssueFilter::new(scope, query.kind.as_db());
    filter.closed = match query.state {
        StateFilter::Open => Some(false),
        StateFilter::Closed => Some(true),
        StateFilter::All => None,
    };
    filter.author_lower_name = prepared.author.as_deref();
    filter.text = prepared.text.as_deref();
    filter.created_from = query.created_from;
    filter.created_until = query.created_until;
    filter.updated_from = query.updated_from;
    filter.updated_until = query.updated_until;
    filter.labels = &prepared.labels;
    filter.milestone_lower_title = prepared.milestone.as_deref().filter(|_| !query.no_milestone);
    filter.no_milestone = query.no_milestone;
    filter.assignee_lower_name = prepared.assignee.as_deref().filter(|_| !query.no_assignee);
    filter.no_assignee = query.no_assignee;
    filter.mentioned_lower_name = prepared.mentioned.as_deref();
    filter.project = query.project.filter(|_| !query.no_project);
    filter.no_project = query.no_project;
    filter.pull = cove_store::pulls::PullFilter {
        merged: query.pull.merged,
        draft: query.pull.draft,
        title_prefixes: &query.pull.draft_prefixes,
        head_branch: query.pull.head.as_deref(),
        base_branch: query.pull.base.as_deref(),
        review: query.pull.review,
        requested_from: query.pull.requested_from,
    };
    filter.due = cove_store::issue_flags::DueFilter {
        before: query.due_before,
        after: query.due_after,
        overdue_at: prepared.overdue_at,
        none: query.no_due_date,
    };
    filter
}

/// Runs `run` with the scope of the query: the checked repository, or the listing of the actor.
async fn scoped<T>(
    ctx: &Ctx,
    actor: &Actor,
    query: &IssueQuery,
    run: impl AsyncFnOnce(Where<'_>) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    match &query.repo {
        Some(repo) => {
            let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
            let granted = resolver
                .authorize(Db::Reader(ctx.store()), row, Wanted::read(query.kind.unit()))
                .await?;
            run(Where::Repository(granted.row().id)).await
        }
        None => {
            if matches!(actor, Actor::Token(_)) {
                let category = query.kind.unit().scope_category();
                actor.require_scope(Scope::Category(Access::Read, category))?;
            }
            let listing = resolver.listing()?;
            run(Where::Visible {
                visible: listing.visible,
                only: listing.only.as_deref(),
            })
            .await
        }
    }
}

/// The project of the filter must be one the actor may see: else `NotFound`, as for the project itself.
async fn check_project(ctx: &Ctx, actor: &Actor, query: &IssueQuery) -> Result<(), Error> {
    match query.project.filter(|_| !query.no_project) {
        Some(project) => crate::projects::get_project(ctx, actor, project)
            .await
            .map(|_| ()),
        None => Ok(()),
    }
}

/// One page of issues, in the order of the query: those of one repository, or of every repository the
/// actor may read.
///
/// Errors: `NotFound` (one repository: it, or its unit, may not be seen), `Unauthenticated`, `Forbidden`
/// (a token without `read:issue`); `Invalid` on `text` (`too_long`) or `cursor`.
pub async fn list_issues(
    ctx: &Ctx,
    actor: &Actor,
    query: IssueQuery,
    page: PageRequest,
) -> Result<Page<ListedIssue>, Error> {
    let prepared = prepare(&query, ctx.now())?;
    check_project(ctx, actor, &query).await?;
    let descending = query.order.is_none_or(|order| order == SortOrder::Desc);
    let after = match &page.cursor {
        Some(cursor) => {
            let Position(sort, desc, key, id) = cursor.decode(ISSUES_LIST)?;
            if sort != query.sort || desc != descending {
                return Err(Error::invalid("cursor", codes::INVALID));
            }
            Some((key, IssueId::new(id)))
        }
        None => None,
    };
    let limit = page.limit();
    let rows = scoped(ctx, actor, &query, async |scope| {
        let rows = store::list(
            ctx.store().reader(),
            &ListIssues {
                filter: filter(&query, &prepared, scope),
                sort: match query.sort {
                    IssueSort::Created => store::Sort::Created,
                    IssueSort::Updated => store::Sort::Updated,
                    IssueSort::Comments => store::Sort::Comments,
                },
                descending,
                after,
                limit: limit + 1,
            },
        )
        .await?;
        Ok(rows)
    })
    .await?;
    let sort = query.sort;
    let key_of = |row: &StoredIssue| match sort {
        IssueSort::Created => row.issue.created_at.as_unix_millis(),
        IssueSort::Updated => row.issue.updated_at.as_unix_millis(),
        IssueSort::Comments => row.issue.comment_count,
    };
    let positions: Vec<i64> = rows.iter().map(key_of).collect();
    let items = rows
        .into_iter()
        .zip(positions)
        .map(|(row, key)| {
            let id = row.issue.id.get();
            let repository = IssueRepository {
                id: row.issue.repository_id,
                owner: row.owner_name,
                name: row.repository_name,
            };
            issue_from_row(row.issue).map(|issue| ((key, id), ListedIssue { repository, issue }))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |((key, id), _)| Cursor::encode(ISSUES_LIST, &Position(sort, descending, *key, *id)),
        |(_, item)| item,
    ))
}

/// The numbers of open and of closed issues for the filters of `query` (`state`, `sort` and `order` are
/// ignored), with the same visibility as [`list_issues`].
///
/// Errors: as for [`list_issues`] but for the cursor.
pub async fn count_issues(ctx: &Ctx, actor: &Actor, query: IssueQuery) -> Result<IssueCounts, Error> {
    let prepared = prepare(&query, ctx.now())?;
    check_project(ctx, actor, &query).await?;
    let (open, closed) = scoped(ctx, actor, &query, async |scope| {
        let counts = store::count_by_state(ctx.store().reader(), &filter(&query, &prepared, scope)).await?;
        Ok(counts)
    })
    .await?;
    Ok(IssueCounts { open, closed })
}

/// A label as a list shows it: the name and the colour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ListedLabel {
    /// The name as given.
    pub name: String,
    /// The colour, `#rrggbb`.
    pub color: String,
}

/// A listed issue with what its row shows besides: labels, assignees, milestone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DetailedIssue {
    /// The issue and its repository.
    #[serde(flatten)]
    pub listed: ListedIssue,
    /// The labels, by name.
    pub labels: Vec<ListedLabel>,
    /// The assignees, by name.
    pub assignees: Vec<IssueUser>,
    /// The title of its milestone.
    pub milestone: Option<String>,
}

/// [`list_issues`] with the labels, the assignees and the milestone of every issue of the page: three
/// more queries for the whole page (whatever its size), none when the page is empty. The visibility is
/// that of [`list_issues`]; the details belong to issues of the page, which the actor may read.
///
/// Errors: as for [`list_issues`].
pub async fn list_issues_detailed(
    ctx: &Ctx,
    actor: &Actor,
    query: IssueQuery,
    page: PageRequest,
) -> Result<Page<DetailedIssue>, Error> {
    let page = list_issues(ctx, actor, query, page).await?;
    let ids: Vec<IssueId> = page.items.iter().map(|item| item.issue.id).collect();
    let reader = ctx.store().reader();
    // The repository's labels and the organization's (E10.21) in one query.
    let labels = cove_store::labels::chips_of_issues(reader, &ids).await?;
    let assignees = cove_store::issue_links::assignees_of_issues(reader, &ids).await?;
    let milestones = cove_store::milestones::titles_of_issues(reader, &ids).await?;
    let next_cursor = page.next_cursor;
    let items = page
        .items
        .into_iter()
        .map(|listed| {
            let id = listed.issue.id;
            DetailedIssue {
                labels: labels
                    .iter()
                    .filter(|row| row.issue_id == id)
                    .map(|row| ListedLabel {
                        name: row.name.clone(),
                        color: row.color.clone(),
                    })
                    .collect(),
                assignees: assignees
                    .iter()
                    .filter(|row| row.issue_id == id)
                    .map(|row| IssueUser {
                        id: row.person.id,
                        name: row.person.name.clone(),
                        display_name: row.person.display_name.clone(),
                    })
                    .collect(),
                milestone: milestones
                    .iter()
                    .find(|(issue, _)| *issue == id)
                    .map(|(_, title)| title.clone()),
                listed,
            }
        })
        .collect();
    Ok(Page { items, next_cursor })
}
