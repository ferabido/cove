//! Counts and sizes for the administration dashboard (E14.13), and the stored schedules of periodic tasks.

use crate::db::Db;
use sqlx::Executor;

use crate::error::StoreError;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// What the instance holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Accounts of people.
    pub users: u64,
    /// Organizations.
    pub organizations: u64,
    /// Repositories.
    pub repositories: u64,
    /// Issues and pull requests.
    pub issues: u64,
    /// Bytes of the object storage of all repositories, as last measured.
    pub repositories_bytes: u64,
    /// Bytes of the database.
    pub database_bytes: u64,
}

async fn count<'e>(executor: impl Executor<'e, Database = Db>, sql: &'static str) -> Result<u64, StoreError> {
    let n: i64 = sqlx::query_scalar(sql).fetch_one(executor).await?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// The counts, one query each.
pub async fn counts(store: &crate::Store) -> Result<Counts, StoreError> {
    let reader = || store.reader();
    Ok(Counts {
        users: count(reader(), "SELECT COUNT(*) FROM users WHERE kind = 'user'").await?,
        organizations: count(reader(), "SELECT COUNT(*) FROM users WHERE kind = 'organization'").await?,
        repositories: count(reader(), "SELECT COUNT(*) FROM repositories").await?,
        issues: count(reader(), "SELECT COUNT(*) FROM issues").await?,
        repositories_bytes: count(reader(), "SELECT COALESCE(SUM(git_size), 0) FROM repositories").await?,
        database_bytes: count(reader(), DATABASE_BYTES).await?,
    })
}

/// A periodic task and its times.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ScheduleEntry {
    /// The name of the task.
    pub name: String,
    /// The last time the scheduler queued it.
    pub last_run_at: Option<Timestamp>,
    /// Not before this time is it queued again.
    pub next_run_at: Timestamp,
}

/// Every stored schedule, by name.
pub async fn schedules<'e>(
    executor: impl Executor<'e, Database = Db>,
) -> Result<Vec<ScheduleEntry>, StoreError> {
    Ok(
        sqlx::query_as("SELECT name, last_run_at, next_run_at FROM job_schedules ORDER BY name")
            .fetch_all(executor)
            .await?,
    )
}

#[cfg(not(feature = "pg-store"))]
const DATABASE_BYTES: &str = "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()";
#[cfg(feature = "pg-store")]
const DATABASE_BYTES: &str = "SELECT pg_database_size(current_database())";

/// Makes a task due now (the scheduler queues it at its next pass). Returns whether the task exists.
pub async fn schedule_due_now(tx: &mut WriteTx, name: &str, now: Timestamp) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE job_schedules SET next_run_at = $2 WHERE name = $1")
        .bind(name)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The findings of SQLite's own consistency checks: `PRAGMA quick_check` and `PRAGMA foreign_key_check`.
/// Empty when the database is sound. At most `limit` findings.
pub async fn integrity_findings(store: &crate::Store, limit: usize) -> Result<Vec<String>, StoreError> {
    // PostgreSQL enforces its constraints itself and has no `quick_check`; `pg_amcheck` is the operator's tool.
    #[cfg(feature = "pg-store")]
    {
        let _ = (store, limit);
        Ok(Vec::new())
    }
    #[cfg(not(feature = "pg-store"))]
    integrity_findings_sqlite(store, limit).await
}

#[cfg(not(feature = "pg-store"))]
async fn integrity_findings_sqlite(store: &crate::Store, limit: usize) -> Result<Vec<String>, StoreError> {
    let mut findings = Vec::new();
    let rows: Vec<String> = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_all(store.reader())
        .await?;
    findings.extend(rows.into_iter().filter(|row| row != "ok"));
    let violations: Vec<(String, Option<i64>, String)> =
        sqlx::query_as("SELECT \"table\", rowid, \"parent\" FROM pragma_foreign_key_check")
            .fetch_all(store.reader())
            .await?;
    for (table, rowid, parent) in violations {
        let row = rowid.map(|r| format!(" row {r}")).unwrap_or_default();
        findings.push(format!(
            "foreign key violation in {table}{row}: no row in {parent}"
        ));
    }
    findings.truncate(limit);
    Ok(findings)
}

/// The ids and measured sizes of the repositories after `after` (0 for the first page), by id.
pub async fn repository_sizes(
    store: &crate::Store,
    after: i64,
    limit: i64,
) -> Result<Vec<(i64, i64)>, StoreError> {
    Ok(
        sqlx::query_as("SELECT id, git_size FROM repositories WHERE id > $1 ORDER BY id LIMIT $2")
            .bind(after)
            .bind(limit)
            .fetch_all(store.reader())
            .await?,
    )
}

/// Records the measured size of a repository's object storage. A maintenance run is no change of the
/// repository: `updated_at` stays.
pub async fn set_repository_size(tx: &mut WriteTx, id: i64, bytes: i64) -> Result<(), StoreError> {
    sqlx::query("UPDATE repositories SET git_size = $2 WHERE id = $1")
        .bind(id)
        .bind(bytes)
        .execute(tx)
        .await?;
    Ok(())
}

/// How many tool calls were recorded, and how many of them did not end `ok`.
pub async fn tool_call_counts(store: &crate::Store) -> Result<(u64, u64), StoreError> {
    let total = count(store.reader(), "SELECT COUNT(*) FROM tool_calls").await?;
    let failed = count(
        store.reader(),
        "SELECT COUNT(*) FROM tool_calls WHERE outcome <> 'ok'",
    )
    .await?;
    Ok((total, failed))
}

/// Answers a trivial query: the database is reachable.
pub async fn ping(store: &crate::Store) -> Result<(), StoreError> {
    let one: i64 = sqlx::query_scalar("SELECT CAST(1 AS BIGINT)")
        .fetch_one(store.reader())
        .await?;
    debug_assert_eq!(one, 1);
    Ok(())
}
