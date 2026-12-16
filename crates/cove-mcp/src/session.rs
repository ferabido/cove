//! The state of one MCP session (an `initialize` and the requests after it on the same `Mcp-Session-Id`,
//! or one stdio connection) and the filters that decide which tools exist for a request.
//!
//! The tool list a request sees is the registry minus every tool a [`ToolFilter`] refuses. The server
//! always applies [`ToolsetFilter`] (the session's enabled toolsets) and [`ScopeFilter`](crate::ScopeFilter)
//! (the token's scopes and read-only flag, anonymous connections); more filters are added with
//! [`McpBuilder::filter`](crate::McpBuilder::filter).

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock, RwLock};

use cove_core::Actor;

use crate::registry::{Registry, ToolSpec};

/// The level of a log message sent to the client (`notifications/message`), lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    /// Detail for debugging.
    Debug,
    /// Progress worth noting.
    Info,
    /// Normal but significant.
    Notice,
    /// Something unexpected that the call recovered from.
    Warning,
    /// A failure.
    Error,
}

/// Who the client of a session is, from its `initialize` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientIdent {
    /// The client's name (`claude-code`, `mcp-inspector`).
    pub name: String,
    /// Its version.
    pub version: String,
    /// Whether it accepts elicitation requests (for confirmations of destructive tools).
    pub elicitation: bool,
}

/// The state of one session.
#[derive(Debug)]
pub struct Session {
    toolsets: RwLock<BTreeSet<&'static str>>,
    log_level: Mutex<LogLevel>,
    client: OnceLock<ClientIdent>,
    subscriptions: crate::feed_resources::Subscriptions,
}

impl Session {
    /// A new session with the toolsets the instance setting names (`configured`) enabled.
    pub(crate) fn new(registry: &Registry, configured: &[String]) -> Session {
        Session {
            toolsets: RwLock::new(registry.default_toolsets(configured)),
            log_level: Mutex::new(LogLevel::Warning),
            client: OnceLock::new(),
            subscriptions: crate::feed_resources::Subscriptions::default(),
        }
    }

    /// The names of the toolsets enabled now.
    pub fn enabled_toolsets(&self) -> BTreeSet<&'static str> {
        self.toolsets.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the toolset `name` is enabled.
    pub fn is_enabled(&self, name: &str) -> bool {
        self.toolsets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(name)
    }

    /// Enables a toolset of the registry; returns whether it was off before. The caller tells the client
    /// with [`ToolCall::notify_tool_list_changed`](crate::ToolCall::notify_tool_list_changed).
    pub fn enable(&self, toolset: &'static str) -> bool {
        self.toolsets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(toolset)
    }

    /// Replaces the enabled toolsets, for a connection that chose its own
    /// ([`Registry::select_toolsets`]: `?toolsets=` or `X-MCP-Toolsets` over HTTP, a flag for stdio).
    pub fn select(&self, toolsets: BTreeSet<&'static str>) {
        *self.toolsets.write().unwrap_or_else(|e| e.into_inner()) = toolsets;
    }

    /// Disables a toolset; returns whether it was on before.
    pub fn disable(&self, toolset: &str) -> bool {
        self.toolsets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(toolset)
    }

    /// The lowest level of log messages the client wants (`logging/setLevel`); `Warning` until it asks.
    pub fn log_level(&self) -> LogLevel {
        *self.log_level.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_log_level(&self, level: LogLevel) {
        *self.log_level.lock().unwrap_or_else(|e| e.into_inner()) = level;
    }

    /// The resources the client subscribed to.
    pub(crate) fn subscriptions(&self) -> &crate::feed_resources::Subscriptions {
        &self.subscriptions
    }

    /// The client, once it has sent `initialize`.
    pub fn client(&self) -> Option<&ClientIdent> {
        self.client.get()
    }

    pub(crate) fn set_client(&self, client: ClientIdent) {
        let _ = self.client.set(client);
    }
}

/// What a [`ToolFilter`] decides on: the actor of the request and its session.
#[derive(Debug, Clone, Copy)]
pub struct RequestScope<'a> {
    /// Who calls.
    pub actor: &'a Actor,
    /// The session.
    pub session: &'a Session,
    /// The registry of the server.
    pub registry: &'a Registry,
}

/// Decides whether a tool exists for a request. A tool a filter refuses is missing from `tools/list` and
/// unknown to `tools/call`. Filters only narrow what a connection sees; the services still decide
/// every call.
pub trait ToolFilter: Send + Sync + 'static {
    /// Whether `tool` exists for this request.
    fn admits(&self, request: &RequestScope<'_>, tool: &ToolSpec) -> bool;
}

/// Admits the tools of the toolsets enabled in the session.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolsetFilter;

impl ToolFilter for ToolsetFilter {
    fn admits(&self, request: &RequestScope<'_>, tool: &ToolSpec) -> bool {
        request.session.is_enabled(tool.toolset)
    }
}
