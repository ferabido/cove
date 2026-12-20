//! The `ferabido-cove` command.

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use cove_core::Actor;
use cove_core::users;
use ferabido_cove::admin::{AdminArgs, AdminCommand};
use ferabido_cove::cli::{Cli, Command, ConfigCommand, ServiceCommand, StorageCommand};
use ferabido_cove::config::Settings;
use ferabido_cove::{Instance, StartError, http, logging};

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
        Command::Admin(args) => ferabido_cove::admin::main(&loaded, args),
        Command::Mcp(args) => ferabido_cove::mcp::main(&loaded, args),
        Command::Backup { file } => admin(&loaded, AdminCommand::Backup { file }),
        Command::Doctor { repair } => admin(&loaded, AdminCommand::Doctor { repair }),
        Command::Maintain { task, repository } => admin(&loaded, AdminCommand::Maintain { task, repository }),
        Command::Restore { file } => restore(&loaded, &file),
        #[cfg(all(feature = "postgres", not(feature = "pg-store")))]
        Command::Database { command } => ferabido_cove::database::main(&loaded, command),
        Command::Storage {
            command:
                StorageCommand::Migrate {
                    from,
                    to,
                    dry_run,
                    delete_source,
                },
        } => storage_migrate(&loaded, &from, &to, dry_run, delete_source),
        Command::Service {
            command: ServiceCommand::Install(args),
        } => match ferabido_cove::service::install(&args, &loaded.settings.data_dir) {
            Ok(text) => {
                let _ = write!(std::io::stdout(), "{text}");
                ExitCode::SUCCESS
            }
            Err(message) => {
                let _ = writeln!(std::io::stderr(), "error: {message}");
                ExitCode::FAILURE
            }
        },
        Command::AuthorizedKeys(args) => ferabido_cove::external_ssh::authorized_keys_main(&loaded, &args),
        Command::Serv(args) => ferabido_cove::external_ssh::serv_main(&loaded, &args),
        Command::Healthcheck { url } => healthcheck(&loaded, url),
    }
}

/// An administration command of the same name as a top-level one.
fn admin(loaded: &ferabido_cove::config::Loaded, command: AdminCommand) -> ExitCode {
    ferabido_cove::admin::main(loaded, AdminArgs { json: false, command })
}

/// `ferabido-cove restore FILE`: into the configured data directory, which must be new or empty.
fn restore(loaded: &ferabido_cove::config::Loaded, file: &std::path::Path) -> ExitCode {
    let dest = &loaded.settings.data_dir;
    match cove_core::backup::restore_archive(file, dest) {
        Ok(done) => {
            let _ = write!(
                std::io::stdout(),
                "restored {} files into {} (backup of {}, ferabido-cove {}, schema version {})\nnext: ferabido-cove doctor, then start the server\n",
                done.files,
                dest.display(),
                cove_core::Timestamp::from_unix_millis(done.manifest.created_at_ms),
                done.manifest.program_version,
                done.manifest.schema_version
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            print_error(&error);
            ExitCode::FAILURE
        }
    }
}

/// `ferabido-cove storage migrate`.
fn storage_migrate(
    loaded: &ferabido_cove::config::Loaded,
    from: &str,
    to: &str,
    dry_run: bool,
    delete_source: bool,
) -> ExitCode {
    use ferabido_cove::config::StorageBackend;
    use ferabido_cove::storage_migrate::{MigrateOptions, migrate, store_for};
    let backend = |name: &str| match name {
        "local" => Ok(StorageBackend::Local),
        "s3" => Ok(StorageBackend::S3),
        other => Err(format!("unknown back end `{other}` (local or s3)")),
    };
    let run = || -> Result<_, String> {
        let (from, to) = (backend(from)?, backend(to)?);
        if from == to {
            return Err("--from and --to are the same back end".to_owned());
        }
        let (source, destination) = (
            store_for(&loaded.settings, from)?,
            store_for(&loaded.settings, to)?,
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(migrate(
            source.as_ref(),
            destination.as_ref(),
            MigrateOptions {
                dry_run,
                delete_source,
            },
            |line| {
                let _ = writeln!(std::io::stderr(), "{line}");
            },
        ))
    };
    match run() {
        Ok(report) => {
            let _ = writeln!(
                std::io::stdout(),
                "{}{} objects seen, {} copied ({} bytes), {} already there, {} deleted from the source, {} corrupt",
                if dry_run { "dry run: " } else { "" },
                report.seen,
                report.copied,
                report.bytes,
                report.skipped,
                report.deleted,
                report.corrupt.len()
            );
            for key in &report.corrupt {
                let _ = writeln!(
                    std::io::stderr(),
                    "corrupt object (content does not match its key): {key}"
                );
            }
            if report.corrupt.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// `ferabido-cove healthcheck`: 0 when `/healthz` of the running instance answers `200`.
fn healthcheck(loaded: &ferabido_cove::config::Loaded, url: Option<String>) -> ExitCode {
    let http = &loaded.settings.http;
    let url = url.unwrap_or_else(|| {
        let ip = if http.listen.ip().is_unspecified() {
            "127.0.0.1".to_owned()
        } else if let std::net::IpAddr::V6(v6) = http.listen.ip() {
            format!("[{v6}]")
        } else {
            http.listen.ip().to_string()
        };
        let scheme = if http.tls_enabled() { "https" } else { "http" };
        format!("{scheme}://{ip}:{}/healthz", http.listen.port())
    });
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        // A health check of the machine itself: the certificate need not match `127.0.0.1`.
        let client = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())?;
        let response = client.get(&url).send().await.map_err(|e| e.to_string())?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("{url} answered {}", response.status()))
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "unhealthy: {message}");
            ExitCode::FAILURE
        }
    }
}

/// `ferabido-cove serve`: start the instance, print the banner, run until SIGINT or SIGTERM, stop gracefully.
fn serve(loaded: &ferabido_cove::config::Loaded) -> ExitCode {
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
            ferabido_cove::app::StartOptions {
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
    let mut text = format!("ferabido-cove {}\n", ferabido_cove::VERSION);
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
            ferabido_cove::bootstrap::admin_hint(settings)
        ));
    } else if settings.interfaces.mcp {
        text.push_str(&format!(
            "  connect an MCP client:  {}\n",
            ferabido_cove::mcp::claude_code_hint(&instance.mcp().config().base_url)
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
