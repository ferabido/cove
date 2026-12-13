//! Settings of an instance (E01.6).
//!
//! Layers, later ones win: built-in defaults, an optional `config.toml`, environment variables `COVE_*`,
//! command line flags. Nothing is required: the defaults start a server on `0.0.0.0:3000` with `./data`.
//!
//! The types below are the contract the other modules build on. Loading, the source of every value,
//! `rgit-cove config show` and the generated `docs/config.md` are added by E01.6.

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Every setting of an instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Public URL of the instance, used in links and clone URLs. Derived from the listen address when
    /// not set.
    pub base_url: Option<String>,
    /// Directory that holds everything the instance owns (database, repositories, keys, caches).
    pub data_dir: PathBuf,
    /// Logging.
    pub log: LogSettings,
    /// The HTTP server.
    pub http: HttpSettings,
    /// Interfaces switched on.
    pub interfaces: InterfaceSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: None,
            data_dir: PathBuf::from("./data"),
            log: LogSettings::default(),
            http: HttpSettings::default(),
            interfaces: InterfaceSettings::default(),
        }
    }
}

/// Logging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogSettings {
    /// Output format.
    pub format: LogFormat,
    /// Filter in the syntax of `tracing_subscriber::EnvFilter`, for example `info` or
    /// `info,cove_store=debug`.
    pub level: String,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            format: LogFormat::Text,
            level: "info".to_owned(),
        }
    }
}

/// Output format of the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Human-readable lines.
    #[default]
    Text,
    /// One JSON object per line.
    Json,
}

/// The HTTP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpSettings {
    /// Address and port to listen on.
    pub listen: SocketAddr,
    /// Longest time a request may take, in seconds, before it is answered with 503. Streaming git
    /// transfers set their own limits.
    pub request_timeout_secs: u64,
    /// Longest time, in seconds, a shutdown waits for requests in flight before it closes them.
    pub shutdown_grace_secs: u64,
}

impl Default for HttpSettings {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 3000)),
            request_timeout_secs: 60,
            shutdown_grace_secs: 30,
        }
    }
}

/// Interfaces switched on. Each one is also off when its milestone has not yet added it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InterfaceSettings {
    /// The MCP server at `/mcp`.
    pub mcp: bool,
    /// The web UI.
    pub web: bool,
    /// The REST API at `/api/v1`.
    pub api: bool,
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        Self {
            mcp: true,
            web: true,
            api: true,
        }
    }
}
