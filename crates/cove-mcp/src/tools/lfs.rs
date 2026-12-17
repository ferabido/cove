//! The tools of the `lfs` toolset (E19): the file locks of Git LFS (E19.3) and, from E19.4, the objects of a
//! repository. The rules are in `cove_core::lfs`; the tools translate. File names and the names of lock
//! holders are user content and are returned as delimited data where they could carry instructions.

use cove_core::PageRequest;
use cove_core::lfs::{self, LockQuery};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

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

/// `get_lfs_usage`.
pub const GET_LFS_USAGE: ToolSpec = ToolSpec {
    name: "get_lfs_usage",
    title: "Show the Git LFS usage of a repository",
    description: "Show how many Git LFS objects and bytes a repository holds, with the quota and the largest object size this instance allows. Needs read access to the repository's settings.",
    toolset: "lfs",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_lfs_objects`.
pub const LIST_LFS_OBJECTS: ToolSpec = ToolSpec {
    name: "list_lfs_objects",
    title: "List the Git LFS objects of a repository",
    description: "List the Git LFS objects a repository holds (oid and size), ordered by oid. A file that holds an LFS pointer is read as its real content by read_file when its object is listed here. Needs read access to the repository's settings.",
    toolset: "lfs",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_lfs_object`.
pub const DELETE_LFS_OBJECT: ToolSpec = ToolSpec {
    name: "delete_lfs_object",
    title: "Delete a Git LFS object",
    description: "Remove a Git LFS object from a repository. A pointer in the history that names it can no longer be resolved to content; the object can be uploaded again. Give confirm with the oid. Needs write access to the repository's settings.",
    toolset: "lfs",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_LFS_LOCKS, list_lfs_locks)
        .add(UNLOCK_LFS_FILE, unlock_lfs_file)
        .add(GET_LFS_USAGE, get_lfs_usage)
        .add(LIST_LFS_OBJECTS, list_lfs_objects)
        .add(DELETE_LFS_OBJECT, delete_lfs_object);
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

/// Input of `get_lfs_usage`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// What a repository holds in Git LFS.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UsageView {
    /// How many objects.
    pub objects: u64,
    /// Their size in bytes.
    pub bytes: u64,
    /// The quota of the repository in bytes; absent: unlimited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_bytes: Option<u64>,
    /// The largest object in bytes; absent: unlimited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_object_bytes: Option<u64>,
    /// Whether this instance serves Git LFS.
    pub enabled: bool,
}

impl ToolOutput for UsageView {}

async fn get_lfs_usage(call: ToolCall, input: UsageInput) -> Result<UsageView, ToolError> {
    let s = lfs::summary(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(UsageView {
        objects: s.objects,
        bytes: s.bytes,
        quota_bytes: s.quota_bytes,
        max_object_bytes: s.max_object_bytes,
        enabled: s.enabled,
    })
}

/// Input of `list_lfs_objects`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListObjectsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most objects on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// An LFS object.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ObjectView {
    /// The oid: the SHA-256 of the content, in hexadecimal.
    pub oid: String,
    /// The size in bytes.
    pub size: u64,
    /// When the repository received it (RFC 3339, UTC).
    pub created_at: String,
}

impl ToolOutput for ObjectView {}

async fn list_lfs_objects(call: ToolCall, input: ListObjectsInput) -> Result<Listing<ObjectView>, ToolError> {
    let repo = cove_core::repos::RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page: PageRequest| lfs::list_objects(call.ctx(), call.actor(), repo.clone(), page),
        |o| ObjectView {
            oid: o.oid,
            size: o.size,
            created_at: o.created_at.to_string(),
        },
    )
    .await
}

/// Input of `delete_lfs_object`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteObjectInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The oid of the object, from `list_lfs_objects`.
    pub oid: String,
    /// The oid again, to confirm which object goes. A wrong value changes nothing.
    pub confirm: String,
}

/// The result of `delete_lfs_object`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Deleted {
    /// What happened.
    pub message: String,
}

impl ToolOutput for Deleted {}

async fn delete_lfs_object(call: ToolCall, input: DeleteObjectInput) -> Result<Deleted, ToolError> {
    check_confirm(&input.confirm, &input.oid)?;
    lfs::remove_object(call.ctx(), call.actor(), input.repository.into(), &input.oid).await?;
    Ok(Deleted {
        message: "The object is removed from the repository.".to_owned(),
    })
}
