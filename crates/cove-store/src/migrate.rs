//! Forward-only migrations at start, with a copy of the database first (docs/dev/database.md).

use std::path::PathBuf;

#[cfg(not(feature = "pg-store"))]
use std::collections::BTreeSet;
#[cfg(not(feature = "pg-store"))]
use std::path::Path;

#[cfg(not(feature = "pg-store"))]
use sqlx::migrate::Migrator;
#[cfg(not(feature = "pg-store"))]
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqliteSynchronous,
};
#[cfg(not(feature = "pg-store"))]
use sqlx::{AssertSqlSafe, Connection};

#[cfg(not(feature = "pg-store"))]
use crate::error::StoreError;
#[cfg(not(feature = "pg-store"))]
use crate::time::Timestamp;

/// What [`Store::open`](crate::Store::open) did to the schema.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MigrationReport {
    /// The versions applied during this start, oldest first. Empty when the schema was current.
    pub applied: Vec<i64>,
    /// The copy of the database made before applying them. `None` for a new, empty database and when
    /// nothing was applied.
    pub backup: Option<PathBuf>,
    /// The newest migration in the database after the start; 0 if there are none.
    pub schema_version: i64,
}

#[cfg(not(feature = "pg-store"))]
/// Creates the database file of a first start with all migrations already applied, or does nothing when the
/// file exists and is not empty. Returns the versions applied.
///
/// The 100 and more migrations run in a scratch file next to the database (`<db>.new`) with no write-ahead
/// log, no journal on disk and no `fsync` per commit: that is about a quarter of the time of a first
/// start. The finished file is synced and renamed onto the database path, so the database path never holds a
/// half-migrated file: if the process dies (or the power fails) before the rename, only the scratch file
/// is left, and the next start deletes it and begins again. The result is the same schema and the same
/// `_sqlx_migrations` rows as the normal path produces; the caller opens the file as usual afterwards
/// (which switches it to the write-ahead log).
pub(crate) async fn create_fresh(db_path: &Path, migrator: &Migrator) -> Result<Vec<i64>, StoreError> {
    let open_error = |source| StoreError::Open {
        path: db_path.to_owned(),
        source,
    };
    let io_error = |e: std::io::Error| open_error(sqlx::Error::Io(e));
    match tokio::fs::metadata(db_path).await {
        Ok(meta) if meta.len() > 0 => return Ok(Vec::new()),
        Ok(_) | Err(_) => {}
    }

    let mut scratch_name = db_path.as_os_str().to_owned();
    scratch_name.push(".new");
    let scratch = PathBuf::from(scratch_name);
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut name = scratch.as_os_str().to_owned();
        name.push(suffix);
        match tokio::fs::remove_file(PathBuf::from(name)).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(e)),
        }
    }

    let options = SqliteConnectOptions::new()
        .filename(&scratch)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Memory)
        .synchronous(SqliteSynchronous::Off)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options)
        .await
        .map_err(open_error)?;
    let mut run = migrator.run(&mut conn).await;
    if run.is_ok() {
        // The file leaves in the write-ahead mode the store uses, so the first normal open has nothing to
        // switch (the switch costs several `fsync` calls). Closing the connection checkpoints and removes the log.
        conn.clear_cached_statements().await.map_err(open_error)?;
        if let Err(error) = sqlx::query("PRAGMA journal_mode = WAL").execute(&mut conn).await {
            run = Err(error.into());
        }
    }
    conn.close().await.map_err(open_error)?;
    run?;

    let file = tokio::fs::File::open(&scratch).await.map_err(io_error)?;
    file.sync_all().await.map_err(io_error)?;
    drop(file);
    tokio::fs::rename(&scratch, db_path).await.map_err(io_error)?;
    if let Some(dir) = db_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        // Make the rename durable; not every file system allows opening a directory, so a failure is no error.
        if let Ok(dir) = tokio::fs::File::open(dir).await {
            let _ = dir.sync_all().await;
        }
    }
    Ok(migrator
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .map(|m| m.version)
        .collect())
}

#[cfg(not(feature = "pg-store"))]
/// Brings the database to the newest embedded migration.
pub(crate) async fn run(
    writer: &SqlitePool,
    migrator: &Migrator,
    backup_dir: &Path,
) -> Result<MigrationReport, StoreError> {
    let mut conn = writer.acquire().await?;

    let known: BTreeSet<i64> = migrator
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .map(|migration| migration.version)
        .collect();
    let newest_known = known.last().copied().unwrap_or(0);
    let applied = applied_versions(&mut conn, migrator).await?;

    if let Some(&newest_applied) = applied.last()
        && newest_applied > newest_known
    {
        return Err(StoreError::NewerSchema {
            applied: newest_applied,
            known: newest_known,
        });
    }

    let pending: Vec<i64> = known.difference(&applied).copied().collect();
    let mut backup = None;
    if let Some(&next) = pending.first()
        && has_schema(&mut conn).await?
    {
        let path = copy_database(&mut conn, backup_dir, next).await?;
        tracing::info!(backup = %path.display(), "copied the database before migrating");
        backup = Some(path);
    }

    // sqlx checks again that every applied migration is known and unchanged (checksum).
    migrator.run(&mut *conn).await?;
    if !pending.is_empty() {
        tracing::info!(versions = ?pending, "applied database migrations");
    }

    Ok(MigrationReport {
        applied: pending,
        backup,
        schema_version: newest_known.max(applied.last().copied().unwrap_or(0)),
    })
}

#[cfg(not(feature = "pg-store"))]
/// The versions recorded in sqlx's migration table, or none if the table does not exist yet.
async fn applied_versions(
    conn: &mut SqliteConnection,
    migrator: &Migrator,
) -> Result<BTreeSet<i64>, StoreError> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = $1)")
            .bind(migrator.table_name.as_ref())
            .fetch_one(&mut *conn)
            .await?;
    if !exists {
        return Ok(BTreeSet::new());
    }
    // The table name is sqlx's constant (`_sqlx_migrations`), not input.
    let sql = format!("SELECT version FROM {} ORDER BY version", migrator.table_name);
    let versions: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_all(&mut *conn)
        .await?;
    Ok(versions.into_iter().collect())
}

#[cfg(not(feature = "pg-store"))]
/// Whether the database holds anything at all. A new or empty file is not copied.
async fn has_schema(conn: &mut SqliteConnection) -> Result<bool, StoreError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sqlite_schema)")
        .fetch_one(&mut *conn)
        .await?;
    Ok(exists)
}

#[cfg(not(feature = "pg-store"))]
/// Writes a consistent copy of the database to
/// `<backup_dir>/ferabido-cove-<UTC time>-before-<version>.db` with `VACUUM INTO` and syncs it to disk.
async fn copy_database(
    conn: &mut SqliteConnection,
    backup_dir: &Path,
    next_version: i64,
) -> Result<PathBuf, StoreError> {
    let backup_error = |path: &Path, source: Box<dyn std::error::Error + Send + Sync>| StoreError::Backup {
        path: path.to_owned(),
        source,
    };

    tokio::fs::create_dir_all(backup_dir)
        .await
        .map_err(|e| backup_error(backup_dir, e.into()))?;

    let stem = format!(
        "ferabido-cove-{}-before-{next_version:04}",
        Timestamp::now().to_compact_string()
    );
    let mut path = backup_dir.join(format!("{stem}.db"));
    let mut attempt = 1;
    while tokio::fs::try_exists(&path)
        .await
        .map_err(|e| backup_error(&path, e.into()))?
    {
        attempt += 1;
        path = backup_dir.join(format!("{stem}-{attempt}.db"));
    }

    let Some(target) = path.to_str() else {
        return Err(backup_error(&path, "the backup path is not valid UTF-8".into()));
    };
    if let Err(error) = sqlx::query("VACUUM INTO $1")
        .bind(target)
        .execute(&mut *conn)
        .await
    {
        // Do not leave a partial copy behind.
        let _ = tokio::fs::remove_file(&path).await;
        return Err(backup_error(&path, error.into()));
    }

    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| backup_error(&path, e.into()))?;
    file.sync_all().await.map_err(|e| backup_error(&path, e.into()))?;
    Ok(path)
}
