//! Dynamic discovery in the `instance` toolset (E03.5): `list_toolsets`, `enable_toolset` and
//! `disable_toolset`. They change only the session's tool list, never the forge, so they are read tools
//! without a scope: every connection, read-only tokens and anonymous ones included, can grow and shrink
//! its own list. A change is announced with `notifications/tools/list_changed`.

use cove_core::codes;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::INSTANCE;

/// `list_toolsets`.
pub const LIST_TOOLSETS: ToolSpec = ToolSpec {
    name: "list_toolsets",
    title: "List toolsets",
    description: "List the toolsets of this server: name, title, what they are for, whether this session has them enabled, and how many of their tools this connection may use. Use enable_toolset to add one.",
    toolset: INSTANCE.name,
    effect: Effect::Read,
    open_world: false,
    scopes: &[],
    budget: Budget::DEFAULT,
};

/// `enable_toolset`.
pub const ENABLE_TOOLSET: ToolSpec = ToolSpec {
    name: "enable_toolset",
    title: "Enable a toolset",
    description: "Add a toolset's tools to this session (the name from list_toolsets). Changes only this session's tool list, nothing in the forge. Returns the tools that this connection may now use.",
    toolset: INSTANCE.name,
    effect: Effect::Read,
    open_world: false,
    scopes: &[],
    budget: Budget::DEFAULT,
};

/// `disable_toolset`.
pub const DISABLE_TOOLSET: ToolSpec = ToolSpec {
    name: "disable_toolset",
    title: "Disable a toolset",
    description: "Remove a toolset's tools from this session to keep the tool list short. Changes nothing in the forge. The instance toolset stays: it holds these tools.",
    toolset: INSTANCE.name,
    effect: Effect::Read,
    open_world: false,
    scopes: &[],
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_TOOLSETS, list_toolsets)
        .add(ENABLE_TOOLSET, enable_toolset)
        .add(DISABLE_TOOLSET, disable_toolset);
}

/// Input of `list_toolsets`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListToolsetsInput {}

/// Input of `enable_toolset` and `disable_toolset`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolsetInput {
    /// The toolset's name, as list_toolsets shows it.
    pub name: String,
}

/// The toolsets.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ToolsetList {
    /// Every toolset of the server, in a fixed order.
    pub toolsets: Vec<ToolsetInfo>,
}

impl ToolOutput for ToolsetList {}

/// One toolset.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ToolsetInfo {
    /// The name, for enable_toolset.
    pub name: String,
    /// A short title.
    pub title: String,
    /// What its tools are for.
    pub description: String,
    /// Whether this session has it enabled.
    pub enabled: bool,
    /// How many of its tools this connection may use (by its token's scopes) once it is enabled.
    pub tool_count: u32,
}

/// The result of enabling or disabling a toolset.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ToolsetChange {
    /// The toolset.
    pub name: String,
    /// Whether it is enabled now.
    pub enabled: bool,
    /// Whether the call changed the tool list (false when it was enabled, or disabled, already).
    pub changed: bool,
    /// The toolset's tools this connection may use: available now when enabled, gone when disabled.
    pub tools: Vec<String>,
}

impl ToolOutput for ToolsetChange {}

async fn list_toolsets(call: ToolCall, _input: ListToolsetsInput) -> Result<ToolsetList, ToolError> {
    let server = call.server();
    let available: Vec<&'static str> = server
        .available_tools(call.actor(), call.session())
        .map(|tool| tool.spec().toolset)
        .collect();
    let toolsets = server
        .registry()
        .toolsets()
        .iter()
        .map(|toolset| ToolsetInfo {
            name: toolset.name.to_owned(),
            title: toolset.title.to_owned(),
            description: toolset.description.to_owned(),
            enabled: call.session().is_enabled(toolset.name),
            tool_count: u32::try_from(available.iter().filter(|name| **name == toolset.name).count())
                .unwrap_or(u32::MAX),
        })
        .collect();
    Ok(ToolsetList { toolsets })
}

async fn enable_toolset(call: ToolCall, input: ToolsetInput) -> Result<ToolsetChange, ToolError> {
    let name = known(&call, &input.name)?;
    let changed = call.session().enable(name);
    if changed {
        call.notify_tool_list_changed().await;
    }
    Ok(change(&call, name, true, changed))
}

async fn disable_toolset(call: ToolCall, input: ToolsetInput) -> Result<ToolsetChange, ToolError> {
    let name = known(&call, &input.name)?;
    if call.server().registry().discovery_toolset() == Some(name) {
        return Err(ToolError::invalid("name", codes::RESERVED).with_message(
            "This toolset holds list_toolsets and enable_toolset and cannot be disabled. Disable another one.",
        ));
    }
    let changed = call.session().disable(name);
    if changed {
        call.notify_tool_list_changed().await;
    }
    Ok(change(&call, name, false, changed))
}

/// The registry's name of the toolset `name`, or an `invalid` error that lists the toolsets.
fn known(call: &ToolCall, name: &str) -> Result<&'static str, ToolError> {
    let registry = call.server().registry();
    match registry.find_toolset(name) {
        Some(toolset) => Ok(toolset.name),
        None => {
            let known = registry.unknown_toolset(name).known.join(", ");
            Err(ToolError::invalid("name", codes::UNKNOWN).with_message(format!(
                "Unknown toolset. The toolsets are: {known}. list_toolsets describes them."
            )))
        }
    }
}

/// The result for the toolset `name`.
fn change(call: &ToolCall, name: &'static str, enabled: bool, changed: bool) -> ToolsetChange {
    let tools = call
        .server()
        .available_tools(call.actor(), call.session())
        .filter(|tool| tool.spec().toolset == name)
        .map(|tool| tool.spec().name.to_owned())
        .collect();
    ToolsetChange {
        name: name.to_owned(),
        enabled,
        changed,
        tools,
    }
}
