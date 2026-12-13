//! The command line of `rgit-cove`: the subcommands and the flags that override settings. The binary
//! parses it; tests parse it too (the client snippets of docs/mcp/clients.md must be accepted by it).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::admin::AdminArgs;
use crate::config::{Flags, LoadInput};
use crate::mcp::McpArgs;

/// `rgit-cove`: the whole command line.
#[derive(Debug, Parser)]
#[command(name = "rgit-cove", version = crate::VERSION, about = "A software forge on the rgit library")]
pub struct Cli {
    /// Flags that override settings.
    #[command(flatten)]
    pub global: GlobalArgs,
    /// What to do; `serve` when absent.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Flags that override settings; valid before or after the subcommand.
#[derive(Debug, Args)]
pub struct GlobalArgs {
    /// Config file (default: ./config.toml if it exists).
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Data directory.
    #[arg(long, global = true, value_name = "PATH")]
    pub data_dir: Option<String>,
    /// Address and port to listen on.
    #[arg(long, global = true, value_name = "ADDR")]
    pub listen: Option<String>,
    /// Public URL of the instance.
    #[arg(long, global = true, value_name = "URL")]
    pub base_url: Option<String>,
    /// Log format: text or json.
    #[arg(long, global = true, value_name = "FORMAT")]
    pub log_format: Option<String>,
    /// Log filter, for example info or info,cove_store=debug.
    #[arg(long, global = true, value_name = "FILTER")]
    pub log_level: Option<String>,
}

/// The subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the server (the default when no command is given).
    Serve,
    /// Inspect the configuration.
    Config {
        /// What to show.
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Administer users and access tokens, on a stopped instance or through the control socket of a
    /// running one.
    Admin(AdminArgs),
    /// Speak MCP on standard input and output: a bridge to an instance's MCP endpoint (--url), or an
    /// administrator session of the instance on this machine (--local).
    Mcp(McpArgs),
}

/// `rgit-cove config ...`
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the effective settings and the source of every value.
    Show,
}

impl GlobalArgs {
    /// The input of the settings loader: these flags, the config file and the `COVE_*` variables of
    /// `env`.
    pub fn load_input(self, env: impl IntoIterator<Item = (String, String)>) -> LoadInput {
        LoadInput {
            config_file: self.config,
            env: env.into_iter().filter(|(k, _)| k.starts_with("COVE_")).collect(),
            flags: Flags {
                data_dir: self.data_dir,
                listen: self.listen,
                base_url: self.base_url,
                log_format: self.log_format,
                log_level: self.log_level,
            },
            ..LoadInput::default()
        }
    }
}
