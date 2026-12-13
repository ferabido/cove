//! The built-in tools, by toolset. Each toolset module has a `register` function that adds its tools to
//! a [`Registry`]; [`registry`] is the registry the server serves.

pub mod admin;
pub mod discovery;
pub mod instance;
pub mod repositories;
mod shared;
pub mod tokens;
pub mod users;

use crate::registry::{Registry, Toolset};

/// `instance`: who am I, what is this server, which toolsets exist (E03.5, E03.7). The only toolset a
/// new session starts with: it holds the discovery tools, and the default tool list must stay within
/// [`DEFAULT_TOOL_LIST_TOKENS`] (the next smallest, `repositories`, would double it).
pub const INSTANCE: Toolset = Toolset {
    name: "instance",
    title: "Instance",
    description: "The instance and this connection: who you are, what the server offers, which toolsets exist and how to enable them.",
    default: true,
};

/// `users`: user accounts and access tokens (later SSH keys).
pub const USERS: Toolset = Toolset {
    name: "users",
    title: "Users",
    description: "User accounts and access tokens: look up users; create, list and revoke tokens; administrators create, change and disable users.",
    default: false,
};

/// `repositories`: repositories as a whole (E03.7).
pub const REPOSITORIES: Toolset = Toolset {
    name: "repositories",
    title: "Repositories",
    description: "Repositories: list, look up, create, change and delete them.",
    default: false,
};

/// `admin`: tools for administrators of the instance; not enabled by default (E03.9).
pub const ADMIN: Toolset = Toolset {
    name: "admin",
    title: "Administration",
    description: "Administration of the instance, for administrators: the audit trail of tool calls.",
    default: false,
};

/// The budget of the default tool list, in estimated tokens (docs/concept/02-architecture.md): what
/// `tools/list` of a new session without a toolset choice costs a client with every scope. A test
/// measures it ([`estimated_tokens`]); a new tool in a default toolset that breaks it belongs in another
/// toolset.
pub const DEFAULT_TOOL_LIST_TOKENS: usize = 3_000;

/// The bytes of serialized JSON per token in [`estimated_tokens`], the ratio the output budgets use too
/// (`Budget::DEFAULT`: 24 KiB, about 6,000 tokens).
pub const BYTES_PER_TOKEN: usize = 4;

/// The estimated tokens of `bytes` of serialized JSON (a tool list).
pub fn estimated_tokens(bytes: usize) -> usize {
    bytes.div_ceil(BYTES_PER_TOKEN)
}

/// The toolsets and tools of the server.
pub fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .toolset(INSTANCE)
        .toolset(USERS)
        .toolset(REPOSITORIES)
        .toolset(ADMIN);
    instance::register(&mut registry);
    discovery::register(&mut registry);
    users::register(&mut registry);
    tokens::register(&mut registry);
    repositories::register(&mut registry);
    admin::register(&mut registry);
    registry
}
