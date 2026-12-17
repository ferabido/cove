//! The signing tools (E20.4 to E20.7): users register OpenPGP and SSH signing keys (`users` toolset),
//! `verify_signatures` reports whether commits and tags are signed with a registered key (`protection`, off by default),
//! administrators read and change the trust model and the instance's own signing (`users`).
//!
//! Public keys only: a secret key is refused. Titles and logins are user content and come back as
//! delimited data.

use cove_core::repos::RepoRef;
use cove_core::signing::{
    self, AddSigningKey, InstanceRule, SignatureStatus, SigningKeyInfo, TrustModel, UpdateSigningSettings,
    VerifySignatures,
};
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};
use crate::tools::users::UserArg;

const USER_READ: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const USER_WRITE: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];
const REPO_READ: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const ADMIN_READ: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Admin)];
const ADMIN_WRITE: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// `add_signing_key`.
pub const ADD_SIGNING_KEY: ToolSpec = ToolSpec {
    name: "add_signing_key",
    title: "Add a signing key",
    description: "Register a public key that signs your commits and tags: an armored OpenPGP public key block (`-----BEGIN PGP PUBLIC KEY BLOCK-----`) or one SSH public key line, or `ssh_key`: the id of a key of your SSH key store (list_ssh_keys) to mark for signing. Never a secret key (refused as secret_key). The addresses of an OpenPGP key's user IDs are checked against your verified e-mail addresses. Adding a key you registered already refreshes it (a new expiry date or a revocation takes effect). A key can belong to one account only (conflict key_taken).",
    toolset: "users",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: USER_WRITE,
    budget: Budget::DEFAULT,
};

/// `list_signing_keys`.
pub const LIST_SIGNING_KEYS: ToolSpec = ToolSpec {
    name: "list_signing_keys",
    title: "List signing keys",
    description: "List signing keys (OpenPGP and SSH), oldest first: your own, or another user's as an administrator. Shows fingerprint, type and the addresses of the user IDs with whether each is verified.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: USER_READ,
    budget: Budget::DEFAULT,
};

/// `delete_signing_key`.
pub const DELETE_SIGNING_KEY: ToolSpec = ToolSpec {
    name: "delete_signing_key",
    title: "Delete a signing key",
    description: "Delete a signing key by id: signatures made with it stop verifying at once. Give confirm with the key's fingerprint. The key can be added again.",
    toolset: "users",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: USER_WRITE,
    budget: Budget::DEFAULT,
};

/// `verify_signatures`.
pub const VERIFY_SIGNATURES: ToolSpec = ToolSpec {
    name: "verify_signatures",
    title: "Verify signatures",
    description: "Check the signatures of commits (and annotated tags) of a repository against the registered signing keys, in-process. Give object ids (commit ids or tag object ids, at most 100). Each result says verified, unverified or unsigned and why (reason: valid, instance_key, unknown_key, bad_signature, expired_key, revoked_key, email_mismatch, ...). get_commit shows the same for one commit.",
    toolset: "protection",
    effect: Effect::Read,
    open_world: false,
    scopes: REPO_READ,
    budget: Budget::DEFAULT,
};

/// `get_signing_settings`.
pub const GET_SIGNING_SETTINGS: ToolSpec = ToolSpec {
    name: "get_signing_settings",
    title: "Get the signing settings",
    description: "Show the trust model (collaborator or committer) and the rule for signing the commits the instance creates (never, always, verified_users), with the instance's public signing key. Administrators only.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: ADMIN_READ,
    budget: Budget::DEFAULT,
};

/// `update_signing_settings`.
pub const UPDATE_SIGNING_SETTINGS: ToolSpec = ToolSpec {
    name: "update_signing_settings",
    title: "Change the signing settings",
    description: "Set the trust model (`collaborator`: a valid signature of any registered key of an active user; `committer`: the committer's address must also be a verified address of the key's owner) and/or the rule for the commits the instance creates (`never`, `always`, `verified_users`: only for users with a verified address). The instance key is made on first use; its public part is in get_signing_settings. Administrators only.",
    toolset: "users",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: ADMIN_WRITE,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(ADD_SIGNING_KEY, add_signing_key)
        .add(LIST_SIGNING_KEYS, list_signing_keys)
        .add(DELETE_SIGNING_KEY, delete_signing_key)
        .add(VERIFY_SIGNATURES, verify_signatures)
        .add(GET_SIGNING_SETTINGS, get_signing_settings)
        .add(UPDATE_SIGNING_SETTINGS, update_signing_settings);
}

/// Input of `add_signing_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddSigningKeyInput {
    /// An armored OpenPGP public key block, or one SSH public key line. Give this or `ssh_key`.
    #[serde(default)]
    pub key: Option<String>,
    /// The id of a key of your SSH key store to mark for signing.
    #[serde(default)]
    pub ssh_key: Option<i64>,
    /// The title, at most 100 characters; default the primary user ID or the comment of the key line.
    #[serde(default)]
    pub title: Option<String>,
    /// The owner: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of `list_signing_keys`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListSigningKeysInput {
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

/// Input of `delete_signing_key`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteSigningKeyInput {
    /// The key's id, from list_signing_keys.
    pub key: i64,
    /// The key's fingerprint, to confirm which key is deleted. A wrong value changes nothing.
    pub confirm: String,
}

/// Input of `verify_signatures`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifySignaturesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Commit ids or annotated-tag object ids (full hexadecimal), 1 to 100.
    pub objects: Vec<String>,
}

/// Input of `update_signing_settings`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSigningSettingsInput {
    /// `collaborator` or `committer`.
    #[serde(default)]
    pub trust_model: Option<TrustModelArg>,
    /// `never`, `always` or `verified_users`.
    #[serde(default)]
    pub instance_rule: Option<InstanceRuleArg>,
}

/// The trust model.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrustModelArg {
    /// A valid signature of any registered key of an active user.
    Collaborator,
    /// The committer's address must also be verified for the key's owner.
    Committer,
}

/// When the instance signs.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstanceRuleArg {
    /// Never.
    Never,
    /// Every commit the server creates.
    Always,
    /// Commits made for users with a verified address.
    VerifiedUsers,
}

impl From<TrustModelArg> for TrustModel {
    fn from(v: TrustModelArg) -> Self {
        match v {
            TrustModelArg::Collaborator => TrustModel::Collaborator,
            TrustModelArg::Committer => TrustModel::Committer,
        }
    }
}

impl From<TrustModel> for TrustModelArg {
    fn from(v: TrustModel) -> Self {
        match v {
            TrustModel::Collaborator => TrustModelArg::Collaborator,
            TrustModel::Committer => TrustModelArg::Committer,
        }
    }
}

impl From<InstanceRuleArg> for InstanceRule {
    fn from(v: InstanceRuleArg) -> Self {
        match v {
            InstanceRuleArg::Never => InstanceRule::Never,
            InstanceRuleArg::Always => InstanceRule::Always,
            InstanceRuleArg::VerifiedUsers => InstanceRule::VerifiedUsers,
        }
    }
}

impl From<InstanceRule> for InstanceRuleArg {
    fn from(v: InstanceRule) -> Self {
        match v {
            InstanceRule::Never => InstanceRuleArg::Never,
            InstanceRule::Always => InstanceRuleArg::Always,
            InstanceRule::VerifiedUsers => InstanceRuleArg::VerifiedUsers,
        }
    }
}

/// An address of a key's user ID.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AddressView {
    /// The address.
    pub email: String,
    /// The owner has it verified.
    pub verified: bool,
}

/// A signing key.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SigningKeyView {
    /// The stable id.
    pub id: i64,
    /// The owner's user id.
    pub user_id: i64,
    /// `openpgp` or `ssh`.
    pub kind: String,
    /// The title (user content).
    pub title: Untrusted,
    /// The fingerprint.
    pub fingerprint: String,
    /// The key type.
    pub key_type: String,
    /// The size in bits.
    pub bits: u32,
    /// The id of the SSH key store key this was marked from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<i64>,
    /// The addresses of an OpenPGP key's user IDs.
    pub addresses: Vec<AddressView>,
    /// When it was added (RFC 3339, UTC).
    pub created_at: String,
}

impl From<SigningKeyInfo> for SigningKeyView {
    fn from(key: SigningKeyInfo) -> Self {
        SigningKeyView {
            id: key.id,
            user_id: key.user.get(),
            kind: key.kind,
            title: Untrusted::new(key.title),
            fingerprint: key.fingerprint,
            key_type: key.key_type,
            bits: key.bits,
            ssh_key: key.ssh_key.map(|k| k.get()),
            addresses: key
                .addresses
                .into_iter()
                .map(|a| AddressView {
                    email: a.email,
                    verified: a.verified,
                })
                .collect(),
            created_at: key.created_at.to_string(),
        }
    }
}

impl ToolOutput for SigningKeyView {}

/// The verification of one signature.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SignatureView {
    /// The object id.
    pub object: String,
    /// `commit` or `tag`.
    pub kind: String,
    /// `verified`, `unverified` or `unsigned`.
    pub state: String,
    /// Why: valid, instance_key, unsigned, unknown_key, bad_signature, expired_key, revoked_key,
    /// not_yet_valid_key, key_not_for_signing, email_mismatch, signer_disabled, unsupported_format,
    /// unsupported_algorithm or malformed.
    pub reason: String,
    /// `openpgp`, `ssh` or `x509`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// The login of the user whose key signed (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer: Option<Untrusted>,
    /// The fingerprint of the signing key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_fingerprint: Option<String>,
}

impl From<SignatureStatus> for SignatureView {
    fn from(s: SignatureStatus) -> Self {
        SignatureView {
            object: s.object,
            kind: s.kind.to_owned(),
            state: s.state.as_str().to_owned(),
            reason: s.reason,
            format: s.format,
            signer: s.signer.map(|s| Untrusted::new(s.login)),
            key_fingerprint: s.key_fingerprint,
        }
    }
}

async fn add_signing_key(call: ToolCall, input: AddSigningKeyInput) -> Result<SigningKeyView, ToolError> {
    let key = signing::add_signing_key(
        call.ctx(),
        call.actor(),
        AddSigningKey {
            user: input.user.map(UserRef::from),
            title: input.title,
            key: input.key,
            ssh_key: input.ssh_key,
        },
    )
    .await?;
    Ok(key.into())
}

async fn list_signing_keys(
    call: ToolCall,
    input: ListSigningKeysInput,
) -> Result<Listing<SigningKeyView>, ToolError> {
    let user = input.user.map(UserRef::from);
    call.page(
        input.cursor,
        input.limit,
        |page| signing::list_signing_keys(call.ctx(), call.actor(), user.clone(), page),
        SigningKeyView::from,
    )
    .await
}

/// The result of `delete_signing_key`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SigningKeyDeleted {
    /// The id of the deleted key.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for SigningKeyDeleted {}

async fn delete_signing_key(
    call: ToolCall,
    input: DeleteSigningKeyInput,
) -> Result<SigningKeyDeleted, ToolError> {
    let key = signing::get_signing_key(call.ctx(), call.actor(), input.key).await?;
    check_confirm(&input.confirm, &key.fingerprint)?;
    signing::delete_signing_key(call.ctx(), call.actor(), input.key).await?;
    Ok(SigningKeyDeleted {
        id: input.key,
        message: "The key is deleted; signatures made with it no longer verify. It can be added again."
            .to_owned(),
    })
}

/// The result of `verify_signatures`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SignaturesOutput {
    /// One result per object that is a commit or a tag, in the order asked.
    pub results: Vec<SignatureView>,
}

impl ToolOutput for SignaturesOutput {}

async fn verify_signatures(
    call: ToolCall,
    input: VerifySignaturesInput,
) -> Result<SignaturesOutput, ToolError> {
    let results = signing::verify_signatures(
        call.ctx(),
        call.actor(),
        VerifySignatures {
            repo: RepoRef::from(input.repository),
            objects: input.objects,
        },
    )
    .await?;
    Ok(SignaturesOutput {
        results: results.into_iter().map(SignatureView::from).collect(),
    })
}

/// The signing settings.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SigningSettingsView {
    /// The trust model.
    pub trust_model: TrustModelArg,
    /// The rule for the instance's own signatures.
    pub instance_rule: InstanceRuleArg,
    /// The instance's public signing key line (made on first use).
    pub instance_public_key: String,
    /// Its SHA-256 fingerprint.
    pub instance_fingerprint: String,
    /// A line for git's `gpg.ssh.allowedSignersFile`.
    pub allowed_signers: String,
}

impl ToolOutput for SigningSettingsView {}

async fn view(call: &ToolCall) -> Result<SigningSettingsView, ToolError> {
    let settings = signing::get_signing_settings(call.ctx(), call.actor()).await?;
    let key = signing::instance_signing_key(call.ctx()).await?;
    Ok(SigningSettingsView {
        trust_model: settings.trust_model.into(),
        instance_rule: settings.instance_rule.into(),
        instance_public_key: key.public_key,
        instance_fingerprint: key.fingerprint,
        allowed_signers: key.allowed_signers,
    })
}

async fn get_signing_settings(call: ToolCall, _input: EmptyInput) -> Result<SigningSettingsView, ToolError> {
    view(&call).await
}

/// No input.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyInput {}

async fn update_signing_settings(
    call: ToolCall,
    input: UpdateSigningSettingsInput,
) -> Result<SigningSettingsView, ToolError> {
    signing::update_signing_settings(
        call.ctx(),
        call.actor(),
        UpdateSigningSettings {
            trust_model: input.trust_model.map(Into::into),
            instance_rule: input.instance_rule.map(Into::into),
        },
    )
    .await?;
    view(&call).await
}
