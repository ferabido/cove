//! The `rgit-cove` command.

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use cove_core::Actor;
use cove_core::users;
use rgit_cove::cli::{Cli, Command, ConfigCommand};
use rgit_cove::config::Settings;
use rgit_cove::{Instance, StartError, http, logging};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let env = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    let input = cli.global.load_input(env);
    let loaded = match Settings::load(&input) {
        Ok(l) => l,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: {e}");
            return ExitCode::from(2);
        }
    };
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(&loaded),
        Command::Config {
            command: ConfigCommand::Show,
        } => {
            let _ = write!(std::io::stdout(), "{}", loaded.show());
            ExitCode::SUCCESS
        }
        Command::Admin(args) => rgit_cove::admin::main(&loaded, args),
        Command::Mcp(args) => rgit_cove::mcp::main(&loaded, args),
    }
}

/// `rgit-cove serve`: start the instance, print the banner, run until SIGINT or SIGTERM, stop gracefully.
fn serve(loaded: &rgit_cove::config::Loaded) -> ExitCode {
    let settings = &loaded.settings;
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
        let instance = match Instance::start_with(
            settings,
            rgit_cove::app::StartOptions {
                fixed_settings: Some(loaded.fixed_settings()),
                ..Default::default()
            },
        )
        .await
        {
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
    if let Some(addr) = instance.ssh_addr() {
        text.push_str(&format!("  ssh       {addr}\n"));
    }
    if !admin_exists {
        text.push_str(&format!(
            "  no administrator yet - create one:  {}\n",
            rgit_cove::bootstrap::admin_hint(settings)
        ));
    } else if settings.interfaces.mcp {
        text.push_str(&format!(
            "  connect an MCP client:  {}\n",
            rgit_cove::mcp::claude_code_hint(&instance.mcp().config().base_url)
        ));
    }
    if let Some(token) = instance.setup_token() {
        text.push_str(&format!(
            "  setup     open {}/-/setup in a browser, token: {token}\n            (valid until this process ends; or create the administrator on the command line)\n",
            instance.ctx().base_url()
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
