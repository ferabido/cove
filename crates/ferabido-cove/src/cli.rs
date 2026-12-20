//! The command line of `ferabido-cove`: the subcommands and the flags that override settings. The binary
//! parses it; tests parse it too (the client snippets of docs/mcp/clients.md must be accepted by it).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::admin::AdminArgs;
use crate::config::{Flags, LoadInput};
use crate::mcp::McpArgs;

/// `ferabido-cove`: the whole command line.
#[derive(Debug, Parser)]
#[command(name = "ferabido-cove", version = crate::VERSION, about = "A software forge on the ferabido library")]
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
    /// Write a consistent backup of the instance to FILE (`.tar.gz`), also while it runs.
    Backup {
        /// The archive to write; it must not exist.
        file: PathBuf,
    },
    /// Rebuild a data directory from a backup. Into a new or empty directory only; the instance must not
    /// run. Run `ferabido-cove doctor` afterwards.
    Restore {
        /// The archive written by `ferabido-cove backup`.
        file: PathBuf,
    },
    /// Compare the database with the disk, check permissions and configuration; with `--repair` repair
    /// simple findings. Exit code 1 when problems remain.
    Doctor {
        /// Repair what is safe to repair (orphan directories, file permissions).
        #[arg(long)]
        repair: bool,
    },
    /// Run repository maintenance (garbage collection, commit-graph, sizes) over all repositories or one.
    Maintain {
        /// `gc`, `commit-graph` or `sizes`.
        #[arg(long, default_value = "gc")]
        task: String,
        /// Only this repository, `owner/name`.
        repository: Option<String>,
    },
    /// Move the instance's data between the SQLite database and a PostgreSQL database (built with the
    /// `postgres` feature; the instance must be stopped).
    #[cfg(all(feature = "postgres", not(feature = "pg-store")))]
    Database {
        /// What to do.
        #[command(subcommand)]
        command: DatabaseCommand,
    },
    /// The object store: move the data between the local directory and an S3 bucket.
    Storage {
        /// What to do.
        #[command(subcommand)]
        command: StorageCommand,
    },
    /// Install the instance as a service.
    Service {
        /// What to do.
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// For the host's OpenSSH: print the `authorized_keys` line of a key (sshd `AuthorizedKeysCommand
    /// ferabido-cove authorized-keys %u %t %k`); a client of the running server, run as its operating system
    /// user.
    AuthorizedKeys(crate::external_ssh::AuthorizedKeysArgs),
    /// For the host's OpenSSH: the forced command of a key; relays git over SSH to the running server
    /// (reads `SSH_ORIGINAL_COMMAND`).
    Serv(crate::external_ssh::ServArgs),
    /// Ask a running instance whether it is healthy (for a container health check): exit code 0 when
    /// `/healthz` answers.
    Healthcheck {
        /// The address to ask; default: the configured listen address on this machine.
        #[arg(long)]
        url: Option<String>,
    },
}

/// `ferabido-cove database ...`
#[cfg(all(feature = "postgres", not(feature = "pg-store")))]
#[derive(Debug, Subcommand)]
pub enum DatabaseCommand {
    /// Apply the schema to an empty PostgreSQL database and copy all data of this instance into it.
    CopyToPostgres {
        /// `postgres://user:password@host/database` (prefer the environment variable
        /// `FERABIDO_COVE_DATABASE_URL`, so the password is not in the process list).
        #[arg(long, env = "FERABIDO_COVE_DATABASE_URL")]
        url: String,
        /// The PostgreSQL schema to use (default: the database's `public`).
        #[arg(long)]
        schema: Option<String>,
    },
    /// Copy a PostgreSQL database back into a NEW SQLite database of this data directory (refused when the
    /// directory already has a database).
    CopyToSqlite {
        /// As for `copy-to-postgres`.
        #[arg(long, env = "FERABIDO_COVE_DATABASE_URL")]
        url: String,
        /// As for `copy-to-postgres`.
        #[arg(long)]
        schema: Option<String>,
    },
    /// Compare the SQLite database and the PostgreSQL database table by table (row counts and digests).
    /// Exit code 1 when they differ.
    Verify {
        /// As for `copy-to-postgres`.
        #[arg(long, env = "FERABIDO_COVE_DATABASE_URL")]
        url: String,
        /// As for `copy-to-postgres`.
        #[arg(long)]
        schema: Option<String>,
    },
}

/// `ferabido-cove storage ...`
#[derive(Debug, Subcommand)]
pub enum StorageCommand {
    /// Copy every object from one back end to the other (`local` or `s3`, the S3 settings are the
    /// `storage.s3_*` ones), verifying each against its SHA-256. Repeatable: objects already there are
    /// skipped. Switch `storage.backend` afterwards and run it once more for what was written meanwhile.
    Migrate {
        /// The back end to read: `local` or `s3`.
        #[arg(long)]
        from: String,
        /// The back end to write: `local` or `s3`.
        #[arg(long)]
        to: String,
        /// Count what would be copied; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Delete each object from the source once it is in the destination.
        #[arg(long)]
        delete_source: bool,
    },
}

/// `ferabido-cove service ...`
#[derive(Debug, Subcommand)]
pub enum ServiceCommand {
    /// Write a hardened systemd unit (and a timer for daily backups), or print it.
    Install(crate::service::InstallArgs),
}

/// `ferabido-cove config ...`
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
