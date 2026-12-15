//! The `access` toolset, deploy keys (E05.7): `add_deploy_key`, `list_deploy_keys`, `get_deploy_key`,
//! `delete_deploy_key`. The rules (who may, what a deploy key can do) are in `cove_core::ssh_keys`; the
//! tools translate.
//!
//! Public keys only: a private key is never asked for, stored or shown. The title is user content and comes
//! back as delimited data.

use cove_core::SshKeyId;
use cove_core::repos::RepoRef;
use cove_core::ssh_keys::{self, AddDeployKey, DeployKeyInfo};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `add_deploy_key`.
pub const ADD_DEPLOY_KEY: ToolSpec = ToolSpec {
    name: "add_deploy_key",
    title: "Add a deploy key",
    description: "Add an SSH public key to one repository, for a machine (a build server, a mirror) that needs that repository over SSH and no account. The key can clone and fetch that repository and nothing else; with write=true it can also push to it. Give the one line of the .pub file (`ssh-ed25519 AAAA... comment`); never a private key. Key types as for add_ssh_key. A key can exist only once on the instance, as a user key or as a deploy key (conflict key_taken). Needs admin access to the repository. Read-only unless write is true.",
    toolset: "access",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_deploy_keys`.
pub const LIST_DEPLOY_KEYS: ToolSpec = ToolSpec {
    name: "list_deploy_keys",
    title: "List deploy keys",
    description: "List the deploy keys of a repository, oldest first, one page at a time: title, type, fingerprint, whether the key only reads, and last use. Needs admin access to the repository.",
    toolset: "access",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_deploy_key`.
pub const GET_DEPLOY_KEY: ToolSpec = ToolSpec {
    name: "get_deploy_key",
    title: "Get a deploy key",
    description: "Get one deploy key of a repository by id: title, type, size, fingerprint, the public key line, whether it only reads, and last use. Needs admin access to the repository.",
    toolset: "access",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_deploy_key`.
pub const DELETE_DEPLOY_KEY: ToolSpec = ToolSpec {
    name: "delete_deploy_key",
    title: "Delete a deploy key",
    description: "Delete a deploy key by id: the machine using it can no longer fetch or push over SSH, at once. Give confirm with the key's fingerprint (`SHA256:...`). Needs admin access to the repository; add_deploy_key can add it again.",
    toolset: "access",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(ADD_DEPLOY_KEY, add_deploy_key)
        .add(LIST_DEPLOY_KEYS, list_deploy_keys)
        .add(GET_DEPLOY_KEY, get_deploy_key)
        .add(DELETE_DEPLOY_KEY, delete_deploy_key);
}

/// Input of `add_deploy_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddDeployKeyInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The public key: one line of an OpenSSH .pub file, `<type> <base64> [comment]`.
    pub key: String,
    /// The title, at most 100 characters; default the key's comment, or its type when it has none.
    #[serde(default)]
    pub title: Option<String>,
    /// Whether the key may also push. Default false: it only reads.
    #[serde(default)]
    pub write: bool,
}

/// Input of `list_deploy_keys`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListDeployKeysInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most keys on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_deploy_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetDeployKeyInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The key's id, from add_deploy_key or list_deploy_keys.
    pub key: i64,
}

/// Input of `delete_deploy_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteDeployKeyInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The key's id, from list_deploy_keys.
    pub key: i64,
    /// The key's fingerprint (`SHA256:...`), to confirm which key is deleted. A wrong value changes nothing.
    pub confirm: String,
}

/// A deploy key.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeployKeyView {
    /// The stable id.
    pub id: i64,
    /// The repository's id.
    pub repository_id: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// The key type as OpenSSH names it, for example `ssh-ed25519`.
    pub key_type: String,
    /// The size in bits (256 for Ed25519).
    pub bits: u32,
    /// The SHA-256 fingerprint as `ssh-keygen -l` prints it.
    pub fingerprint: String,
    /// The public key as `<type> <base64>`.
    pub public_key: String,
    /// Whether the key only reads; otherwise it may push too.
    pub read_only: bool,
    /// The user who added it; absent after that account was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<i64>,
    /// When it was added (RFC 3339, UTC).
    pub created_at: String,
    /// When it was last used to sign in, to the minute (RFC 3339, UTC); absent when never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

impl From<DeployKeyInfo> for DeployKeyView {
    fn from(key: DeployKeyInfo) -> DeployKeyView {
        DeployKeyView {
            id: key.id.get(),
            repository_id: key.repository.get(),
            title: Untrusted::new(key.title),
            key_type: key.key_type,
            bits: key.bits,
            fingerprint: key.fingerprint,
            public_key: key.public_key,
            read_only: key.read_only,
            created_by: key.created_by.map(|user| user.get()),
            created_at: key.created_at.to_string(),
            last_used_at: key.last_used_at.map(|at| at.to_string()),
        }
    }
}

impl ToolOutput for DeployKeyView {}

/// The result of `delete_deploy_key`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeployKeyDeleted {
    /// The id of the deleted key.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for DeployKeyDeleted {}

async fn add_deploy_key(call: ToolCall, input: AddDeployKeyInput) -> Result<DeployKeyView, ToolError> {
    let key = ssh_keys::add_deploy_key(
        call.ctx(),
        call.actor(),
        AddDeployKey {
            repo: input.repository.into(),
            title: input.title,
            key: input.key,
            write: input.write,
        },
    )
    .await?;
    Ok(key.into())
}

async fn list_deploy_keys(
    call: ToolCall,
    input: ListDeployKeysInput,
) -> Result<Listing<DeployKeyView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| ssh_keys::list_deploy_keys(call.ctx(), call.actor(), repo.clone(), page),
        DeployKeyView::from,
    )
    .await
}

async fn get_deploy_key(call: ToolCall, input: GetDeployKeyInput) -> Result<DeployKeyView, ToolError> {
    let key = ssh_keys::get_deploy_key(
        call.ctx(),
        call.actor(),
        input.repository.into(),
        SshKeyId::new(input.key),
    )
    .await?;
    Ok(key.into())
}

async fn delete_deploy_key(
    call: ToolCall,
    input: DeleteDeployKeyInput,
) -> Result<DeployKeyDeleted, ToolError> {
    let repo = RepoRef::from(input.repository);
    let id = SshKeyId::new(input.key);
    // NotFound for a key or repository that is not the actor's, before the confirmation says anything.
    let key = ssh_keys::get_deploy_key(call.ctx(), call.actor(), repo.clone(), id).await?;
    check_confirm(&input.confirm, &key.fingerprint)?;
    ssh_keys::delete_deploy_key(call.ctx(), call.actor(), repo, id).await?;
    Ok(DeployKeyDeleted {
        id: id.get(),
        message:
            "The deploy key is deleted and no longer signs in over SSH. add_deploy_key can add it again."
                .to_owned(),
    })
}
