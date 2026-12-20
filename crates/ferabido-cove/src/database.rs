//! `ferabido-cove database ...` (feature `postgres`): the copy tool between SQLite and PostgreSQL.

#![cfg(all(feature = "postgres", not(feature = "pg-store")))]

use std::io::Write;
use std::process::ExitCode;

use cove_store::pg;
use cove_store::{Store, StoreOptions};

use crate::cli::DatabaseCommand;
use crate::config::Loaded;
use crate::datadir::DataDir;

fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

async fn pool(url: &str, schema: Option<&str>) -> Result<pg::PgPool, String> {
    match schema {
        Some(schema) => pg::connect_in_schema(url, schema, 4).await,
        None => pg::connect(url, 4).await,
    }
    .map_err(|e| e.to_string())
}

async fn run(loaded: &Loaded, command: DatabaseCommand) -> Result<bool, String> {
    let settings = &loaded.settings;
    let describe = |report: &pg::copy::CopyReport| {
        let _ = writeln!(
            std::io::stdout(),
            "copied {} rows in {} tables{}",
            report.rows(),
            report.tables.len(),
            if report.skipped.is_empty() {
                String::new()
            } else {
                format!(" (not copied, SQLite-only: {})", report.skipped.join(", "))
            }
        );
    };
    match command {
        DatabaseCommand::CopyToPostgres { url, schema } => {
            // The data directory lock: the instance must not run.
            let data_dir = DataDir::open(&settings.data_dir).map_err(|e| e.to_string())?;
            let store = Store::open(StoreOptions::new(data_dir.db_path(), data_dir.backups_dir()))
                .await
                .map_err(|e| e.to_string())?;
            let pg = pool(&url, schema.as_deref()).await?;
            let report = pg::copy::copy_to_postgres(&store, &pg, say)
                .await
                .map_err(|e| e.to_string())?;
            describe(&report);
            let differences = pg::copy::verify(&store, &pg).await.map_err(|e| e.to_string())?;
            for d in &differences {
                say(&format!(
                    "DIFFERS: {} ({} vs {} rows)",
                    d.table, d.sqlite_rows, d.postgres_rows
                ));
            }
            Ok(differences.is_empty())
        }
        DatabaseCommand::CopyToSqlite { url, schema } => {
            let data_dir = DataDir::open(&settings.data_dir).map_err(|e| e.to_string())?;
            if data_dir.db_path().exists() {
                return Err(format!(
                    "{} exists already; copy into a new data directory (--data-dir)",
                    data_dir.db_path().display()
                ));
            }
            let store = Store::open(StoreOptions::new(data_dir.db_path(), data_dir.backups_dir()))
                .await
                .map_err(|e| e.to_string())?;
            let pg = pool(&url, schema.as_deref()).await?;
            let report = pg::copy::copy_to_sqlite(&pg, &store, say)
                .await
                .map_err(|e| e.to_string())?;
            describe(&report);
            let differences = pg::copy::verify(&store, &pg).await.map_err(|e| e.to_string())?;
            for d in &differences {
                say(&format!(
                    "DIFFERS: {} ({} vs {} rows)",
                    d.table, d.sqlite_rows, d.postgres_rows
                ));
            }
            Ok(differences.is_empty())
        }
        DatabaseCommand::Verify { url, schema } => {
            let data_dir = DataDir::open(&settings.data_dir).map_err(|e| e.to_string())?;
            let store = Store::open(StoreOptions::new(data_dir.db_path(), data_dir.backups_dir()))
                .await
                .map_err(|e| e.to_string())?;
            let pg = pool(&url, schema.as_deref()).await?;
            let differences = pg::copy::verify(&store, &pg).await.map_err(|e| e.to_string())?;
            for d in &differences {
                let _ = writeln!(
                    std::io::stdout(),
                    "DIFFERS: {} ({} rows in SQLite, {} in PostgreSQL)",
                    d.table,
                    d.sqlite_rows,
                    d.postgres_rows
                );
            }
            if differences.is_empty() {
                let _ = writeln!(std::io::stdout(), "identical");
            }
            Ok(differences.is_empty())
        }
    }
}

/// Runs a `database` command.
pub fn main(loaded: &Loaded, command: DatabaseCommand) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(loaded, command)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// The PostgreSQL relay as the relay of the services' context (`Ctx::builder(..).invalidation_relay(..)`).
/// Built for the day the services run on PostgreSQL; docs/dev/multi-process.md.
pub struct PgInvalidationRelay(pub pg::relay::PgRelay);

impl cove_core::invalidation::InvalidationRelay for PgInvalidationRelay {
    fn publish<'a>(&'a self, kind: &'a str) -> cove_core::invalidation::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.0.publish(kind).await.map_err(|e| e.to_string()) })
    }

    fn subscribe(&self) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        self.0.subscribe()
    }
}
