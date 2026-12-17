//! Global search (E16.1): one query service for repositories, users, organizations, issues and pull
//! requests, with qualifiers ([`query`]) and exactly the permissions of the lists it is built from.
//!
//! The service adds no data access of its own. A query is taken apart ([`query::parse`]) and each kind of
//! result is answered by the list that already knows who may see what:
//!
//! | Kind | Answered by | Shows |
//! |---|---|---|
//! | [`SearchKind::Repositories`] | [`discovery::search_repositories`] | the repositories the actor may read |
//! | [`SearchKind::Users`] | [`discovery::search_users`] | active users (administrators: also disabled ones) |
//! | [`SearchKind::Organizations`] | [`discovery::search_organizations`] | the organizations the actor may see |
//! | [`SearchKind::Issues`], [`SearchKind::PullRequests`] | [`issues::list_issues`] | those of the repositories the actor may read whose unit is on |
//! | [`SearchKind::Code`] | [`index::search_code_index`] | files of the default branches the actor may read, when the instance indexes code (E16.2) |
//!
//! [`search`] answers one kind, one page at a time (the tabs of the search page, the `search` tool). The
//! cursor is the cursor of the list underneath, so keep the query and the kind the same while paging.
//! [`overview`] answers every kind with its first hits and says which kinds have more (the page without a
//! tab).
//!
//! Qualifiers a kind cannot have make that kind empty (see [`query`]). A `repo:` qualifier naming a
//! repository the actor may not see gives no hits, the same answer as for a repository that does not
//! exist. The default state of issues is *all*; `is:open` and `is:closed` narrow it.

pub mod index;
pub mod query;

use serde::Serialize;

pub use self::index::{CodeHit, CodeIndexSearch, CodeLine, enabled as code_enabled};

use self::query::{IsKind, IsState, ParsedQuery};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::discovery::{self, OrganizationSearch, RepositorySearch, Sort, SortOrder, UserSearch};
use crate::error::{Error, codes};
use crate::issues::{self, IssueKind, IssueQuery, IssueSort, ListedIssue, StateFilter};
use crate::orgs::Organization;
use crate::page::{Page, PageRequest};
use crate::repos::{self, RepoRef, Repository};
use crate::users::UserSummary;

/// What a search looks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SearchKind {
    /// Repositories by name and description.
    Repositories,
    /// Users by name and display name.
    Users,
    /// Organizations by name and display name.
    Organizations,
    /// Issues by title, body and comments.
    Issues,
    /// Pull requests by title, body and comments.
    PullRequests,
    /// Files of the default branches (the code index; only when the instance has it on).
    Code,
}

impl SearchKind {
    /// The name in URLs and tool inputs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Repositories => "repositories",
            Self::Users => "users",
            Self::Organizations => "organizations",
            Self::Issues => "issues",
            Self::PullRequests => "pull_requests",
            Self::Code => "code",
        }
    }

    /// Parses [`as_str`](Self::as_str).
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "repositories" => Self::Repositories,
            "users" => Self::Users,
            "organizations" => Self::Organizations,
            "issues" => Self::Issues,
            "pull_requests" => Self::PullRequests,
            "code" => Self::Code,
            _ => return None,
        })
    }

    /// Every kind, in the order of the tabs.
    pub const ALL: [SearchKind; 6] = [
        Self::Repositories,
        Self::Issues,
        Self::PullRequests,
        Self::Code,
        Self::Users,
        Self::Organizations,
    ];
}

/// One page of hits of one kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "page", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Results {
    /// Repositories.
    Repositories(Page<Repository>),
    /// Users.
    Users(Page<UserSummary>),
    /// Organizations.
    Organizations(Page<Organization>),
    /// Issues or pull requests (each hit says which, `issue.kind`).
    Issues(Page<ListedIssue>),
    /// Files with matching lines.
    Code(Page<CodeHit>),
}

fn empty<T>() -> Page<T> {
    Page {
        items: Vec::new(),
        next_cursor: None,
    }
}

fn blank_error() -> Error {
    Error::invalid("query", codes::REQUIRED)
}

/// Searches one kind of result.
///
/// Errors: `Invalid` on `query` (`required` when it is empty, `too_long`), on `text` or `cursor`;
/// `Unauthenticated` (an anonymous actor when the instance hides discovery or requires signing in);
/// `Forbidden` (a token without the scope of the kind); `Conflict` (`disabled`) for
/// [`SearchKind::Code`] when the instance does not index code.
pub async fn search(
    ctx: &Ctx,
    actor: &Actor,
    input: &str,
    kind: SearchKind,
    page: PageRequest,
) -> Result<Results, Error> {
    let parsed = query::parse(input)?;
    if parsed.text.is_empty() && !has_any_qualifier(&parsed) {
        return Err(blank_error());
    }
    discovery::gate(ctx, actor)?;
    run(ctx, actor, &parsed, kind, page).await
}

fn has_any_qualifier(parsed: &ParsedQuery) -> bool {
    parsed.repo.is_some()
        || parsed.owner.is_some()
        || parsed.has_issue_qualifiers()
        || parsed.has_code_qualifiers()
}

async fn run(
    ctx: &Ctx,
    actor: &Actor,
    parsed: &ParsedQuery,
    kind: SearchKind,
    page: PageRequest,
) -> Result<Results, Error> {
    Ok(match kind {
        SearchKind::Repositories => Results::Repositories(repositories(ctx, actor, parsed, page).await?),
        SearchKind::Users => Results::Users(users(ctx, actor, parsed, page).await?),
        SearchKind::Organizations => Results::Organizations(organizations(ctx, actor, parsed, page).await?),
        SearchKind::Issues => Results::Issues(issues_of(ctx, actor, parsed, IssueKind::Issue, page).await?),
        SearchKind::PullRequests => {
            Results::Issues(issues_of(ctx, actor, parsed, IssueKind::PullRequest, page).await?)
        }
        SearchKind::Code => Results::Code(code(ctx, actor, parsed, page).await?),
    })
}

fn text_of(parsed: &ParsedQuery) -> Option<String> {
    (!parsed.text.is_empty()).then(|| parsed.text.clone())
}

async fn repositories(
    ctx: &Ctx,
    actor: &Actor,
    parsed: &ParsedQuery,
    page: PageRequest,
) -> Result<Page<Repository>, Error> {
    if parsed.has_issue_qualifiers() || parsed.has_code_qualifiers() {
        return Ok(empty());
    }
    if let Some((owner, name)) = &parsed.repo {
        if parsed.owner.as_ref().is_some_and(|o| o != owner) {
            return Ok(empty());
        }
        // One repository by its name; the access check of `get_repository` decides whether it is seen.
        let found = match repos::get_repository(ctx, actor, RepoRef::name(owner.clone(), name.clone())).await
        {
            Ok(found) => found,
            Err(Error::NotFound | Error::Forbidden) => return Ok(empty()),
            Err(error) => return Err(error),
        };
        let matches = parsed.text.is_empty() || {
            let text = parsed.text.to_lowercase();
            found.name.to_lowercase().contains(&text) || found.description.to_lowercase().contains(&text)
        };
        return Ok(Page {
            items: if matches { vec![found] } else { Vec::new() },
            next_cursor: None,
        });
    }
    let search = RepositorySearch {
        text: text_of(parsed),
        owner: parsed.owner.clone(),
        topic: None,
        sort: Sort::Name,
        order: Some(SortOrder::Asc),
    };
    discovery::search_repositories(ctx, actor, search, page).await
}

/// Users and organizations have no repositories, states or labels: every qualifier empties them.
fn only_text(parsed: &ParsedQuery) -> bool {
    !has_any_qualifier(parsed)
}

async fn users(
    ctx: &Ctx,
    actor: &Actor,
    parsed: &ParsedQuery,
    page: PageRequest,
) -> Result<Page<UserSummary>, Error> {
    if !only_text(parsed) {
        return Ok(empty());
    }
    let search = UserSearch {
        text: text_of(parsed),
        sort: Sort::Name,
        order: Some(SortOrder::Asc),
    };
    discovery::search_users(ctx, actor, search, page).await
}

async fn organizations(
    ctx: &Ctx,
    actor: &Actor,
    parsed: &ParsedQuery,
    page: PageRequest,
) -> Result<Page<Organization>, Error> {
    if !only_text(parsed) {
        return Ok(empty());
    }
    let search = OrganizationSearch {
        text: text_of(parsed),
        sort: Sort::Name,
        order: Some(SortOrder::Asc),
    };
    discovery::search_organizations(ctx, actor, search, page).await
}

/// The list query of the issues (or pull requests) a parsed query asks for; `None` when the qualifiers
/// exclude the kind.
fn issue_query(parsed: &ParsedQuery, kind: IssueKind) -> Option<IssueQuery> {
    if parsed.owner.is_some() || parsed.has_code_qualifiers() {
        return None;
    }
    match (parsed.kind, kind) {
        (Some(IsKind::Issue), IssueKind::PullRequest) | (Some(IsKind::PullRequest), IssueKind::Issue) => {
            return None;
        }
        _ => {}
    }
    if parsed.state == Some(IsState::Merged) && kind == IssueKind::Issue {
        return None;
    }
    let mut query = IssueQuery {
        kind,
        state: match parsed.state {
            Some(IsState::Open) => StateFilter::Open,
            Some(IsState::Closed | IsState::Merged) => StateFilter::Closed,
            None => StateFilter::All,
        },
        author: parsed.author.clone(),
        text: text_of(parsed),
        labels: parsed.labels.clone(),
        milestone: parsed.milestone.clone(),
        assignee: parsed.assignee.clone(),
        mentioned: parsed.mentions.clone(),
        sort: IssueSort::Updated,
        ..Default::default()
    };
    if let Some((owner, name)) = &parsed.repo {
        query.repo = Some(RepoRef::name(owner.clone(), name.clone()));
    }
    if parsed.state == Some(IsState::Merged) {
        query.pull.merged = Some(true);
    }
    Some(query)
}

async fn issues_of(
    ctx: &Ctx,
    actor: &Actor,
    parsed: &ParsedQuery,
    kind: IssueKind,
    page: PageRequest,
) -> Result<Page<ListedIssue>, Error> {
    let Some(query) = issue_query(parsed, kind) else {
        return Ok(empty());
    };
    match issues::list_issues(ctx, actor, query, page).await {
        Ok(found) => Ok(found),
        // A repository that is not there or not seen, or whose unit is off: no hits, no hint.
        Err(Error::NotFound) => Ok(empty()),
        Err(error) => Err(error),
    }
}

async fn code(
    ctx: &Ctx,
    actor: &Actor,
    parsed: &ParsedQuery,
    page: PageRequest,
) -> Result<Page<CodeHit>, Error> {
    if parsed.has_issue_qualifiers() {
        return Ok(empty());
    }
    let input = CodeIndexSearch {
        query: parsed.text.clone(),
        repo: parsed.repo.clone(),
        owner: parsed.owner.clone(),
        language: parsed.language.clone(),
        path: parsed.path.clone(),
    };
    index::search_code_index(ctx, actor, input, page).await
}

/// A few hits of one kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Section<T> {
    /// The first hits.
    pub items: Vec<T>,
    /// There are more: search that kind for them.
    pub has_more: bool,
}

impl<T> Section<T> {
    fn of(page: Page<T>) -> Self {
        Self {
            has_more: page.next_cursor.is_some(),
            items: page.items,
        }
    }
}

/// The first hits of every kind (the page without a tab).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Overview {
    /// Repositories.
    pub repositories: Section<Repository>,
    /// Issues.
    pub issues: Section<ListedIssue>,
    /// Pull requests.
    pub pull_requests: Section<ListedIssue>,
    /// Files; `None` when the instance does not index code or the query has no text to find.
    pub code: Option<Section<CodeHit>>,
    /// Users.
    pub users: Section<UserSummary>,
    /// Organizations.
    pub organizations: Section<Organization>,
}

/// The most hits per kind in an [`overview`].
pub const OVERVIEW_MAX: u32 = 10;

/// The first `per_kind` (1 to [`OVERVIEW_MAX`]) hits of every kind.
///
/// Errors: as [`search`], except that a kind the token may not read is left empty instead of failing
/// the whole overview.
pub async fn overview(ctx: &Ctx, actor: &Actor, input: &str, per_kind: u32) -> Result<Overview, Error> {
    let parsed = query::parse(input)?;
    if parsed.text.is_empty() && !has_any_qualifier(&parsed) {
        return Err(blank_error());
    }
    discovery::gate(ctx, actor)?;
    let first = PageRequest::first().with_limit(per_kind.clamp(1, OVERVIEW_MAX));
    // A kind the actor has no scope for is empty, so a token limited to issues still gets an answer.
    async fn lenient<T>(result: Result<Page<T>, Error>) -> Result<Section<T>, Error> {
        match result {
            Ok(page) => Ok(Section::of(page)),
            Err(Error::Forbidden) => Ok(Section::of(empty())),
            Err(error) => Err(error),
        }
    }
    // Code needs a text of three characters; a shorter one or a query of qualifiers alone shows no section.
    let code = if ctx.instance().code_search_enabled && parsed.text.chars().count() >= index::MIN_QUERY_CHARS
    {
        match code(ctx, actor, &parsed, first.clone()).await {
            Ok(page) => Some(Section::of(page)),
            Err(Error::Forbidden | Error::Invalid { .. }) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    Ok(Overview {
        repositories: lenient(repositories(ctx, actor, &parsed, first.clone()).await).await?,
        issues: lenient(issues_of(ctx, actor, &parsed, IssueKind::Issue, first.clone()).await).await?,
        pull_requests: lenient(issues_of(ctx, actor, &parsed, IssueKind::PullRequest, first.clone()).await)
            .await?,
        code,
        users: lenient(users(ctx, actor, &parsed, first.clone()).await).await?,
        organizations: lenient(organizations(ctx, actor, &parsed, first).await).await?,
    })
}
