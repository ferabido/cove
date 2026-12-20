//! Opening the database, the writer/reader split, transactions and the counting executors.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use sqlx::migrate::Migrator;
#[cfg(not(feature = "pg-store"))]
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Database, Describe, Either, Execute, Executor, SqlStr, Transaction};

use crate::db::{Conn, Db, Pool};
use crate::error::StoreError;
#[cfg(not(feature = "pg-store"))]
use crate::migrate;
use crate::migrate::MigrationReport;

/// The migrations embedded in the binary, from `crates/cove-store/migrations/`.
pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// How to open the database. The paths come from the data directory (`<data>/ferabido-cove.db` and
/// `<data>/backups/`).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct StoreOptions {
    /// The SQLite database file. Created if missing; its directory must exist.
    pub db_path: PathBuf,
    /// Where the copy of the database before a migration goes. Created when the first copy is made.
    pub backup_dir: PathBuf,
    /// Size of the pool of read-only connections (each is one SQLite connection with its own thread).
    pub readers: u32,
    /// How long SQLite waits for a lock held by another connection before it reports "busy".
    pub busy_timeout: Duration,
    /// How long a caller waits for a free connection (the writer or a reader) before
    /// [`StoreError::PoolTimeout`].
    pub acquire_timeout: Duration,
    /// PostgreSQL builds (feature `pg-store`): the connection URL (`database.url`). Tests take it from
    /// `COVE_TEST_POSTGRES_URL`, see [`StoreOptions::new`].
    #[cfg(feature = "pg-store")]
    pub database_url: Option<String>,
    /// PostgreSQL builds: the schema of the instance inside the database (created when missing); `None`
    /// uses the connection's default.
    #[cfg(feature = "pg-store")]
    pub pg_schema: Option<String>,
    /// Drop the schema when the last clone of the store is dropped (the schemas of tests; PostgreSQL's
    /// statistics keep an entry per table, and a suite of a thousand instances fills a small shared
    /// memory otherwise).
    #[cfg(feature = "pg-store")]
    pub drop_schema_on_drop: bool,
}

impl StoreOptions {
    /// Options with the defaults: 4 readers, 5 s busy timeout, 30 s acquire timeout.
    pub fn new(db_path: impl Into<PathBuf>, backup_dir: impl Into<PathBuf>) -> Self {
        let db_path: PathBuf = db_path.into();
        #[cfg(feature = "pg-store")]
        let db_path_for_name = db_path.clone();
        Self {
            db_path,
            backup_dir: backup_dir.into(),
            readers: 4,
            busy_timeout: Duration::from_secs(5),
            acquire_timeout: Duration::from_secs(30),
            #[cfg(feature = "pg-store")]
            database_url: std::env::var("COVE_TEST_POSTGRES_URL")
                .ok()
                .filter(|u| !u.is_empty()),
            #[cfg(feature = "pg-store")]
            pg_schema: std::env::var("COVE_TEST_POSTGRES_URL")
                .ok()
                .filter(|u| !u.is_empty())
                .map(|_| crate::pg::test_schema_name(&db_path_for_name)),
            #[cfg(feature = "pg-store")]
            // A child process of a test (the program's command line) leaves the schema to the test process.
            drop_schema_on_drop: std::env::var("COVE_TEST_POSTGRES_URL").is_ok_and(|u| !u.is_empty())
                && std::env::var_os("COVE_TEST_POSTGRES_OWNER_PID").is_none(),
        }
    }

    /// Options for the layout of a data directory: `<dir>/ferabido-cove.db` and `<dir>/backups/`.
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref();
        Self::new(dir.join("ferabido-cove.db"), dir.join("backups"))
    }
}

/// The database: one writer connection and a pool of read-only connections on the same SQLite file in
/// WAL mode. Cheap to clone; all clones share the connections.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    writer: Pool,
    readers: Pool,
    total: Arc<AtomicU64>,
    db_path: PathBuf,
    migration: MigrationReport,
    #[cfg(feature = "pg-store")]
    drop_schema: Option<(String, String)>,
}

/// The test schemas in use: how many stores of this process have each open.
#[cfg(feature = "pg-store")]
fn live_schemas() -> &'static std::sync::Mutex<std::collections::HashMap<String, i64>> {
    static LIVE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, i64>>> =
        std::sync::OnceLock::new();
    LIVE.get_or_init(Default::default)
}

#[cfg(feature = "pg-store")]
impl Drop for Inner {
    fn drop(&mut self) {
        let Some((url, schema)) = self.drop_schema.take() else {
            return;
        };
        // A test that opens the same directory again (a restart) keeps its data: the schema is dropped
        // only when no store uses it a few seconds after the last one went.
        live_schemas()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(schema.clone())
            .and_modify(|n| *n -= 1);
        // On a thread of its own with its own runtime: a destructor cannot await, and the runtime of a
        // finished test may be gone already. Not joined: the transaction that keeps the drop waiting may
        // end only when the thread that dropped the store goes on.
        let _ = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            {
                let mut live = live_schemas().lock().unwrap_or_else(|e| e.into_inner());
                if live.get(&schema).copied().unwrap_or(0) > 0 {
                    return;
                }
                live.remove(&schema);
            }
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                return;
            };
            // One drop at a time: dropping a schema of 200 tables takes as many locks, and a suite that
            // drops many at once would exhaust the lock table of the server.
            static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            runtime.block_on(async {
                if let Ok(pool) = crate::pg::connect(&url, 1).await {
                    // A transaction of the test that is still open would block the drop: give up after a while.
                    let _ = crate::pg::execute(&pool, "SET lock_timeout = '20s'").await;
                    let _ =
                        crate::pg::execute(&pool, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE")).await;
                    pool.close().await;
                }
            });
        });
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("db_path", &self.inner.db_path)
            .field("schema_version", &self.inner.migration.schema_version)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (or creates) the database and applies the embedded migrations, after copying an existing
    /// database into the backup directory. A database with migrations newer than this binary is refused
    /// with [`StoreError::NewerSchema`].
    pub async fn open(options: StoreOptions) -> Result<Store, StoreError> {
        Self::open_with(options, &MIGRATOR).await
    }

    /// [`Store::open`] with another set of migrations (tests of the migration machinery).
    #[cfg(not(feature = "pg-store"))]
    pub(crate) async fn open_with(options: StoreOptions, migrator: &Migrator) -> Result<Store, StoreError> {
        let db_path = options.db_path.clone();
        let open_error = |source| StoreError::Open {
            path: db_path.clone(),
            source,
        };

        // A first start builds the file in a scratch file and renames it (see `migrate::create_fresh`).
        let created = migrate::create_fresh(&db_path, migrator).await?;

        let writer_options = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(options.busy_timeout);
        // Exactly one connection, kept open for the life of the store: writes are serialized in the
        // process (waiting for the connection instead of hitting SQLITE_BUSY), and the WAL files stay in
        // place for the read-only connections.
        let writer = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .test_before_acquire(false)
            .acquire_timeout(options.acquire_timeout)
            .connect_with(writer_options)
            .await
            .map_err(open_error)?;

        let migration = match migrate::run(&writer, migrator, &options.backup_dir).await {
            Ok(mut report) => {
                if !created.is_empty() {
                    report.applied = created;
                }
                report
            }
            Err(error) => {
                writer.close().await;
                return Err(error);
            }
        };

        // Read-only connections: they never write, so in WAL mode they never wait for the writer and the
        // writer never waits for them. The journal mode is a property of the file, set by the writer.
        let reader_options = SqliteConnectOptions::new()
            .filename(&db_path)
            .read_only(true)
            .foreign_keys(true)
            .busy_timeout(options.busy_timeout);
        let readers = SqlitePoolOptions::new()
            .max_connections(options.readers.max(1))
            .min_connections(0)
            .max_lifetime(None)
            .test_before_acquire(false)
            .acquire_timeout(options.acquire_timeout)
            .connect_with(reader_options)
            .await;
        let readers = match readers {
            Ok(readers) => readers,
            Err(error) => {
                writer.close().await;
                return Err(open_error(error));
            }
        };

        Ok(Store {
            inner: Arc::new(Inner {
                writer,
                readers,
                total: Arc::default(),
                db_path,
                migration,
            }),
        })
    }

    /// Opens PostgreSQL (`database_url`), in the schema `pg_schema` when set, and applies the embedded
    /// migrations, translated (`pg::migrate`). There is no copy before migrating: that is `pg_dump`'s job.
    #[cfg(feature = "pg-store")]
    pub(crate) async fn open_with(options: StoreOptions, _migrator: &Migrator) -> Result<Store, StoreError> {
        let open_error = |source: crate::pg::PgError| StoreError::OpenPostgres {
            source: Box::new(source),
        };
        let Some(url) = options.database_url.as_deref() else {
            return Err(open_error(crate::pg::PgError::Other(
                "no database.url / COVE_TEST_POSTGRES_URL for a PostgreSQL build".into(),
            )));
        };
        if options.drop_schema_on_drop
            && let Some(url) = options.database_url.as_deref()
        {
            crate::pg::drop_dead_test_schemas(url).await;
        }
        let size = options.readers.max(1) + 4;
        let pool = match options.pg_schema.as_deref() {
            Some(schema) => crate::pg::connect_in_schema(url, schema, size).await,
            None => crate::pg::connect(url, size).await,
        }
        .map_err(open_error)?;
        let applied = crate::pg::migrate(&pool).await.map_err(|e| match e {
            crate::pg::PgError::NewerSchema { applied, known } => StoreError::NewerSchema { applied, known },
            other => open_error(other),
        })?;
        let schema_version =
            sqlx::query_scalar::<_, i64>("SELECT COALESCE(MAX(version), 0) FROM _cove_migrations")
                .fetch_one(&pool)
                .await?;
        if options.drop_schema_on_drop
            && let Some(schema) = options.pg_schema.clone()
        {
            *live_schemas()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(schema)
                .or_insert(0) += 1;
        }
        Ok(Store {
            inner: Arc::new(Inner {
                writer: pool.clone(),
                readers: pool,
                total: Arc::default(),
                drop_schema: options
                    .drop_schema_on_drop
                    .then(|| options.database_url.clone().zip(options.pg_schema.clone()))
                    .flatten(),
                db_path: options.db_path,
                migration: MigrationReport {
                    applied,
                    backup: None,
                    schema_version,
                },
            }),
        })
    }

    /// An executor on the reader pool for single queries: `query.fetch_one(store.reader())`. Each query
    /// may run on another connection; use [`Store::read`] when several reads must see the same state.
    pub fn reader(&self) -> Reader<'_> {
        Reader {
            pool: &self.inner.readers,
            total: &self.inner.total,
        }
    }

    /// Starts a read transaction on a reader connection: every query in it sees the same committed state.
    /// It holds a reader connection until dropped or [finished](ReadTx::finish).
    pub async fn read(&self) -> Result<ReadTx, StoreError> {
        #[cfg(not(feature = "pg-store"))]
        let tx = self.inner.readers.begin().await?;
        // One snapshot for the whole transaction, like a SQLite read transaction in WAL mode.
        #[cfg(feature = "pg-store")]
        let tx = self
            .inner
            .readers
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        Ok(ReadTx {
            tx,
            total: Arc::clone(&self.inner.total),
        })
    }

    /// Starts a write transaction (`BEGIN IMMEDIATE`) on the writer connection, waiting while another
    /// write transaction is open. Commit with [`WriteTx::commit`]; dropping it rolls back.
    pub async fn write(&self) -> Result<WriteTx, StoreError> {
        #[cfg(not(feature = "pg-store"))]
        let tx = self.inner.writer.begin_with("BEGIN IMMEDIATE").await?;
        // PostgreSQL has no single writer connection: one advisory lock per schema serializes the write
        // transactions of an instance, which is what `BEGIN IMMEDIATE` and the writer pool give SQLite.
        // Every read-modify-write in the store relies on that (docs/dev/postgres.md, "Concurrency").
        #[cfg(feature = "pg-store")]
        let tx = {
            let mut tx = self.inner.writer.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock(7001, hashtext(current_schema()))")
                .execute(&mut *tx)
                .await?;
            tx
        };
        Ok(WriteTx {
            tx,
            total: Arc::clone(&self.inner.total),
        })
    }

    /// The number of queries run through this store since it was opened (all clones, all tasks).
    pub fn query_total(&self) -> u64 {
        self.inner.total.load(Ordering::Relaxed)
    }

    /// What happened to the schema when the store was opened.
    pub fn migration_report(&self) -> &MigrationReport {
        &self.inner.migration
    }

    /// The database file.
    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    /// Writes a consistent copy of the database to `path` (which must not exist) while the store is in use:
    /// `VACUUM INTO` on the writer connection, so it sees one committed state and writers wait for it.
    /// The copy is synced to disk. Used by `ferabido-cove backup` (E14.4).
    #[cfg(feature = "pg-store")]
    pub async fn snapshot_to(&self, path: &Path) -> Result<(), StoreError> {
        Err(StoreError::Backup {
            path: path.to_owned(),
            source: "the database is PostgreSQL: back it up with pg_dump (docs/admin/backup.md)".into(),
        })
    }

    /// Writes a consistent copy of the database to `path` (which must not exist) while the store is in use:
    /// `VACUUM INTO` on the writer connection, so it sees one committed state and writers wait for it.
    /// The copy is synced to disk. Used by `ferabido-cove backup` (E14.4). (On PostgreSQL: an error that
    /// names `pg_dump`.)
    #[cfg(not(feature = "pg-store"))]
    pub async fn snapshot_to(&self, path: &Path) -> Result<(), StoreError> {
        let backup_error = |source: Box<dyn std::error::Error + Send + Sync>| StoreError::Backup {
            path: path.to_owned(),
            source,
        };
        let Some(target) = path.to_str() else {
            return Err(backup_error("the path is not valid UTF-8".into()));
        };
        let mut conn = self.inner.writer.acquire().await?;
        if let Err(error) = sqlx::query("VACUUM INTO $1")
            .bind(target)
            .execute(&mut *conn)
            .await
        {
            let _ = tokio::fs::remove_file(path).await;
            return Err(backup_error(error.into()));
        }
        drop(conn);
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|e| backup_error(e.into()))?;
        file.sync_all().await.map_err(|e| backup_error(e.into()))?;
        Ok(())
    }

    /// Closes all connections, waiting for the ones in use to come back. Later calls fail with
    /// [`StoreError::Closed`].
    pub async fn close(&self) {
        self.inner.readers.close().await;
        // The writer goes last: closing the last connection checkpoints the WAL into the database file.
        self.inner.writer.close().await;
    }
}

/// An executor on the reader pool, from [`Store::reader`]. `Copy`, so it can be passed to many queries.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    pool: &'a Pool,
    total: &'a AtomicU64,
}

/// A read transaction, from [`Store::read`]. Run queries with `&mut tx` as the executor.
pub struct ReadTx {
    tx: Transaction<'static, Db>,
    total: Arc<AtomicU64>,
}

impl ReadTx {
    /// Ends the transaction and returns the connection to the pool. Dropping does the same.
    pub async fn finish(self) -> Result<(), StoreError> {
        self.tx.rollback().await.map_err(StoreError::from)
    }
}

impl fmt::Debug for ReadTx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadTx").finish_non_exhaustive()
    }
}

/// A write transaction, from [`Store::write`]. Run queries with `&mut tx` as the executor, then
/// [`commit`](WriteTx::commit). Dropping it without a commit rolls back.
pub struct WriteTx {
    tx: Transaction<'static, Db>,
    total: Arc<AtomicU64>,
}

impl WriteTx {
    /// Commits the transaction.
    pub async fn commit(self) -> Result<(), StoreError> {
        self.tx.commit().await.map_err(StoreError::from)
    }

    /// Marks a point to return to with [`rollback_to_savepoint`](WriteTx::rollback_to_savepoint).
    ///
    /// SQLite undoes a failed statement and lets the transaction go on; PostgreSQL aborts the whole
    /// transaction at the first error. Code that expects an error (a unique violation it answers with
    /// another query) sets a savepoint first, and works on both.
    pub async fn savepoint(&mut self) -> Result<(), StoreError> {
        sqlx::query("SAVEPOINT cove_sp").execute(&mut *self.tx).await?;
        Ok(())
    }

    /// Undoes everything since the last [`savepoint`](WriteTx::savepoint) and keeps the transaction usable.
    pub async fn rollback_to_savepoint(&mut self) -> Result<(), StoreError> {
        sqlx::query("ROLLBACK TO SAVEPOINT cove_sp")
            .execute(&mut *self.tx)
            .await?;
        Ok(())
    }

    /// Rolls the transaction back explicitly (dropping it has the same effect).
    pub async fn rollback(self) -> Result<(), StoreError> {
        self.tx.rollback().await.map_err(StoreError::from)
    }
}

impl fmt::Debug for WriteTx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteTx").finish_non_exhaustive()
    }
}

/// Records one query in the store-wide total (unless the task runs background work) and in the counting
/// scopes of the current task.
fn record(total: &AtomicU64) {
    if !crate::count::in_background() {
        total.fetch_add(1, Ordering::Relaxed);
    }
    crate::count::record();
}

type QueryResult = <Db as Database>::QueryResult;
type Row = <Db as Database>::Row;
type Statement = <Db as Database>::Statement;
type TypeInfo = <Db as Database>::TypeInfo;

// The executors count each statement when it is issued (`fetch_many` and `fetch_optional`; every other
// method of `Executor` is built on these two) and hand it to the sqlx connection or pool. Preparing and
// describing a statement runs nothing and is not counted. Note: `describe` exists because the workspace
// enables sqlx's `macros` feature, which switches on sqlx-core's `offline` feature.

impl<'c> Executor<'c> for Reader<'c> {
    type Database = Db;

    fn fetch_many<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxStream<'e, Result<Either<QueryResult, Row>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Db>,
    {
        record(self.total);
        self.pool.fetch_many(crate::db::adapt(query))
    }

    fn fetch_optional<'e, 'q: 'e, E>(self, query: E) -> BoxFuture<'e, Result<Option<Row>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Db>,
    {
        record(self.total);
        self.pool.fetch_optional(crate::db::adapt(query))
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [TypeInfo],
    ) -> BoxFuture<'e, Result<Statement, sqlx::Error>>
    where
        'c: 'e,
    {
        self.pool.prepare_with(sql, parameters)
    }

    fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<Db>, sqlx::Error>>
    where
        'c: 'e,
    {
        self.pool.describe(sql)
    }
}

macro_rules! transaction_executor {
    ($ty:ty) => {
        impl<'c> Executor<'c> for &'c mut $ty {
            type Database = Db;

            fn fetch_many<'e, 'q: 'e, E>(
                self,
                query: E,
            ) -> BoxStream<'e, Result<Either<QueryResult, Row>, sqlx::Error>>
            where
                'c: 'e,
                E: 'q + Execute<'q, Db>,
            {
                record(&self.total);
                let conn: &'c mut Conn = &mut self.tx;
                conn.fetch_many(crate::db::adapt(query))
            }

            fn fetch_optional<'e, 'q: 'e, E>(
                self,
                query: E,
            ) -> BoxFuture<'e, Result<Option<Row>, sqlx::Error>>
            where
                'c: 'e,
                E: 'q + Execute<'q, Db>,
            {
                record(&self.total);
                let conn: &'c mut Conn = &mut self.tx;
                conn.fetch_optional(crate::db::adapt(query))
            }

            fn prepare_with<'e>(
                self,
                sql: SqlStr,
                parameters: &'e [TypeInfo],
            ) -> BoxFuture<'e, Result<Statement, sqlx::Error>>
            where
                'c: 'e,
            {
                let conn: &'c mut Conn = &mut self.tx;
                conn.prepare_with(sql, parameters)
            }

            fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<Db>, sqlx::Error>>
            where
                'c: 'e,
            {
                let conn: &'c mut Conn = &mut self.tx;
                conn.describe(sql)
            }
        }
    };
}

transaction_executor!(ReadTx);
transaction_executor!(WriteTx);
