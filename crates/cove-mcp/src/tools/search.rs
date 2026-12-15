//! The `search` toolset (E05.9): `search_repositories` and `search_users`, over `cove_core::discovery`.
//! Both show exactly what the caller may see; the lists of `repositories` and `users` stay the tools for
//! plain filtered listings.

use cove_core::discovery::{self, RepositorySearch, Sort, SortOrder, UserSearch};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::Listing;
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::RepositoryView;
use crate::tools::users::UserItem;

/// `search_repositories`.
pub const SEARCH_REPOSITORIES: ToolSpec = ToolSpec {
    name: "search_repositories",
    title: "Search repositories",
    description: "Search the repositories you may see by text in the name or description, optionally of one owner, sorted by name (default), updated or created time, or most stars first, one page at a time. Use list_repositories to filter by visibility or name prefix.",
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

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(SEARCH_REPOSITORIES, search_repositories)
        .add(SEARCH_USERS, search_users);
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
