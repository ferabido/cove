//! Counts and sizes for the administration dashboard (E14.13), and the stored schedules of periodic tasks.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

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

async fn count<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    sql: &'static str,
) -> Result<u64, StoreError> {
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
        database_bytes: count(
            reader(),
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
        )
        .await?,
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
    executor: impl Executor<'e, Database = Sqlite>,
) -> Result<Vec<ScheduleEntry>, StoreError> {
    Ok(
        sqlx::query_as("SELECT name, last_run_at, next_run_at FROM job_schedules ORDER BY name")
            .fetch_all(executor)
            .await?,
    )
}

/// Makes a task due now (the scheduler queues it at its next pass). Returns whether the task exists.
pub async fn schedule_due_now(tx: &mut WriteTx, name: &str, now: Timestamp) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE job_schedules SET next_run_at = $2 WHERE name = $1")
        .bind(name)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}
