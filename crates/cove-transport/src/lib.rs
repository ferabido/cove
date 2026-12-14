//! Git transport interfaces: smart HTTP and the built-in SSH server. An interface crate: it translates
//! requests into calls of `cove-core` and holds no rules (ADR 0003). Filled from M03.

pub mod auth;
