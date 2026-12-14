//! The SSH key tools of the `users` toolset (E06.8): `add_ssh_key`, `list_ssh_keys`, `get_ssh_key`,
//! `delete_ssh_key`.
//!
//! Public keys only: a private key is never asked for, stored or shown. The title is user content and comes
//! back as delimited data; the fingerprint is what `ssh-keygen -l` prints.

use cove_core::SshKeyId;
use cove_core::ssh_keys::{self, AddSshKey, SshKeyInfo, SshKeyQuery};
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::check_confirm;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const WRITE_SCOPES: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];

/// `add_ssh_key`.
pub const ADD_SSH_KEY: ToolSpec = ToolSpec {
    name: "add_ssh_key",
    title: "Add an SSH key",
    description: "Add an SSH public key to your account (or another user's as an administrator) so it can clone, fetch and push over SSH. Give the one line of the .pub file (`ssh-ed25519 AAAA... comment`); never a private key. Accepted: ssh-ed25519, ecdsa-sha2-nistp256/384/521, ssh-rsa with at least 3072 bits, and the security key types sk-ssh-ed25519@openssh.com and sk-ecdsa-sha2-nistp256@openssh.com. DSA and shorter RSA keys are refused (weak_key). A key can exist only once on the instance (conflict key_taken). The comment becomes the title unless you give one.",
    toolset: "users",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_ssh_keys`.
pub const LIST_SSH_KEYS: ToolSpec = ToolSpec {
    name: "list_ssh_keys",
    title: "List SSH keys",
    description: "List SSH keys, oldest first, one page at a time: your own, or another user's as an administrator. Shows title, type, size, SHA-256 fingerprint and last use. Use delete_ssh_key to remove one.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_ssh_key`.
pub const GET_SSH_KEY: ToolSpec = ToolSpec {
    name: "get_ssh_key",
    title: "Get an SSH key",
    description: "Get one SSH key by id: title, type, size, fingerprint, the public key line and last use.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_ssh_key`.
pub const DELETE_SSH_KEY: ToolSpec = ToolSpec {
    name: "delete_ssh_key",
    title: "Delete an SSH key",
    description: "Delete an SSH key by id: clients using it can no longer sign in over SSH, at once. Give confirm with the key's fingerprint (`SHA256:...`). The key can be added again.",
    toolset: "users",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(ADD_SSH_KEY, add_ssh_key)
        .add(LIST_SSH_KEYS, list_ssh_keys)
        .add(GET_SSH_KEY, get_ssh_key)
        .add(DELETE_SSH_KEY, delete_ssh_key);
}

/// Input of `add_ssh_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddSshKeyInput {
    /// The public key: one line of an OpenSSH .pub file, `<type> <base64> [comment]`.
    pub key: String,
    /// The title, at most 100 characters; default the key's comment, or its type when it has none.
    #[serde(default)]
    pub title: Option<String>,
    /// The owner: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of `list_ssh_keys`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListSshKeysInput {
    /// Whose keys: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most keys on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_ssh_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetSshKeyInput {
    /// The key's id, from add_ssh_key or list_ssh_keys.
    pub key: i64,
}

/// Input of `delete_ssh_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteSshKeyInput {
    /// The key's id, from list_ssh_keys.
    pub key: i64,
    /// The key's fingerprint (`SHA256:...`), to confirm which key is deleted. A wrong value changes nothing.
    pub confirm: String,
}

/// An SSH public key.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SshKeyView {
    /// The stable id.
    pub id: i64,
    /// The owner's user id.
    pub user_id: i64,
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
    /// When it was added (RFC 3339, UTC).
    pub created_at: String,
    /// When it was last used to sign in, to the minute (RFC 3339, UTC); absent when never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

impl From<SshKeyInfo> for SshKeyView {
    fn from(key: SshKeyInfo) -> SshKeyView {
        SshKeyView {
            id: key.id.get(),
            user_id: key.user.get(),
            title: Untrusted::new(key.title),
            key_type: key.key_type,
            bits: key.bits,
            fingerprint: key.fingerprint,
            public_key: key.public_key,
            created_at: key.created_at.to_string(),
            last_used_at: key.last_used_at.map(|at| at.to_string()),
        }
    }
}

impl ToolOutput for SshKeyView {}

async fn add_ssh_key(call: ToolCall, input: AddSshKeyInput) -> Result<SshKeyView, ToolError> {
    let key = ssh_keys::add_key(
        call.ctx(),
        call.actor(),
        AddSshKey {
            user: input.user.map(UserRef::from),
            title: input.title,
            key: input.key,
        },
    )
    .await?;
    Ok(key.into())
}

async fn list_ssh_keys(call: ToolCall, input: ListSshKeysInput) -> Result<Listing<SshKeyView>, ToolError> {
    let query = SshKeyQuery {
        user: input.user.map(UserRef::from),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| ssh_keys::list_keys(call.ctx(), call.actor(), query.clone(), page),
        SshKeyView::from,
    )
    .await
}

async fn get_ssh_key(call: ToolCall, input: GetSshKeyInput) -> Result<SshKeyView, ToolError> {
    let key = ssh_keys::get_key(call.ctx(), call.actor(), SshKeyId::new(input.key)).await?;
    Ok(key.into())
}

/// The result of `delete_ssh_key`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SshKeyDeleted {
    /// The id of the deleted key.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for SshKeyDeleted {}

async fn delete_ssh_key(call: ToolCall, input: DeleteSshKeyInput) -> Result<SshKeyDeleted, ToolError> {
    let id = SshKeyId::new(input.key);
    // NotFound for a key that is not the actor's, before the confirmation says anything.
    let key = ssh_keys::get_key(call.ctx(), call.actor(), id).await?;
    check_confirm(&input.confirm, &key.fingerprint)?;
    ssh_keys::delete_key(call.ctx(), call.actor(), id).await?;
    Ok(SshKeyDeleted {
        id: id.get(),
        message: "The key is deleted and no longer signs in over SSH. It can be added again.".to_owned(),
    })
}
