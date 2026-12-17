//! The `search` toolset (E05.9, E16.1): `search_repositories` and `search_users`, over
//! `cove_core::discovery`, and `search`, the global search over `cove_core::search` (repositories, users,
//! organizations, issues and pull requests, with qualifiers). All show exactly what the caller may see;
//! the lists of `repositories` and `users` stay the tools for plain filtered listings.

use cove_core::discovery::{self, RepositorySearch, Sort, SortOrder, UserSearch};
use cove_core::issues::{IssueKind, IssueState, ListedIssue};
use cove_core::search::{self, Results, SearchKind};
use cove_core::{Access, Cursor, PageRequest, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::RepositoryView;
use crate::tools::users::UserItem;

/// `search_repositories`.
pub const SEARCH_REPOSITORIES: ToolSpec = ToolSpec {
    name: "search_repositories",
    title: "Search repositories",
    description: "Search the repositories you may see by text in the name or description, optionally of one owner or with one topic, sorted by name (default), updated or created time, or most stars first, one page at a time. Use list_repositories to filter by visibility or name prefix.",
    toolset: "search",
    effect: Effect::Read,
    open_world: false,
    scopes: &[Scope::Category(Access::Read, ScopeCategory::Repository)],
    budget: Budget::DEFAULT,
};

/// `search_users`.
pub const SEARCH_USERS: ToolSpec = ToolSpec {
    name: "search_users",
    title: "Search users",
    description: "Search users by text in the name or display name (administrators: also the e-mail address), sorted by name (default), updated or created time, one page at a time. Disabled users are shown to administrators only.",
    toolset: "search",
    effect: Effect::Read,
    open_world: false,
    scopes: &[
        Scope::Category(Access::Read, ScopeCategory::User),
        Scope::Category(Access::Read, ScopeCategory::Admin),
    ],
    budget: Budget::DEFAULT,
};

/// `search` (E16.1).
pub const SEARCH: ToolSpec = ToolSpec {
    name: "search",
    title: "Search",
    description: "Search repositories, issues, pull requests, users and organizations at once, or one kind, with qualifiers: repo:owner/name, owner:name, is:open, is:closed, is:merged, is:issue, is:pr, author:name, assignee:name, mentions:name, label:name, milestone:title (quote values with spaces). Shows exactly what you may see. Without `kind` you get the first hits of every kind; with it, one page at a time. Code is searched with search_code.",
    toolset: "search",
    effect: Effect::Read,
    open_world: false,
    scopes: &[
        Scope::Category(Access::Read, ScopeCategory::Repository),
        Scope::Category(Access::Read, ScopeCategory::Issue),
        Scope::Category(Access::Read, ScopeCategory::User),
        Scope::Category(Access::Read, ScopeCategory::Organization),
    ],
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(SEARCH_REPOSITORIES, search_repositories)
        .add(SEARCH_USERS, search_users)
        .add(SEARCH, search_all);
}

/// What the results are ordered by.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SortArg {
    #[default]
    Name,
    Updated,
    Created,
    Stars,
}

impl From<SortArg> for Sort {
    fn from(sort: SortArg) -> Sort {
        match sort {
            SortArg::Name => Sort::Name,
            SortArg::Updated => Sort::Updated,
            SortArg::Created => Sort::Created,
            SortArg::Stars => Sort::Stars,
        }
    }
}

/// The direction of the sort.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrderArg {
    Asc,
    Desc,
}

impl From<OrderArg> for SortOrder {
    fn from(order: OrderArg) -> SortOrder {
        match order {
            OrderArg::Asc => SortOrder::Asc,
            OrderArg::Desc => SortOrder::Desc,
        }
    }
}

/// Input of `search_repositories`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchRepositoriesInput {
    /// Text the name or description contains (case does not matter, at most 100 characters); omit for
    /// every repository you may see.
    #[serde(default)]
    pub text: Option<String>,
    /// Only repositories of this user (name).
    #[serde(default)]
    pub owner: Option<String>,
    /// Only repositories with this topic (case does not matter).
    #[serde(default)]
    pub topic: Option<String>,
    /// `name` (default), `updated`, `created` or `stars`.
    #[serde(default)]
    pub sort: Option<SortArg>,
    /// `asc` or `desc`; ascending for names, newest or most starred first otherwise, when omitted.
    #[serde(default)]
    pub order: Option<OrderArg>,
    /// The next_cursor of the previous page; omit for the first page. Keep text, sort and order the same.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most results on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `search_users`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchUsersInput {
    /// Text the name or display name contains (case does not matter, at most 100 characters); omit for
    /// every user you may see.
    #[serde(default)]
    pub text: Option<String>,
    /// `name` (default), `updated` or `created` (`stars` is for repositories only and refused here).
    #[serde(default)]
    pub sort: Option<SortArg>,
    /// `asc` or `desc`; ascending for names, newest first for times when omitted.
    #[serde(default)]
    pub order: Option<OrderArg>,
    /// The next_cursor of the previous page; omit for the first page. Keep text, sort and order the same.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most results on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn search_repositories(
    call: ToolCall,
    input: SearchRepositoriesInput,
) -> Result<Listing<RepositoryView>, ToolError> {
    let query = RepositorySearch {
        text: input.text,
        owner: input.owner,
        topic: input.topic,
        sort: input.sort.map(Sort::from).unwrap_or_default(),
        order: input.order.map(SortOrder::from),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| discovery::search_repositories(call.ctx(), call.actor(), query.clone(), page),
        RepositoryView::from,
    )
    .await
}

async fn search_users(call: ToolCall, input: SearchUsersInput) -> Result<Listing<UserItem>, ToolError> {
    let query = UserSearch {
        text: input.text,
        sort: input.sort.map(Sort::from).unwrap_or_default(),
        order: input.order.map(SortOrder::from),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| discovery::search_users(call.ctx(), call.actor(), query.clone(), page),
        UserItem::from,
    )
    .await
}

// ---------------------------------------------------------------------------------------------------
// search (E16.1)

/// The kinds a global search can be limited to.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KindArg {
    Repositories,
    Users,
    Organizations,
    Issues,
    PullRequests,
}

impl KindArg {
    fn kind(self) -> SearchKind {
        match self {
            KindArg::Repositories => SearchKind::Repositories,
            KindArg::Users => SearchKind::Users,
            KindArg::Organizations => SearchKind::Organizations,
            KindArg::Issues => SearchKind::Issues,
            KindArg::PullRequests => SearchKind::PullRequests,
        }
    }
}

/// What a hit is.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HitKind {
    Repository,
    User,
    Organization,
    Issue,
    PullRequest,
}

/// Input of `search`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    /// The query: words that must all occur, plus qualifiers such as `repo:alice/demo is:open
    /// author:bob label:bug`. At most 200 characters.
    pub query: String,
    /// Only this kind of result, one page at a time; omit for the first hits of every kind.
    #[serde(default)]
    pub kind: Option<KindArg>,
    /// The next_cursor of the previous page (with `kind`); keep query and kind the same.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most hits per kind (10 at most without `kind`), 1 to 100; 20 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A hit of `search`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchHit {
    /// What it is.
    pub kind: HitKind,
    /// `owner/name` of a repository, the name of a user or organization, `owner/name#number` of an issue
    /// or pull request.
    pub name: String,
    /// The title of an issue or pull request, the description of a repository, the display name of a
    /// user or organization (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Untrusted>,
    /// `owner/name` of the repository an issue or pull request belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The number of an issue or pull request in its repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// `open` or `closed` for an issue or pull request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<&'static str>,
    /// The author's user name of an issue or pull request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Last change (RFC 3339, UTC) of an issue or pull request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// The result of `search`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchOutput {
    /// The hits; without `kind` the first of every kind, in the order repositories, issues, pull
    /// requests, users, organizations.
    pub items: Vec<SearchHit>,
    /// With `kind`: pass this as `cursor` for the next page. Absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Without `kind`: the kinds that have more hits; search them with `kind`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub more: Vec<HitKind>,
}

impl ToolOutput for SearchOutput {}

fn issue_hit(item: &ListedIssue) -> SearchHit {
    let repository = format!("{}/{}", item.repository.owner, item.repository.name);
    SearchHit {
        kind: match item.issue.kind {
            IssueKind::PullRequest => HitKind::PullRequest,
            _ => HitKind::Issue,
        },
        name: format!("{repository}#{}", item.issue.number),
        title: Some(Untrusted::bounded(&item.issue.title, 300)),
        repository: Some(repository),
        number: Some(item.issue.number),
        state: Some(match item.issue.state {
            IssueState::Open => "open",
            IssueState::Closed => "closed",
        }),
        author: item.issue.author.as_ref().map(|a| a.name.clone()),
        updated_at: Some(item.issue.updated_at.to_string()),
    }
}

fn text_hit(kind: HitKind, name: &str, text: &str) -> SearchHit {
    SearchHit {
        kind,
        name: name.to_owned(),
        title: (!text.is_empty()).then(|| Untrusted::bounded(text, 300)),
        repository: None,
        number: None,
        state: None,
        author: None,
        updated_at: None,
    }
}

fn hits(results: Results) -> (Vec<SearchHit>, Option<Cursor>) {
    match results {
        Results::Repositories(page) => (
            page.items
                .iter()
                .map(|r| text_hit(HitKind::Repository, &r.full_name, &r.description))
                .collect(),
            page.next_cursor,
        ),
        Results::Users(page) => (
            page.items
                .iter()
                .map(|u| text_hit(HitKind::User, &u.name, &u.display_name))
                .collect(),
            page.next_cursor,
        ),
        Results::Organizations(page) => (
            page.items
                .iter()
                .map(|o| text_hit(HitKind::Organization, &o.name, &o.display_name))
                .collect(),
            page.next_cursor,
        ),
        Results::Issues(page) => (page.items.iter().map(issue_hit).collect(), page.next_cursor),
        _ => (Vec::new(), None),
    }
}

async fn search_all(call: ToolCall, input: SearchInput) -> Result<SearchOutput, ToolError> {
    match input.kind {
        Some(kind) => {
            let page = PageRequest {
                cursor: input.cursor.map(Cursor::from),
                limit: input.limit,
            };
            let found = search::search(call.ctx(), call.actor(), &input.query, kind.kind(), page).await?;
            let (items, next) = hits(found);
            Ok(SearchOutput {
                items,
                next_cursor: next.map(|c| c.as_str().to_owned()),
                more: Vec::new(),
            })
        }
        None => {
            let per_kind = input.limit.unwrap_or(5).min(search::OVERVIEW_MAX);
            let all = search::overview(call.ctx(), call.actor(), &input.query, per_kind).await?;
            let mut items = Vec::new();
            let mut more = Vec::new();
            let mut take = |kind: HitKind, found: Vec<SearchHit>, has_more: bool| {
                items.extend(found);
                if has_more {
                    more.push(kind);
                }
            };
            take(
                HitKind::Repository,
                all.repositories
                    .items
                    .iter()
                    .map(|r| text_hit(HitKind::Repository, &r.full_name, &r.description))
                    .collect(),
                all.repositories.has_more,
            );
            take(
                HitKind::Issue,
                all.issues.items.iter().map(issue_hit).collect(),
                all.issues.has_more,
            );
            take(
                HitKind::PullRequest,
                all.pull_requests.items.iter().map(issue_hit).collect(),
                all.pull_requests.has_more,
            );
            take(
                HitKind::User,
                all.users
                    .items
                    .iter()
                    .map(|u| text_hit(HitKind::User, &u.name, &u.display_name))
                    .collect(),
                all.users.has_more,
            );
            take(
                HitKind::Organization,
                all.organizations
                    .items
                    .iter()
                    .map(|o| text_hit(HitKind::Organization, &o.name, &o.display_name))
                    .collect(),
                all.organizations.has_more,
            );
            Ok(SearchOutput {
                items,
                next_cursor: None,
                more,
            })
        }
    }
}
