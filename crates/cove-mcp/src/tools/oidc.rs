//! The OpenID Connect signing keys (E04.4), in the `admin` toolset: list them and rotate the active one.
//! Only public information is shown: the key id, the algorithm and the times; the private keys never leave
//! the server.

use cove_core::oauth::{KeyInfo, oidc};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;
use crate::registry::{Budget, Effect, Registry, ToolSpec};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Admin)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// `list_oidc_signing_keys`.
pub const LIST_OIDC_SIGNING_KEYS: ToolSpec = ToolSpec {
    name: "list_oidc_signing_keys",
    title: "List OpenID Connect signing keys",
    description: "List the keys the instance signs OpenID Connect ID tokens with: the active key first, then the replaced ones that are still published so tokens signed with them stay verifiable. Shows key id, algorithm and times, never a private key. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `rotate_oidc_signing_key`.
pub const ROTATE_OIDC_SIGNING_KEY: ToolSpec = ToolSpec {
    name: "rotate_oidc_signing_key",
    title: "Rotate the OpenID Connect signing key",
    description: "Make a new signing key for OpenID Connect ID tokens. New tokens are signed with it at once; the old key stays published for seven days, so tokens signed with it stay verifiable. Relying parties pick the new key up from the key set. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_OIDC_SIGNING_KEYS, list_oidc_signing_keys)
        .add(ROTATE_OIDC_SIGNING_KEY, rotate_oidc_signing_key);
}

/// Input of `list_oidc_signing_keys`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoInput {}

/// A signing key, public information only.
#[derive(Debug, Serialize, JsonSchema)]
pub struct KeyView {
    /// The key id (`kid`) of ID tokens and of the key set.
    pub kid: String,
    /// The signature algorithm, `ES256`.
    pub algorithm: String,
    /// Whether it is the key new tokens are signed with.
    pub active: bool,
    /// Whether the key set still publishes it.
    pub published: bool,
    /// When it was made (RFC 3339, UTC).
    pub created_at: String,
    /// When it was replaced (RFC 3339, UTC); absent for the active key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retired_at: Option<String>,
}

impl From<KeyInfo> for KeyView {
    fn from(key: KeyInfo) -> KeyView {
        KeyView {
            active: key.retired_at.is_none(),
            kid: key.kid,
            algorithm: key.algorithm,
            published: key.published,
            created_at: key.created_at.to_string(),
            retired_at: key.retired_at.map(|at| at.to_string()),
        }
    }
}

/// The result of `list_oidc_signing_keys`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct KeysView {
    /// The keys, the active one first.
    pub keys: Vec<KeyView>,
}

impl ToolOutput for KeysView {}
impl ToolOutput for KeyView {}

async fn list_oidc_signing_keys(call: ToolCall, _input: NoInput) -> Result<KeysView, ToolError> {
    let keys = oidc::list_signing_keys(call.ctx(), call.actor()).await?;
    Ok(KeysView {
        keys: keys.into_iter().map(KeyView::from).collect(),
    })
}

async fn rotate_oidc_signing_key(call: ToolCall, _input: NoInput) -> Result<KeyView, ToolError> {
    Ok(oidc::rotate_signing_key(call.ctx(), call.actor()).await?.into())
}
