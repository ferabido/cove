//! The built-in tools, by toolset. Each toolset module has a `register` function that adds its tools to
//! a [`Registry`]; [`registry`] is the registry the server serves.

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

/// The toolsets and tools of the server.
pub fn registry() -> Registry {
    let mut registry = Registry::new();
    registry.toolset(INSTANCE).toolset(USERS).toolset(REPOSITORIES);
    instance::register(&mut registry);
    users::register(&mut registry);
    tokens::register(&mut registry);
    repositories::register(&mut registry);
    registry
}
