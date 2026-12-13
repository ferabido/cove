//! The `rgit-cove` command.

use std::io::Write;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use rgit_cove::config::{Flags, LoadInput, Settings};

#[derive(Debug, Parser)]
#[command(name = "rgit-cove", version = rgit_cove::VERSION, about = "A software forge on the rgit library")]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,
    #[command(subcommand)]
    command: Option<Command>,
}

/// Flags that override settings; valid before or after the subcommand.
#[derive(Debug, Args)]
struct GlobalArgs {
    /// Config file (default: ./config.toml if it exists).
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Data directory.
    #[arg(long, global = true, value_name = "PATH")]
    data_dir: Option<String>,
    /// Address and port to listen on.
    #[arg(long, global = true, value_name = "ADDR")]
    listen: Option<String>,
    /// Public URL of the instance.
    #[arg(long, global = true, value_name = "URL")]
    base_url: Option<String>,
    /// Log format: text or json.
    #[arg(long, global = true, value_name = "FORMAT")]
    log_format: Option<String>,
    /// Log filter, for example info or info,cove_store=debug.
    #[arg(long, global = true, value_name = "FILTER")]
    log_level: Option<String>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the server (the default when no command is given).
    Serve,
    /// Inspect the configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print the effective settings and the source of every value.
    Show,
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let g = cli.global;
    let input = LoadInput {
        config_file: g.config,
        env: std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .filter(|(k, _)| k.starts_with("COVE_"))
            .collect(),
        flags: Flags {
            data_dir: g.data_dir,
            listen: g.listen,
            base_url: g.base_url,
            log_format: g.log_format,
            log_level: g.log_level,
        },
        ..LoadInput::default()
    };
    let loaded = match Settings::load(&input) {
        Ok(l) => l,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: {e}");
            return std::process::ExitCode::from(2);
        }
    };
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => std::process::ExitCode::SUCCESS,
        Command::Config {
            command: ConfigCommand::Show,
        } => {
            let _ = write!(std::io::stdout(), "{}", loaded.show());
            std::process::ExitCode::SUCCESS
        }
    }
}
