//! The MCP server of ferabido-cove (docs/concept/03-mcp.md): the endpoint `/mcp` with the streamable HTTP
//! transport (E03.2), the stdio transport (E03.6) and the tool framework (E03.3). An interface: it translates between MCP and the
//! services of `cove-core` and holds no rules (ADR 0003).
//!
//! - [`Mcp`] is the server, built once with [`Mcp::builder`]; [`Mcp::router`] mounts `/mcp`,
//!   [`Mcp::serve_stream`] serves one session over a byte stream with the stdio framing (E03.6),
//!   [`Mcp::session`] gives the handler for other transports.
//! - [`Registry`] holds every tool as data ([`ToolSpec`]) with a typed handler; the built-in tools are in
//!   [`tools`]. A handler gets a [`ToolCall`] (services, actor, session, progress, budget) and its typed
//!   input, and returns its typed output or a [`ToolError`].
//! - [`ToolFilter`]s decide per request which tools exist (toolsets, [`ScopeFilter`]); an
//!   [`Authenticator`] resolves the actor of each HTTP request; [`resource_metadata`] is the protected
//!   resource metadata served at [`RESOURCE_METADATA_PATH`] (E03.4).
//! - [`reference`](mod@reference) generates `docs/mcp/tools.md` and the schema snapshots.
//!
//! The protocol revision is pinned in ADR 0008 ([`PROTOCOL_VERSION`]); the rules every tool follows are
//! in docs/mcp/design.md.

mod audit;
mod auth;
mod call;
mod config;
mod error;
pub mod feed_resources;
mod http;
mod output;
mod prompts;
pub mod reference;
mod registry;
mod resources;
mod server;
mod session;
mod stdio;
pub mod tools;

pub use auth::{
    Authenticator, BearerTokens, RESOURCE_METADATA_PATH, Rejection, ScopeFilter, resource_metadata,
    scope_names,
};
pub use call::ToolCall;
pub use config::McpConfig;
pub use error::{ToolError, ToolFieldError, error_codes};
pub use http::{MCP_PATH, TOOLSETS_HEADER};
pub use output::{Listing, ResourceLink, ToolOutput, Truncation, TruncationReason, Untrusted};
pub use registry::{BoxFuture, Budget, Effect, RegisteredTool, Registry, ToolSpec, Toolset, UnknownToolset};
pub use server::{Caller, Mcp, McpBuilder, McpSession, PROTOCOL_VERSION, SERVER_NAME};
pub use session::{ClientIdent, LogLevel, RequestScope, Session, ToolFilter, ToolsetFilter};
pub use stdio::{StreamEnd, StreamError};

/// The `rmcp` crate, for transports and clients built on the same version.
pub use rmcp;
