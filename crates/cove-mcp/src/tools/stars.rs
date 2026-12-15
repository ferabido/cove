//! The `stars` toolset (E13.6): `star_repository`, `unstar_repository`, `list_stargazers`
//! and `list_starred_repositories`, over `cove_core::stars`. The rules (who may star, what a viewer
//! sees of other people's stars) are in the service; the tools translate.

use cove_core::repos::RepoRef;
use cove_core::stars::{self, StarState, Stargazer, StarredRepository};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::RepositoryView;
use crate::tools::shared::RepositoryArg;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::User)];

/// `star_repository`.
pub const STAR_REPOSITORY: ToolSpec = ToolSpec {
    name: "star_repository",
    title: "Star a repository",
    description: "Star a repository you may read, as the signed-in user. Starring twice changes nothing. Returns the new star count. A token needs write:user and read:repository.",
    toolset: "stars",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `unstar_repository`.
pub const UNSTAR_REPOSITORY: ToolSpec = ToolSpec {
    name: "unstar_repository",
    title: "Unstar a repository",
    description: "Take your star back from a repository. Unstarring a repository you did not star changes nothing. Returns the new star count.",
    toolset: "stars",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_stargazers`.
pub const LIST_STARGAZERS: ToolSpec = ToolSpec {
    name: "list_stargazers",
    title: "List stargazers",
    description: "List the users who starred a repository you may read, newest star first, one page at a time. The repository's stars field is the total.",
    toolset: "stars",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_starred_repositories`.
pub const LIST_STARRED_REPOSITORIES: ToolSpec = ToolSpec {
    name: "list_starred_repositories",
    title: "List starred repositories",
    description: "List the repositories a user starred, newest star first, one page at a time. Shows only repositories you may read, so stars on private repositories stay private.",
    toolset: "stars",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(STAR_REPOSITORY, star_repository)
        .add(UNSTAR_REPOSITORY, unstar_repository)
        .add(LIST_STARGAZERS, list_stargazers)
        .add(LIST_STARRED_REPOSITORIES, list_starred_repositories);
}

/// Input of `star_repository` and `unstar_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StarInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `list_stargazers`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListStargazersInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most users on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `list_starred_repositories`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListStarredInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most repositories on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// The stars of a repository after `star_repository` or `unstar_repository`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StarResult {
    /// The repository's id.
    pub repository_id: i64,
    /// How many users starred it now.
    pub stars: u64,
    /// You starred it now.
    pub starred: bool,
}

impl ToolOutput for StarResult {}

impl From<StarState> for StarResult {
    fn from(state: StarState) -> StarResult {
        StarResult {
            repository_id: state.repository.get(),
            stars: state.star_count,
            starred: state.starred,
        }
    }
}

/// A user who starred a repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StargazerView {
    /// The user's id.
    pub user_id: i64,
    /// The user's name.
    pub user: String,
    /// The user's display name (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// When they starred it (RFC 3339, UTC).
    pub starred_at: String,
}

impl ToolOutput for StargazerView {}

impl From<Stargazer> for StargazerView {
    fn from(item: Stargazer) -> StargazerView {
        StargazerView {
            user_id: item.id.get(),
            display_name: Untrusted::non_empty(&item.display_name),
            user: item.name,
            starred_at: item.starred_at.to_string(),
        }
    }
}

/// A repository a user starred.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StarredRepositoryView {
    /// The repository.
    pub repository: RepositoryView,
    /// When it was starred (RFC 3339, UTC).
    pub starred_at: String,
}

impl ToolOutput for StarredRepositoryView {}

impl From<StarredRepository> for StarredRepositoryView {
    fn from(item: StarredRepository) -> StarredRepositoryView {
        StarredRepositoryView {
            repository: item.repository.into(),
            starred_at: item.starred_at.to_string(),
        }
    }
}

async fn star_repository(call: ToolCall, input: StarInput) -> Result<StarResult, ToolError> {
    let state = stars::star_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(state.into())
}

async fn unstar_repository(call: ToolCall, input: StarInput) -> Result<StarResult, ToolError> {
    let state = stars::unstar_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(state.into())
}

async fn list_stargazers(
    call: ToolCall,
    input: ListStargazersInput,
) -> Result<Listing<StargazerView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| stars::list_stargazers(call.ctx(), call.actor(), repo.clone(), page),
        StargazerView::from,
    )
    .await
}

async fn list_starred_repositories(
    call: ToolCall,
    input: ListStarredInput,
) -> Result<Listing<StarredRepositoryView>, ToolError> {
    let user: cove_core::users::UserRef = input.user.into();
    call.page(
        input.cursor,
        input.limit,
        |page| stars::list_starred_repositories(call.ctx(), call.actor(), user.clone(), page),
        StarredRepositoryView::from,
    )
    .await
}
