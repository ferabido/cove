//! The ferabido-cove server as a library: configuration, data directory, HTTP server core and the wiring that
//! starts an instance. The binary `ferabido-cove` and the test harness (`cove-test`) both use it.

pub mod admin;
pub mod app;
pub mod bootstrap;
pub mod cli;
pub mod client_metadata;
pub mod config;
pub mod control;
pub mod database;
pub mod datadir;
pub mod directory_client;
pub mod external_http;
pub mod external_ssh;
pub mod headers;
pub mod http;
pub mod jobs;
pub mod limits;
pub mod logging;
pub mod mail;
pub mod maintenance;
pub mod mcp;
pub mod observe;
pub mod proxy;
pub mod reverse_proxy;
pub mod service;
pub mod ssh_client;
pub mod storage_migrate;
pub mod tls;
pub mod webhook_sender;

pub use app::{EventObserver, Instance, StartError, StartOptions};

/// The version line of `ferabido-cove --version`: package version, commit of this repository, ferabido revision.
pub const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (commit ",
    env!("COVE_BUILD_GIT_COMMIT"),
    ", ferabido ",
    env!("COVE_BUILD_FERABIDO_REVISION"),
    ")"
);
