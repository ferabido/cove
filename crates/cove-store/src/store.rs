//! Opening the database, the writer/reader split, transactions and the counting executors.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{
    Sqlite, SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions,
    SqliteSynchronous,
};
use sqlx::{Database, Describe, Either, Execute, Executor, SqlStr, Transaction};

use crate::error::StoreError;
use crate::migrate::{self, MigrationReport};

/// The migrations embedded in the binary, from `crates/cove-store/migrations/`.
pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// How to open the database. The paths come from the data directory (`<data>/rgit-cove.db` and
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
}

impl StoreOptions {
    /// Options with the defaults: 4 readers, 5 s busy timeout, 30 s acquire timeout.
    pub fn new(db_path: impl Into<PathBuf>, backup_dir: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
            backup_dir: backup_dir.into(),
            readers: 4,
            busy_timeout: Duration::from_secs(5),
            acquire_timeout: Duration::from_secs(30),
        }
    }

    /// Options for the layout of a data directory: `<dir>/rgit-cove.db` and `<dir>/backups/`.
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref();
        Self::new(dir.join("rgit-cove.db"), dir.join("backups"))
    }
}

/// The database: one writer connection and a pool of read-only connections on the same SQLite file in
/// WAL mode. Cheap to clone; all clones share the connections.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    writer: SqlitePool,
    readers: SqlitePool,
    total: Arc<AtomicU64>,
    db_path: PathBuf,
    migration: MigrationReport,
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
        let tx = self.inner.readers.begin().await?;
        Ok(ReadTx {
            tx,
            total: Arc::clone(&self.inner.total),
        })
    }

    /// Starts a write transaction (`BEGIN IMMEDIATE`) on the writer connection, waiting while another
    /// write transaction is open. Commit with [`WriteTx::commit`]; dropping it rolls back.
    pub async fn write(&self) -> Result<WriteTx, StoreError> {
        let tx = self.inner.writer.begin_with("BEGIN IMMEDIATE").await?;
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
    /// The copy is synced to disk. Used by `rgit-cove backup` (E14.4).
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
    pool: &'a SqlitePool,
    total: &'a AtomicU64,
}

/// A read transaction, from [`Store::read`]. Run queries with `&mut tx` as the executor.
pub struct ReadTx {
    tx: Transaction<'static, Sqlite>,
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
    tx: Transaction<'static, Sqlite>,
    total: Arc<AtomicU64>,
}

impl WriteTx {
    /// Commits the transaction.
    pub async fn commit(self) -> Result<(), StoreError> {
        self.tx.commit().await.map_err(StoreError::from)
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

type QueryResult = <Sqlite as Database>::QueryResult;
type Row = <Sqlite as Database>::Row;
type Statement = <Sqlite as Database>::Statement;
type TypeInfo = <Sqlite as Database>::TypeInfo;

// The executors count each statement when it is issued (`fetch_many` and `fetch_optional`; every other
// method of `Executor` is built on these two) and hand it to the sqlx connection or pool. Preparing and
// describing a statement runs nothing and is not counted. Note: `describe` exists because the workspace
// enables sqlx's `macros` feature, which switches on sqlx-core's `offline` feature.

impl<'c> Executor<'c> for Reader<'c> {
    type Database = Sqlite;

    fn fetch_many<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxStream<'e, Result<Either<QueryResult, Row>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Sqlite>,
    {
        record(self.total);
        self.pool.fetch_many(query)
    }

    fn fetch_optional<'e, 'q: 'e, E>(self, query: E) -> BoxFuture<'e, Result<Option<Row>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Sqlite>,
    {
        record(self.total);
        self.pool.fetch_optional(query)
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

    fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<Sqlite>, sqlx::Error>>
    where
        'c: 'e,
    {
        self.pool.describe(sql)
    }
}

macro_rules! transaction_executor {
    ($ty:ty) => {
        impl<'c> Executor<'c> for &'c mut $ty {
            type Database = Sqlite;

            fn fetch_many<'e, 'q: 'e, E>(
                self,
                query: E,
            ) -> BoxStream<'e, Result<Either<QueryResult, Row>, sqlx::Error>>
            where
                'c: 'e,
                E: 'q + Execute<'q, Sqlite>,
            {
                record(&self.total);
                let conn: &'c mut SqliteConnection = &mut self.tx;
                conn.fetch_many(query)
            }

            fn fetch_optional<'e, 'q: 'e, E>(
                self,
                query: E,
            ) -> BoxFuture<'e, Result<Option<Row>, sqlx::Error>>
            where
                'c: 'e,
                E: 'q + Execute<'q, Sqlite>,
            {
                record(&self.total);
                let conn: &'c mut SqliteConnection = &mut self.tx;
                conn.fetch_optional(query)
            }

            fn prepare_with<'e>(
                self,
                sql: SqlStr,
                parameters: &'e [TypeInfo],
            ) -> BoxFuture<'e, Result<Statement, sqlx::Error>>
            where
                'c: 'e,
            {
                let conn: &'c mut SqliteConnection = &mut self.tx;
                conn.prepare_with(sql, parameters)
            }

            fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<Sqlite>, sqlx::Error>>
            where
                'c: 'e,
            {
                let conn: &'c mut SqliteConnection = &mut self.tx;
                conn.describe(sql)
            }
        }
    };
}

transaction_executor!(ReadTx);
transaction_executor!(WriteTx);
