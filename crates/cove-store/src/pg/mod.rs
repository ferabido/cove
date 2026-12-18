//! PostgreSQL support (M47, E14.15; docs/dev/postgres.md), behind the cargo feature `postgres`.
//!
//! What exists: the dialect layer of the schema ([`dialect`]: the SQLite migrations translated and applied
//! to PostgreSQL by [`migrate`]) and the copy tool between the two databases ([`copy`]). The query layer of
//! the services still runs on SQLite only; see the list of what is open in the document above.

/// The copy tool reads the instance's SQLite database, so it exists in SQLite builds only.
#[cfg(not(feature = "pg-store"))]
pub mod copy;
pub mod dialect;
pub mod relay;

use std::collections::BTreeSet;

use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Row};

pub use dialect::DialectError;

/// What went wrong with PostgreSQL.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PgError {
    /// The database refused or failed.
    #[error("PostgreSQL: {0}")]
    Database(#[from] sqlx::Error),
    /// A SQLite migration could not be translated.
    #[error(transparent)]
    Dialect(#[from] DialectError),
    /// The SQLite side failed.
    #[error(transparent)]
    Store(#[from] crate::StoreError),
    /// The PostgreSQL database holds migrations this binary does not know.
    #[error("the PostgreSQL database has schema version {applied}, newer than this binary knows ({known})")]
    NewerSchema {
        /// The newest applied version.
        applied: i64,
        /// The newest embedded version.
        known: i64,
    },
    /// Anything else, with an explanation.
    #[error("{0}")]
    Other(String),
}

/// Opens a pool on `url` (`postgres://user:password@host/database`).
pub async fn connect(url: &str, max_connections: u32) -> Result<PgPool, PgError> {
    Ok(PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .after_connect(|conn, _| Box::pin(async move { no_parallel_index_builds(conn).await }))
        .connect(url)
        .await?)
}

/// Index builds of the migrations run without parallel workers: those need shared memory that a small
/// `/dev/shm` (a container's 64 MB) does not have when many instances migrate at once.
async fn no_parallel_index_builds(conn: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    sqlx::raw_sql("SET max_parallel_maintenance_workers = 0; SET max_parallel_workers_per_gather = 0")
        .execute(conn)
        .await?;
    Ok(())
}

/// Opens a pool whose connections use the schema `schema` (created when missing) with `public` after it:
/// several instances (or tests) share one database without seeing each other's tables.
pub async fn connect_in_schema(url: &str, schema: &str, max_connections: u32) -> Result<PgPool, PgError> {
    if !schema.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') || schema.is_empty() {
        return Err(PgError::Other(format!("`{schema}` is not a plain schema name")));
    }
    let admin = connect(url, 1).await?;
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE SCHEMA IF NOT EXISTS {schema}")))
        .execute(&admin)
        .await?;
    admin.close().await;
    let search = format!(
        "SET search_path TO {schema}, public; SET max_parallel_maintenance_workers = 0; SET max_parallel_workers_per_gather = 0"
    );
    Ok(PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .after_connect(move |conn, _| {
            let search = search.clone();
            Box::pin(async move {
                sqlx::raw_sql(AssertSqlSafe(search)).execute(conn).await?;
                Ok(())
            })
        })
        .connect(url)
        .await?)
}

/// Applies the migrations that are not applied yet, each translated and in its own transaction; returns
/// the versions applied now. The bookkeeping is the table `_cove_migrations`.
pub async fn migrate(pool: &PgPool) -> Result<Vec<i64>, PgError> {
    // The trigram extension of the code search (migration 117) lives in `public`; creating it is done once
    // here, under a lock, because several instances (tests) may start at the same time.
    {
        let mut conn = pool.acquire().await?;
        sqlx::query("SELECT pg_advisory_lock(7002)")
            .execute(&mut *conn)
            .await?;
        let created = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_trgm SCHEMA public")
            .execute(&mut *conn)
            .await;
        sqlx::query("SELECT pg_advisory_unlock(7002)")
            .execute(&mut *conn)
            .await?;
        created?;
    }
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _cove_migrations (\
         version BIGINT NOT NULL PRIMARY KEY, description TEXT NOT NULL, applied_at BIGINT NOT NULL)",
    )
    .execute(pool)
    .await?;
    let applied: BTreeSet<i64> = sqlx::query_scalar("SELECT version FROM _cove_migrations")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let known: Vec<_> = crate::store::MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .collect();
    let newest = known.iter().map(|m| m.version).max().unwrap_or(0);
    if let Some(&applied_newest) = applied.last()
        && applied_newest > newest
    {
        return Err(PgError::NewerSchema {
            applied: applied_newest,
            known: newest,
        });
    }
    let mut done = Vec::new();
    for migration in known {
        if applied.contains(&migration.version) {
            continue;
        }
        let sql = dialect::translate_migration(migration.version, migration.sql.as_str())?;
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                PgError::Other(format!(
                    "migration {} ({}) failed: {e}",
                    migration.version, migration.description
                ))
            })?;
        sqlx::query("INSERT INTO _cove_migrations (version, description, applied_at) VALUES ($1, $2, $3)")
            .bind(migration.version)
            .bind(migration.description.as_ref())
            .bind(
                i64::try_from(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis()),
                )
                .unwrap_or(0),
            )
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        done.push(migration.version);
    }
    Ok(done)
}

/// The connection pool.
pub use sqlx::PgPool;

/// Runs `sql` (one statement that returns one `BIGINT` in its first row and column) and returns the
/// number: for tests and diagnostics that must not depend on sqlx themselves.
pub async fn scalar(pool: &PgPool, sql: &str) -> Result<i64, PgError> {
    Ok(sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
        .fetch_one(pool)
        .await?)
}

/// Runs statements that return nothing (tests and set-up).
pub async fn execute(pool: &PgPool, sql: &str) -> Result<(), PgError> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).execute(pool).await?;
    Ok(())
}

/// The names of the tables of the current schema (without the bookkeeping table), sorted.
pub async fn tables(pool: &PgPool) -> Result<Vec<String>, PgError> {
    let rows = sqlx::query(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' AND table_name <> '_cove_migrations' \
         ORDER BY table_name",
    )
    .fetch_all(pool)
    .await?;
    rows.iter().map(|r| Ok(r.try_get::<String, _>(0)?)).collect()
}

/// The schema name of the test instance whose database file would be `db_path`: `<prefix><pid>_<hash of the
/// path>`, the prefix from `COVE_TEST_POSTGRES_SCHEMA_PREFIX` (default `cove_test_`). The same data
/// directory (a restart in a test) is the same schema; another directory is another one.
/// `scripts/test-postgres.sh` drops what is left.
pub fn test_schema_name(db_path: &std::path::Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    db_path.hash(&mut hasher);
    // A child process of a test (the command line of the program) names the schema of the test process.
    let owner = std::env::var("COVE_TEST_POSTGRES_OWNER_PID")
        .ok()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or_else(std::process::id);
    format!("{}{}_{:x}", test_schema_prefix(), owner, hasher.finish())
}

fn test_schema_prefix() -> String {
    std::env::var("COVE_TEST_POSTGRES_SCHEMA_PREFIX")
        .ok()
        .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .unwrap_or_else(|| "cove_test_".to_owned())
}

/// Drops the test schemas of processes that are gone (a killed run leaves them). Once per process.
pub async fn drop_dead_test_schemas(url: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let prefix = test_schema_prefix();
    let Ok(pool) = connect(url, 1).await else {
        return;
    };
    let names: Vec<String> =
        sqlx::query_scalar("SELECT nspname::text FROM pg_namespace WHERE nspname LIKE $1")
            .bind(format!("{}%", prefix.replace('_', "\\_")))
            .fetch_all(&pool)
            .await
            .unwrap_or_default();
    for name in names {
        let pid = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.split('_').next()?.parse::<u32>().ok());
        if pid.is_some_and(|pid| !std::path::Path::new(&format!("/proc/{pid}")).exists()) {
            let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS \"{name}\" CASCADE"
            )))
            .execute(&pool)
            .await;
        }
    }
    pool.close().await;
}
