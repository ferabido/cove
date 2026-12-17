//! The `admin` toolset (not enabled by default): tools for administrators of the instance. E03.9 adds
//! `list_tool_calls`, the audit trail of tool calls.

use cove_core::audit::{self, ToolCallEntry, ToolCallQuery};
use cove_core::instance::{self, UpdateInstanceSettings};
use cove_core::{Access, ActorRef, Scope, ScopeCategory, Timestamp, UserId, codes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};

/// The scope that lets a token see the admin tools.
const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Admin)];

/// The scope that lets a token change instance settings.
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// The most bytes of one call's arguments in a listing.
const ARGUMENTS_MAX_BYTES: usize = 1024;

/// `list_tool_calls`.
pub const LIST_TOOL_CALLS: ToolSpec = ToolSpec {
    name: "list_tool_calls",
    title: "List tool calls (audit trail)",
    description: "List the audit trail of tool calls, newest first, one page at a time: who (user, token) called which tool, on what target, with which outcome (ok or an error code), how long it took and with which arguments (secrets are never recorded). Filter by user_id, tool, outcome and a time range (since inclusive, until exclusive, RFC 3339). Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `set_two_factor_policy`.
pub const SET_TWO_FACTOR_POLICY: ToolSpec = ToolSpec {
    name: "set_two_factor_policy",
    title: "Set the two-factor policy",
    description: "Require two-factor authentication for every user of the instance, or stop requiring it (administrators only). While it is required, users without a second factor (an authenticator app, a passkey or a security key) are sent to set one up right after signing in and can do nothing else on the web interface until they have. Access tokens are not affected. Returns the policy now in force.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `adopt_repositories`.
pub const ADOPT_REPOSITORIES: ToolSpec = ToolSpec {
    name: "adopt_repositories",
    title: "Adopt existing repositories",
    description: "Take bare git repositories that already lie on the server into the forge (administrators only): one repository, or with tree true a tree of owner/name.git directories. Modes: move (default, the source is gone), copy, hardlink (same file system). Sources with symbolic links or inside the data directory are refused; a taken name is skipped and its source left alone. Adopted repositories are private unless visibility says otherwise. Returns what was adopted and skipped.",
    toolset: "admin",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_instance_settings`.
pub const GET_INSTANCE_SETTINGS: ToolSpec = ToolSpec {
    name: "get_instance_settings",
    title: "Get the instance settings",
    description: "Show the settings administrators change at run time: whether signing in is required, discovery, how long deleted repositories and the audit trail are kept, who may create organizations, OAuth registration, the second-factor policy (require_two_factor, two_factor_external), local passwords, the toolsets new MCP sessions start with (mcp_default_toolsets) and the instance limits (0 means no limit). Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_instance_settings`.
pub const UPDATE_INSTANCE_SETTINGS: ToolSpec = ToolSpec {
    name: "update_instance_settings",
    title: "Change the instance settings",
    description: "Change instance settings; arguments left out stay as they are, and a change applies to the next call (MCP sessions already open keep their toolsets). mcp_default_toolsets sets the toolsets new MCP sessions start with (a list of toolset names; the discovery toolset instance is always on). two_factor_external says whether sign-ins through authentication sources ask for the second factor: password (sources that check a password, LDAP and SMTP; the default), all or none. The max_* limits are 0 for no limit (sizes in megabytes). Administrators only. Returns the settings now in force.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools of the toolset.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_TOOL_CALLS, list_tool_calls)
        .add(SET_TWO_FACTOR_POLICY, set_two_factor_policy)
        .add(ADOPT_REPOSITORIES, adopt_repositories)
        .add(GET_INSTANCE_SETTINGS, get_instance_settings)
        .add(UPDATE_INSTANCE_SETTINGS, update_instance_settings);
}

/// Input of `get_instance_settings`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetInstanceSettingsInput {}

/// How sign-ins through authentication sources treat the second factor.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TwoFactorExternalArg {
    Password,
    All,
    None,
}

impl From<instance::TwoFactorExternal> for TwoFactorExternalArg {
    fn from(mode: instance::TwoFactorExternal) -> Self {
        match mode {
            instance::TwoFactorExternal::Password => Self::Password,
            instance::TwoFactorExternal::All => Self::All,
            instance::TwoFactorExternal::None => Self::None,
        }
    }
}

impl From<TwoFactorExternalArg> for instance::TwoFactorExternal {
    fn from(mode: TwoFactorExternalArg) -> Self {
        match mode {
            TwoFactorExternalArg::Password => Self::Password,
            TwoFactorExternalArg::All => Self::All,
            TwoFactorExternalArg::None => Self::None,
        }
    }
}

/// The instance settings.
#[derive(Debug, Serialize, JsonSchema)]
pub struct InstanceSettingsView {
    /// Anonymous visitors see nothing.
    pub require_sign_in: bool,
    /// Anonymous visitors may not search repositories and users.
    pub discovery_requires_sign_in: bool,
    /// Days a deleted repository stays in the trash.
    pub repository_trash_days: u32,
    /// Days the audit trail of tool calls is kept; 0 keeps it forever.
    pub audit_retention_days: u32,
    /// Users who are not administrators may create organizations.
    pub users_may_create_organizations: bool,
    /// The default branches are indexed for code search across repositories.
    pub code_search_enabled: bool,
    /// Clients may register themselves at the OAuth server.
    pub oauth_dynamic_registration: bool,
    /// Every user must have a second factor.
    pub require_two_factor: bool,
    /// Whether sign-ins through authentication sources ask for the second factor.
    pub two_factor_external: TwoFactorExternalArg,
    /// Only administrators sign in with a local password.
    pub local_passwords_disabled: bool,
    /// The toolsets a new MCP session starts with.
    pub mcp_default_toolsets: Vec<String>,
    /// Repositories one user may own; 0: no limit.
    pub max_repositories_per_user: u32,
    /// Megabytes a repository may grow to; 0: no limit.
    pub max_repository_size_mb: u64,
    /// Megabytes of the largest file a push may add; 0: no limit.
    pub max_push_file_size_mb: u64,
    /// Megabytes of the largest upload; 0: no limit.
    pub max_upload_size_mb: u64,
}

impl crate::output::ToolOutput for InstanceSettingsView {}

impl From<instance::InstanceSettings> for InstanceSettingsView {
    fn from(settings: instance::InstanceSettings) -> Self {
        Self {
            require_sign_in: settings.require_sign_in,
            discovery_requires_sign_in: settings.discovery_requires_sign_in,
            repository_trash_days: settings.repository_trash_days,
            audit_retention_days: settings.audit_retention_days,
            users_may_create_organizations: settings.users_may_create_organizations,
            code_search_enabled: settings.code_search_enabled,
            oauth_dynamic_registration: settings.oauth_dynamic_registration,
            require_two_factor: settings.require_two_factor,
            two_factor_external: settings.two_factor_external.into(),
            local_passwords_disabled: settings.local_passwords_disabled,
            mcp_default_toolsets: settings.mcp_default_toolsets,
            max_repositories_per_user: settings.max_repositories_per_user,
            max_repository_size_mb: settings.max_repository_size_mb,
            max_push_file_size_mb: settings.max_push_file_size_mb,
            max_upload_size_mb: settings.max_upload_size_mb,
        }
    }
}

async fn get_instance_settings(
    call: ToolCall,
    _input: GetInstanceSettingsInput,
) -> Result<InstanceSettingsView, ToolError> {
    Ok(instance::get_instance_settings(call.ctx(), call.actor())
        .await?
        .into())
}

/// Input of `update_instance_settings`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateInstanceSettingsInput {
    /// Anonymous visitors see nothing.
    #[serde(default)]
    pub require_sign_in: Option<bool>,
    /// Anonymous visitors may not search.
    #[serde(default)]
    pub discovery_requires_sign_in: Option<bool>,
    /// Days a deleted repository stays in the trash, 0 to 3650.
    #[serde(default)]
    pub repository_trash_days: Option<u32>,
    /// Days the audit trail is kept, 0 (forever) to 3650.
    #[serde(default)]
    pub audit_retention_days: Option<u32>,
    /// Users who are not administrators may create organizations.
    #[serde(default)]
    pub users_may_create_organizations: Option<bool>,
    /// Index the default branches for code search across repositories (a job builds the index), or remove
    /// the index.
    #[serde(default)]
    pub code_search_enabled: Option<bool>,
    /// Clients may register themselves at the OAuth server.
    #[serde(default)]
    pub oauth_dynamic_registration: Option<bool>,
    /// Every user must have a second factor.
    #[serde(default)]
    pub require_two_factor: Option<bool>,
    /// `password`, `all` or `none`: which sign-ins through authentication sources ask for the second factor.
    #[serde(default)]
    pub two_factor_external: Option<TwoFactorExternalArg>,
    /// The toolsets new MCP sessions start with, by name (see list_toolsets); an empty list leaves only
    /// the always-on `instance` toolset.
    #[serde(default)]
    pub mcp_default_toolsets: Option<Vec<String>>,
    /// Repositories one user may own; 0 removes the limit.
    #[serde(default)]
    pub max_repositories_per_user: Option<u32>,
    /// Megabytes a repository may grow to; 0 removes the limit.
    #[serde(default)]
    pub max_repository_size_mb: Option<u64>,
    /// Megabytes of the largest file a push may add; 0 removes the limit.
    #[serde(default)]
    pub max_push_file_size_mb: Option<u64>,
    /// Megabytes of the largest upload; 0 removes the limit.
    #[serde(default)]
    pub max_upload_size_mb: Option<u64>,
}

async fn update_instance_settings(
    call: ToolCall,
    input: UpdateInstanceSettingsInput,
) -> Result<InstanceSettingsView, ToolError> {
    let settings = instance::update_instance_settings(
        call.ctx(),
        call.actor(),
        UpdateInstanceSettings {
            require_sign_in: input.require_sign_in,
            discovery_requires_sign_in: input.discovery_requires_sign_in,
            repository_trash_days: input.repository_trash_days,
            audit_retention_days: input.audit_retention_days,
            users_may_create_organizations: input.users_may_create_organizations,
            code_search_enabled: input.code_search_enabled,
            oauth_dynamic_registration: input.oauth_dynamic_registration,
            require_two_factor: input.require_two_factor,
            two_factor_external: input.two_factor_external.map(Into::into),
            mcp_default_toolsets: input.mcp_default_toolsets,
            max_repositories_per_user: input.max_repositories_per_user,
            max_repository_size_mb: input.max_repository_size_mb,
            max_push_file_size_mb: input.max_push_file_size_mb,
            max_upload_size_mb: input.max_upload_size_mb,
            ..Default::default()
        },
    )
    .await?;
    Ok(settings.into())
}

/// Input of `set_two_factor_policy`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetTwoFactorPolicyInput {
    /// `true`: every user must have a second factor; `false`: it is optional.
    pub require: bool,
}

/// The two-factor policy.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TwoFactorPolicy {
    /// Whether every user must have a second factor.
    pub require_two_factor: bool,
}

impl crate::output::ToolOutput for TwoFactorPolicy {}

async fn set_two_factor_policy(
    call: ToolCall,
    input: SetTwoFactorPolicyInput,
) -> Result<TwoFactorPolicy, ToolError> {
    let settings = instance::update_instance_settings(
        call.ctx(),
        call.actor(),
        UpdateInstanceSettings {
            require_two_factor: Some(input.require),
            ..Default::default()
        },
    )
    .await?;
    Ok(TwoFactorPolicy {
        require_two_factor: settings.require_two_factor,
    })
}

/// Input of `list_tool_calls`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListToolCallsInput {
    /// Only calls of this user (numeric id), also those through the user's tokens.
    #[serde(default)]
    pub user_id: Option<i64>,
    /// Only calls of this tool (exact name).
    #[serde(default)]
    pub tool: Option<String>,
    /// Only calls with this outcome: `ok` or an error code such as `forbidden`, `not_found`, `invalid`.
    #[serde(default)]
    pub outcome: Option<String>,
    /// Only calls at or after this time (RFC 3339, for example 2026-12-13T00:00:00Z).
    #[serde(default)]
    pub since: Option<String>,
    /// Only calls before this time (RFC 3339).
    #[serde(default)]
    pub until: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most calls on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// One call in the trail.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ToolCallItem {
    /// The id; newer calls have larger ids.
    pub id: i64,
    /// When the call ended (RFC 3339, UTC).
    pub at: String,
    /// Who called: `user`, `token`, `anonymous` or `system`.
    pub actor: &'static str,
    /// The user behind the actor; absent for anonymous and system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    /// The id of the access token (never its value); absent unless the actor was a token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_id: Option<i64>,
    /// The tool's name as the client sent it.
    pub tool: String,
    /// What the call was about (`repository:42`), when the tool says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// `ok` or the error code of the result (`cancelled` when the client cancelled).
    pub outcome: String,
    /// How long the call took, in milliseconds.
    pub duration_ms: u64,
    /// The arguments of the call as JSON text, with secrets replaced by `"[redacted]"` and long values cut
    /// (client-supplied, so data).
    pub arguments: Untrusted,
}

impl From<ToolCallEntry> for ToolCallItem {
    fn from(entry: ToolCallEntry) -> ToolCallItem {
        let (actor, user_id, token_id) = match entry.actor {
            ActorRef::Anonymous => ("anonymous", None, None),
            ActorRef::System => ("system", None, None),
            ActorRef::User { user } => ("user", Some(user.get()), None),
            ActorRef::Token { user, token } => ("token", Some(user.get()), Some(token.get())),
            ActorRef::DeployKey { key } => ("deploy_key", None, Some(key.get())),
        };
        let arguments = serde_json::to_string(&Value::Object(Map::from_iter(entry.arguments)))
            .unwrap_or_else(|_| "{}".to_owned());
        ToolCallItem {
            id: entry.id,
            at: entry.at.to_string(),
            actor,
            user_id,
            token_id,
            tool: entry.tool,
            target: entry.target,
            outcome: entry.outcome,
            duration_ms: entry.duration_ms,
            arguments: Untrusted::bounded(&arguments, ARGUMENTS_MAX_BYTES),
        }
    }
}

fn time(field: &'static str, text: Option<String>) -> Result<Option<Timestamp>, ToolError> {
    text.map(|text| {
        text.parse::<Timestamp>()
            .map_err(|_| ToolError::invalid(field, codes::INVALID))
    })
    .transpose()
}

async fn list_tool_calls(
    call: ToolCall,
    input: ListToolCallsInput,
) -> Result<Listing<ToolCallItem>, ToolError> {
    let query = ToolCallQuery {
        user: input.user_id.map(UserId::new),
        tool: input.tool,
        outcome: input.outcome,
        since: time("since", input.since)?,
        until: time("until", input.until)?,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| audit::list_tool_calls(call.ctx(), call.actor(), query.clone(), page),
        ToolCallItem::from,
    )
    .await
}

/// Input of `adopt_repositories`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdoptRepositoriesInput {
    /// The absolute directory on the server: one bare repository, or the root of a tree.
    pub source: String,
    /// Read the directory as a tree of `owner/name.git`; default false.
    #[serde(default)]
    pub tree: Option<bool>,
    /// The owner (user or organization name) of a single repository or of flat entries.
    #[serde(default)]
    pub owner: Option<String>,
    /// The name of a single repository; the directory's name without `.git` when omitted.
    #[serde(default)]
    pub name: Option<String>,
    /// `move` (default), `copy` or `hardlink`.
    #[serde(default)]
    pub mode: Option<AdoptModeArg>,
    /// `public`, `internal` or `private` (default).
    #[serde(default)]
    pub visibility: Option<crate::tools::repositories::VisibilityArg>,
}

/// How the files come over.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdoptModeArg {
    Move,
    Copy,
    Hardlink,
}

/// A skipped directory.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AdoptSkippedView {
    /// The directory.
    pub path: String,
    /// Why it was left alone.
    pub reason: String,
}

/// The result of `adopt_repositories`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AdoptResult {
    /// The adopted repositories as `owner/name`.
    pub adopted: Vec<String>,
    /// What was left alone.
    pub skipped: Vec<AdoptSkippedView>,
}

impl crate::output::ToolOutput for AdoptResult {}

async fn adopt_repositories(call: ToolCall, input: AdoptRepositoriesInput) -> Result<AdoptResult, ToolError> {
    use cove_core::repos::{self, AdoptMode, AdoptRepositories};
    let report = repos::adopt_repositories(
        call.ctx(),
        call.actor(),
        AdoptRepositories {
            source: input.source,
            tree: input.tree.unwrap_or(false),
            owner: input.owner.map(cove_core::users::UserRef::Name),
            name: input.name,
            mode: match input.mode {
                None | Some(AdoptModeArg::Move) => AdoptMode::Move,
                Some(AdoptModeArg::Copy) => AdoptMode::Copy,
                Some(AdoptModeArg::Hardlink) => AdoptMode::Hardlink,
            },
            visibility: input.visibility.map(Into::into).unwrap_or_default(),
        },
    )
    .await?;
    Ok(AdoptResult {
        adopted: report.adopted.into_iter().map(|r| r.full_name).collect(),
        skipped: report
            .skipped
            .into_iter()
            .map(|s| AdoptSkippedView {
                path: s.path,
                reason: s.reason,
            })
            .collect(),
    })
}
