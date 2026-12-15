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

/// Adds the tools of the toolset.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_TOOL_CALLS, list_tool_calls)
        .add(SET_TWO_FACTOR_POLICY, set_two_factor_policy);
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
