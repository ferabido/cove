//! The `instance` toolset: `get_instance` and `whoami` (E03.7). `list_toolsets` and `enable_toolset` are in
//! `discovery.rs`.

use cove_core::{Actor, instance, tokens, users};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::server::SERVER_NAME;

/// `get_instance`: for everyone, so no scope is needed.
pub const GET_INSTANCE: ToolSpec = ToolSpec {
    name: "get_instance",
    title: "Get the instance",
    description: "Describe the forge you are connected to: its name, version, public URL, MCP URL, the interfaces it offers and whether signing in is required. Nothing secret. Use whoami to see who you are.",
    toolset: "instance",
    effect: Effect::Read,
    open_world: false,
    scopes: &[],
    budget: Budget::DEFAULT,
};

/// `whoami`.
pub const WHOAMI: ToolSpec = ToolSpec {
    name: "whoami",
    title: "Who am I",
    description: "Show who this connection acts as: the user, whether they are an administrator, and for a token its name, scopes, read-only flag and repository restriction. Never shows the token's value.",
    toolset: "instance",
    effect: Effect::Read,
    open_world: false,
    scopes: &[],
    budget: Budget::DEFAULT,
};

/// Adds the tools of the toolset.
pub fn register(registry: &mut Registry) {
    registry.add(GET_INSTANCE, get_instance).add(WHOAMI, whoami);
}

/// Input of the tools without arguments.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoInput {}

/// The instance.
#[derive(Debug, Serialize, JsonSchema)]
pub struct InstanceInfo {
    /// The product name.
    pub name: String,
    /// The server's version.
    pub version: String,
    /// The public URL of the instance, without a trailing slash.
    pub base_url: String,
    /// The URL of this MCP endpoint.
    pub mcp_url: String,
    /// The interfaces the instance offers, by name (`mcp`; more as they are added).
    pub interfaces: Vec<String>,
    /// Whether anonymous visitors see nothing: sign in (use a token) to see anything.
    pub require_sign_in: bool,
}

impl ToolOutput for InstanceInfo {}

async fn get_instance(call: ToolCall, _input: NoInput) -> Result<InstanceInfo, ToolError> {
    let base_url = call.config().base_url.trim_end_matches('/').to_owned();
    Ok(InstanceInfo {
        name: SERVER_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        mcp_url: format!("{base_url}{}", crate::MCP_PATH),
        base_url,
        interfaces: vec!["mcp".to_owned()],
        require_sign_in: instance::require_sign_in(call.ctx()),
    })
}

/// The kind of actor of a connection.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Anonymous,
    User,
    Token,
    System,
}

/// Who the connection acts as.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Whoami {
    /// `anonymous` (no token), `user`, `token` (the usual case) or `system` (local administration).
    pub actor: ActorKind,
    /// The user's id; absent for anonymous and system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    /// The user's name, when it could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Administrator of the instance (always true for `system`).
    pub is_admin: bool,
    /// The token, when the actor is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<TokenSummary>,
}

impl ToolOutput for Whoami {}

/// The token behind the connection; never its value.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TokenSummary {
    /// The token's id.
    pub id: i64,
    /// The token's name (user content), when it could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Untrusted>,
    /// The scopes, like `read:repository`.
    pub scopes: Vec<String>,
    /// The token may only read, whatever its scopes say.
    pub read_only: bool,
    /// The ids of the repositories the token is restricted to; absent when it is not restricted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restricted_to_repository_ids: Option<Vec<i64>>,
    /// When it expires (RFC 3339, UTC); absent when never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

async fn whoami(call: ToolCall, _input: NoInput) -> Result<Whoami, ToolError> {
    let actor = call.actor();
    let kind = match actor {
        // A deploy key only signs in over SSH; it never reaches MCP and would be told as anonymous.
        Actor::Anonymous | Actor::DeployKey(_) => ActorKind::Anonymous,
        Actor::User(_) => ActorKind::User,
        Actor::Token(_) => ActorKind::Token,
        Actor::System => ActorKind::System,
    };
    let user_id = actor.user_id();
    // The name and the token's name need `read:user`; a token without it is still told who it is.
    let user = match user_id {
        Some(id) => users::get_user(call.ctx(), actor, id.into())
            .await
            .ok()
            .map(|user| user.name),
        None => None,
    };
    let is_admin = match actor {
        Actor::System => true,
        Actor::User(user) => user.is_admin(),
        Actor::Token(token) => token.is_admin(),
        Actor::Anonymous | Actor::DeployKey(_) => false,
    };
    let token = match actor {
        Actor::Token(token) => {
            let info = tokens::get_token(call.ctx(), actor, token.token()).await.ok();
            Some(TokenSummary {
                id: token.token().get(),
                name: info.as_ref().and_then(|info| Untrusted::non_empty(&info.name)),
                scopes: token.scopes().to_vec().iter().map(ToString::to_string).collect(),
                read_only: token.read_only(),
                restricted_to_repository_ids: token
                    .repositories()
                    .map(|list| list.iter().map(|repo| repo.get()).collect()),
                expires_at: info.and_then(|info| info.expires_at).map(|at| at.to_string()),
            })
        }
        _ => None,
    };
    Ok(Whoami {
        actor: kind,
        user_id: user_id.map(|id| id.get()),
        user,
        is_admin,
        token,
    })
}
