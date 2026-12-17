//! The tools of the `lfs` toolset (E19): the file locks of Git LFS (E19.3) and, from E19.4, the objects of a
//! repository. The rules are in `cove_core::lfs`; the tools translate. File names and the names of lock
//! holders are user content and are returned as delimited data where they could carry instructions.

use cove_core::lfs::{self, LockQuery};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `list_lfs_locks`.
pub const LIST_LFS_LOCKS: ToolSpec = ToolSpec {
    name: "list_lfs_locks",
    title: "List the file locks of a repository",
    description: "List the Git LFS file locks of a repository: the locked path, who holds the lock and since when. A push that changes a locked path is refused unless the holder pushes. Needs read access to the repository's settings.",
    toolset: "lfs",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `unlock_lfs_file`.
pub const UNLOCK_LFS_FILE: ToolSpec = ToolSpec {
    name: "unlock_lfs_file",
    title: "Remove a file lock",
    description: "Remove a Git LFS file lock of a repository, whoever holds it (breaking somebody else's lock). The holder may push the file again afterwards and so may everyone else. Needs write access to the repository's settings.",
    toolset: "lfs",
    effect: Effect::Destructive { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_LFS_LOCKS, list_lfs_locks)
        .add(UNLOCK_LFS_FILE, unlock_lfs_file);
}

/// Input of `list_lfs_locks`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListLocksInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Only the lock on this path.
    #[serde(default)]
    pub path: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most locks on the page, 1 to 100; 100 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A file lock.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LockView {
    /// The id of the lock.
    pub id: String,
    /// The locked path.
    pub path: String,
    /// The user who holds the lock; empty when the account is gone.
    pub owner: String,
    /// When it was locked (RFC 3339, UTC).
    pub locked_at: String,
}

impl ToolOutput for LockView {}

impl From<lfs::Lock> for LockView {
    fn from(lock: lfs::Lock) -> Self {
        Self {
            id: lock.id,
            path: lock.path,
            owner: lock.owner,
            locked_at: lock.locked_at,
        }
    }
}

async fn list_lfs_locks(call: ToolCall, input: ListLocksInput) -> Result<Listing<LockView>, ToolError> {
    let page = lfs::list_repository_locks(
        call.ctx(),
        call.actor(),
        input.repository.into(),
        LockQuery {
            path: input.path,
            id: None,
            cursor: input.cursor,
            limit: input.limit,
        },
    )
    .await?;
    Ok(Listing {
        items: page.locks.into_iter().map(LockView::from).collect(),
        next_cursor: page.next_cursor,
        truncated: None,
    })
}

/// Input of `unlock_lfs_file`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnlockInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The id of the lock, from `list_lfs_locks`.
    pub lock: String,
}

async fn unlock_lfs_file(call: ToolCall, input: UnlockInput) -> Result<LockView, ToolError> {
    Ok(
        lfs::force_unlock(call.ctx(), call.actor(), input.repository.into(), &input.lock)
            .await?
            .into(),
    )
}
