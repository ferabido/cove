//! The `rgit-cove` command.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use cove_core::Actor;
use cove_core::users;
use rgit_cove::admin::AdminArgs;
use rgit_cove::config::{Flags, LoadInput, Settings};
use rgit_cove::{Instance, StartError, http, logging};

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
    /// Administer users and access tokens, on a stopped instance or through the control socket of a
    /// running one.
    Admin(AdminArgs),
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print the effective settings and the source of every value.
    Show,
}

fn main() -> ExitCode {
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
            return ExitCode::from(2);
        }
    };
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(&loaded.settings),
        Command::Config {
            command: ConfigCommand::Show,
        } => {
            let _ = write!(std::io::stdout(), "{}", loaded.show());
            ExitCode::SUCCESS
        }
        Command::Admin(args) => rgit_cove::admin::main(&loaded, args),
    }
}

/// `rgit-cove serve`: start the instance, print the banner, run until SIGINT or SIGTERM, stop gracefully.
fn serve(settings: &Settings) -> ExitCode {
    if let Err(e) = logging::init(&settings.log) {
        print_error(&StartError::from(e));
        return ExitCode::from(2);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(source) => {
            print_error(&StartError::Io {
                what: "cannot start the async runtime",
                source,
            });
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        let instance = match Instance::start(settings).await {
            Ok(instance) => instance,
            Err(e) => {
                print_error(&e);
                return ExitCode::FAILURE;
            }
        };
        // Installed before the banner: whoever reads the banner may send SIGTERM right away.
        let signal = http::shutdown_signal();
        let admin_exists = users::admin_exists(instance.ctx(), &Actor::System)
            .await
            .unwrap_or(true);
        print_banner(settings, &instance, admin_exists);
        signal.await;
        match instance.shutdown().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "error: shutdown failed: {e}");
                ExitCode::FAILURE
            }
        }
    })
}

/// The start banner of docs/concept/07-setup-and-operations.md, limited to the interfaces that exist.
fn print_banner(settings: &Settings, instance: &Instance, admin_exists: bool) {
    let mut text = format!("rgit-cove {}\n", rgit_cove::VERSION);
    let created = if instance.data_dir().created() {
        " (created)"
    } else {
        ""
    };
    text.push_str(&format!("  data      {}{created}\n", settings.data_dir.display()));
    let report = instance.store().migration_report();
    if let Some(backup) = &report.backup {
        text.push_str(&format!(
            "  database  migrated to schema version {} (copy before: {})\n",
            report.schema_version,
            backup.display()
        ));
    }
    text.push_str(&format!("  http      {}\n", instance.http_url()));
    if !admin_exists {
        text.push_str(&format!(
            "  no administrator yet - create one:  {}\n",
            rgit_cove::bootstrap::admin_hint(settings)
        ));
    }
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Prints `error: <message>: <cause>: ...` with the whole source chain.
fn print_error(error: &dyn std::error::Error) {
    let mut text = format!("error: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    let _ = writeln!(std::io::stderr(), "{text}");
}
