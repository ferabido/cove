//! Forward-only migrations at start, with a copy of the database first (docs/dev/database.md).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sqlx::AssertSqlSafe;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnection, SqlitePool};

use crate::error::StoreError;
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

/// Whether the database holds anything at all. A new or empty file is not copied.
async fn has_schema(conn: &mut SqliteConnection) -> Result<bool, StoreError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sqlite_schema)")
        .fetch_one(&mut *conn)
        .await?;
    Ok(exists)
}

/// Writes a consistent copy of the database to
/// `<backup_dir>/rgit-cove-<UTC time>-before-<version>.db` with `VACUUM INTO` and syncs it to disk.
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
        "rgit-cove-{}-before-{next_version:04}",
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
