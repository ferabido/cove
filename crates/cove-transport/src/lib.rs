//! Git transport interfaces: smart HTTP and the built-in SSH server. An interface crate: it translates
//! requests into calls of `cove-core` and holds no rules (ADR 0003). Filled from M03.
//!
//! - [`auth`]: who is calling, and may they (E06.4).
//! - [`smart_http`]: `GET /{owner}/{repo}[.git]/info/refs` and `POST .../git-upload-pack` (E06.2).

pub mod auth;
pub mod smart_http;
