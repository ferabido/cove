//! The fork tools of the `repositories` toolset (E05.17): `fork_repository`, `list_forks` and `sync_fork`, over
//! `cove_core::repos`. The rules (who may fork, the pool, what a sync may do) are in the service; the
//! tools translate.

use cove_core::repos::{self, ForkRepository, RepoRef, SyncFork, SyncState};
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::RepositoryView;
use crate::tools::shared::RepositoryArg;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `fork_repository`.
pub const FORK_REPOSITORY: ToolSpec = ToolSpec {
    name: "fork_repository",
    title: "Fork a repository",
    description: "Fork a repository you may read into your account or an organization you may create repositories in. The fork shares its objects with the fork network of the parent, so it is made at once and uses next to no disk; it has the parent's branches, tags, visibility and default branch. One fork per owner and parent; an empty repository cannot be forked. Returns the new repository.",
    toolset: "repositories",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_forks`.
pub const LIST_FORKS: ToolSpec = ToolSpec {
    name: "list_forks",
    title: "List the forks of a repository",
    description: "List the direct forks of a repository you may read, by name, one page at a time. Shows only forks you may see.",
    toolset: "repositories",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `sync_fork`.
pub const SYNC_FORK: ToolSpec = ToolSpec {
    name: "sync_fork",
    title: "Sync a fork with its parent",
    description: "Bring a branch of a fork up to date with the same branch of its parent by fast-forward (the branch is created when the fork lacks it). State up_to_date, fast_forwarded or diverged; a diverged branch (commits on both sides, ahead and behind) is left as it is. Needs write access to the fork; branch protection applies. Defaults to the fork's default branch.",
    toolset: "repositories",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(FORK_REPOSITORY, fork_repository)
        .add(LIST_FORKS, list_forks)
        .add(SYNC_FORK, sync_fork);
}

/// Input of `fork_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkRepositoryInput {
    /// The repository to fork: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The owner of the fork: a user or organization, by name or id; default yourself.
    #[serde(default)]
    pub owner: Option<UserArg>,
    /// The name of the fork; the parent's name when omitted.
    #[serde(default)]
    pub name: Option<String>,
}

/// Input of `list_forks`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListForksInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most forks on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `sync_fork`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncForkInput {
    /// The fork: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The branch to bring up to date; the fork's default branch when omitted.
    #[serde(default)]
    pub branch: Option<String>,
}

/// What happened to the branch.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncStateView {
    UpToDate,
    FastForwarded,
    Diverged,
}

/// The result of `sync_fork`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SyncResult {
    /// The fork's branch.
    pub branch: String,
    /// `up_to_date`, `fast_forwarded` or `diverged` (nothing changed).
    pub state: SyncStateView,
    /// The tip of the branch now.
    pub tip: String,
    /// The tip before; absent when the branch was created.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// The commits the branch gained.
    pub commits: u64,
    /// When diverged: the commits only the fork has.
    pub ahead: u64,
    /// When diverged: the commits only the parent has.
    pub behind: u64,
}

impl ToolOutput for SyncResult {}

async fn fork_repository(call: ToolCall, input: ForkRepositoryInput) -> Result<RepositoryView, ToolError> {
    let fork = repos::fork_repository(
        call.ctx(),
        call.actor(),
        ForkRepository {
            repo: input.repository.into(),
            owner: input.owner.map(UserRef::from),
            name: input.name,
        },
    )
    .await?;
    Ok(fork.into())
}

async fn list_forks(call: ToolCall, input: ListForksInput) -> Result<Listing<RepositoryView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| repos::list_forks(call.ctx(), call.actor(), repo.clone(), page),
        RepositoryView::from,
    )
    .await
}

async fn sync_fork(call: ToolCall, input: SyncForkInput) -> Result<SyncResult, ToolError> {
    let done = repos::sync_fork(
        call.ctx(),
        call.actor(),
        SyncFork {
            repo: input.repository.into(),
            branch: input.branch,
        },
    )
    .await?;
    Ok(SyncResult {
        branch: done.branch,
        state: match done.state {
            SyncState::UpToDate => SyncStateView::UpToDate,
            SyncState::FastForwarded => SyncStateView::FastForwarded,
            SyncState::Diverged => SyncStateView::Diverged,
        },
        tip: done.tip,
        previous: done.previous,
        commits: done.commits,
        ahead: done.ahead,
        behind: done.behind,
    })
}
