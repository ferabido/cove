//! The built-in tools, by toolset. Each toolset module has a `register` function that adds its tools to
//! a [`Registry`]; [`registry`] is the registry the server serves.

pub mod admin;
pub mod instance;
pub mod repositories;
mod shared;
pub mod tokens;
pub mod users;

use crate::registry::{Registry, Toolset};

/// `instance`: who am I, what is this server, which toolsets exist (E03.5, E03.7).
pub const INSTANCE: Toolset = Toolset {
    name: "instance",
    title: "Instance",
    description: "The instance and this connection: who you are, what the server offers, which toolsets exist and how to enable them.",
    default: true,
};

/// `users`: user accounts (and later tokens and SSH keys).
pub const USERS: Toolset = Toolset {
    name: "users",
    title: "Users",
    description: "User accounts: list and look up users; administrators create, change and disable them.",
    default: true,
};

/// `repositories`: repositories as a whole (E03.7).
pub const REPOSITORIES: Toolset = Toolset {
    name: "repositories",
    title: "Repositories",
    description: "Repositories: list, look up, create, change and delete them.",
    default: true,
};

/// `admin`: tools for administrators of the instance; not enabled by default (E03.9).
pub const ADMIN: Toolset = Toolset {
    name: "admin",
    title: "Administration",
    description: "Administration of the instance, for administrators: the audit trail of tool calls.",
    default: false,
};

/// The toolsets and tools of the server.
pub fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .toolset(INSTANCE)
        .toolset(USERS)
        .toolset(REPOSITORIES)
        .toolset(ADMIN);
    instance::register(&mut registry);
    users::register(&mut registry);
    tokens::register(&mut registry);
    repositories::register(&mut registry);
    admin::register(&mut registry);
    registry
}
