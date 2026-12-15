//! The `jobs` and `job_schedules` tables (migrations `0047`, `0048`): the persistent job queue.
//!
//! The rules (backoff, workers, the scheduler) live in `cove-jobs`; the permission checks in `cove-core`.
//! This module stores and finds rows. [`enqueue`] takes a [`WriteTx`], so a job can be queued in the same
//! transaction as the change that causes it: the job exists exactly when that change committed.

use std::time::Duration;

use serde::Serialize;
use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The attempts a job gets when it names no other number.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 8;

/// A job to queue. Build it with [`NewJob::new`] and the methods that follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewJob {
    name: String,
    payload: String,
    unique_key: Option<String>,
    priority: i32,
    run_at: Option<Timestamp>,
    delay: Duration,
    max_attempts: u32,
}

impl NewJob {
    /// A job for the handler registered under `name`, with the payload `{}`, priority 0, to run at once.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            payload: "{}".to_owned(),
            unique_key: None,
            priority: 0,
            run_at: None,
            delay: Duration::ZERO,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        }
    }

    /// The JSON payload. Fails only when `payload` cannot be serialized.
    pub fn payload<T: Serialize>(mut self, payload: &T) -> Result<Self, serde_json::Error> {
        self.payload = serde_json::to_string(payload)?;
        Ok(self)
    }

    /// The payload as a JSON value.
    pub fn payload_value(mut self, payload: &serde_json::Value) -> Self {
        self.payload = payload.to_string();
        self
    }

    /// Makes the job unique: while a job with this key is pending or running, queueing another with the
    /// same key does nothing (see [`Enqueued::Duplicate`]). Dead jobs do not count.
    pub fn unique(mut self, key: impl Into<String>) -> Self {
        self.unique_key = Some(key.into());
        self
    }

    /// Higher priorities run first (default 0).
    pub fn priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Runs the job not before this time.
    pub fn run_at(mut self, at: Timestamp) -> Self {
        self.run_at = Some(at);
        self
    }

    /// Runs the job not before this long after it is queued (ignored when [`run_at`](Self::run_at) is set).
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// The most attempts (at least 1; default [`DEFAULT_MAX_ATTEMPTS`]). After the last failed attempt the
    /// job is parked as dead.
    pub fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    /// The handler name.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// What [`enqueue`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enqueued {
    /// The job was queued with this id.
    Queued(i64),
    /// A job with the same unique key is pending or running (its id); nothing was queued.
    Duplicate(i64),
}

impl Enqueued {
    /// The id of the new job, or of the one that was already there.
    pub fn id(self) -> i64 {
        match self {
            Enqueued::Queued(id) | Enqueued::Duplicate(id) => id,
        }
    }
}

/// A stored job.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct JobRow {
    /// The id; ids grow with time.
    pub id: i64,
    /// The handler name.
    pub name: String,
    /// The payload (JSON text).
    pub payload: String,
    /// The unique key, if the job has one.
    pub unique_key: Option<String>,
    /// `pending`, `running` or `dead`.
    pub state: String,
    /// Higher runs first.
    pub priority: i64,
    /// Not run before this time.
    pub run_at: Timestamp,
    /// Attempts started so far.
    pub attempts: i64,
    /// Attempts allowed.
    pub max_attempts: i64,
    /// The worker that holds the job.
    pub lease_owner: Option<String>,
    /// The lease runs out at this time; another worker may then take the job.
    pub lease_until: Option<Timestamp>,
    /// The error of the last failed attempt.
    pub last_error: Option<String>,
    /// When it was queued.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

const COLUMNS: &str = "id, name, payload, unique_key, state, priority, run_at, attempts, max_attempts, \
                       lease_owner, lease_until, last_error, created_at, updated_at";

/// Queues a job inside `tx`. `now` is the time of the caller's command.
pub async fn enqueue(tx: &mut WriteTx, job: &NewJob, now: Timestamp) -> Result<Enqueued, StoreError> {
    if let Some(key) = &job.unique_key {
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM jobs WHERE unique_key = $1 AND state <> 'dead'")
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(id) = existing {
            return Ok(Enqueued::Duplicate(id));
        }
    }
    let run_at = job.run_at.or_else(|| now.checked_add(job.delay)).unwrap_or(now);
    let id = sqlx::query_scalar(
        "INSERT INTO jobs (name, payload, unique_key, state, priority, run_at, attempts, max_attempts, \
         created_at, updated_at) VALUES ($1, $2, $3, 'pending', $4, $5, 0, $6, $7, $7) RETURNING id",
    )
    .bind(&job.name)
    .bind(&job.payload)
    .bind(&job.unique_key)
    .bind(i64::from(job.priority))
    .bind(run_at)
    .bind(i64::from(job.max_attempts))
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(Enqueued::Queued(id))
}

/// Whether a job is due: pending and not delayed, or running with an expired lease. A cheap read, so idle
/// workers poll without taking the write lock.
pub async fn due_exists<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM jobs WHERE (state = 'pending' AND run_at <= $1) \
         OR (state = 'running' AND lease_until <= $1) LIMIT 1",
    )
    .bind(now)
    .fetch_optional(executor)
    .await?;
    Ok(found.is_some())
}

/// Takes the next due job for `owner`: highest priority first, then oldest `run_at`. The attempt counter
/// is raised and the lease set to `lease_until`. A running job whose lease expired is taken again (its
/// worker crashed or hung); one that has no attempts left is parked as dead instead.
pub async fn claim(
    tx: &mut WriteTx,
    owner: &str,
    now: Timestamp,
    lease_until: Timestamp,
) -> Result<Option<JobRow>, StoreError> {
    sqlx::query(
        "UPDATE jobs SET state = 'dead', lease_owner = NULL, lease_until = NULL, \
         last_error = 'the lease expired on the last attempt', updated_at = $1 \
         WHERE state = 'running' AND lease_until <= $1 AND attempts >= max_attempts",
    )
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let id: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM jobs WHERE (state = 'pending' AND run_at <= $1) \
         OR (state = 'running' AND lease_until <= $1) \
         ORDER BY priority DESC, run_at ASC, id ASC LIMIT 1",
    )
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else { return Ok(None) };
    let query = format!(
        "UPDATE jobs SET state = 'running', attempts = attempts + 1, lease_owner = $2, lease_until = $3, \
         updated_at = $4 WHERE id = $1 RETURNING {COLUMNS}"
    );
    // The text is built from a constant column list only; every value is bound.
    let row = sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(id)
        .bind(owner)
        .bind(lease_until)
        .bind(now)
        .fetch_one(tx)
        .await?;
    Ok(Some(row))
}

/// Extends the lease of a running job. `false` when `owner` no longer holds it.
pub async fn renew(
    tx: &mut WriteTx,
    id: i64,
    owner: &str,
    lease_until: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE jobs SET lease_until = $3 WHERE id = $1 AND lease_owner = $2 AND state = 'running'",
    )
    .bind(id)
    .bind(owner)
    .bind(lease_until)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Deletes a job that succeeded. `false` when `owner` no longer holds it.
pub async fn complete(tx: &mut WriteTx, id: i64, owner: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM jobs WHERE id = $1 AND lease_owner = $2 AND state = 'running'")
        .bind(id)
        .bind(owner)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Puts a failed job back to run again at `run_at`, remembering `error`.
pub async fn reschedule(
    tx: &mut WriteTx,
    id: i64,
    owner: &str,
    run_at: Timestamp,
    error: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE jobs SET state = 'pending', run_at = $3, last_error = $4, lease_owner = NULL, \
         lease_until = NULL, updated_at = $5 WHERE id = $1 AND lease_owner = $2 AND state = 'running'",
    )
    .bind(id)
    .bind(owner)
    .bind(run_at)
    .bind(error)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Parks a job as dead, with its last error.
pub async fn bury(
    tx: &mut WriteTx,
    id: i64,
    owner: &str,
    error: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE jobs SET state = 'dead', last_error = $3, lease_owner = NULL, lease_until = NULL, \
         updated_at = $4 WHERE id = $1 AND lease_owner = $2 AND state = 'running'",
    )
    .bind(id)
    .bind(owner)
    .bind(error)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Gives back the running jobs of `owner` that were interrupted at shutdown: pending again, and the
/// interrupted attempt does not count.
pub async fn release_owner(tx: &mut WriteTx, owner: &str, now: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query(
        "UPDATE jobs SET state = 'pending', attempts = CASE WHEN attempts > 0 THEN attempts - 1 ELSE 0 END, \
         lease_owner = NULL, lease_until = NULL, run_at = $2, updated_at = $2 \
         WHERE lease_owner = $1 AND state = 'running'",
    )
    .bind(owner)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}

/// At start: every job still `running` belonged to a process that is gone (the data directory lock allows
/// one server). It is pending again, or dead when its attempts are used up. Returns the number recovered.
pub async fn recover_running(tx: &mut WriteTx, now: Timestamp) -> Result<u64, StoreError> {
    sqlx::query(
        "UPDATE jobs SET state = 'dead', lease_owner = NULL, lease_until = NULL, \
         last_error = 'the server stopped during the last attempt', updated_at = $1 \
         WHERE state = 'running' AND attempts >= max_attempts",
    )
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let done = sqlx::query(
        "UPDATE jobs SET state = 'pending', lease_owner = NULL, lease_until = NULL, run_at = $1, \
         updated_at = $1 WHERE state = 'running'",
    )
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}

/// Which jobs [`list`] returns.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListJobs<'a> {
    /// Only this state (`pending`, `running`, `dead`).
    pub state: Option<&'a str>,
    /// Only this handler name.
    pub name: Option<&'a str>,
    /// Only jobs with a smaller id (the cursor).
    pub before_id: Option<i64>,
    /// At most this many rows.
    pub limit: u32,
}

/// Jobs, newest first.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListJobs<'_>,
) -> Result<Vec<JobRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("SELECT ");
    query.push(COLUMNS).push(" FROM jobs WHERE 1 = 1");
    if let Some(state) = filter.state {
        query.push(" AND state = ").push_bind(state);
    }
    if let Some(name) = filter.name {
        query.push(" AND name = ").push_bind(name);
    }
    if let Some(before) = filter.before_id {
        query.push(" AND id < ").push_bind(before);
    }
    query
        .push(" ORDER BY id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// One job.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: i64,
) -> Result<Option<JobRow>, StoreError> {
    let query = format!("SELECT {COLUMNS} FROM jobs WHERE id = $1");
    // The text is built from a constant column list only; every value is bound.
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(id)
        .fetch_optional(executor)
        .await?)
}

/// How many jobs there are of one name in one state.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct JobCount {
    /// The handler name.
    pub name: String,
    /// `pending`, `running` or `dead`.
    pub state: String,
    /// The number of jobs.
    pub count: i64,
}

/// The number of jobs by name and state (small: names are few).
pub async fn counts<'e>(executor: impl Executor<'e, Database = Sqlite>) -> Result<Vec<JobCount>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT name, state, COUNT(*) AS count FROM jobs GROUP BY name, state ORDER BY name, state",
    )
    .fetch_all(executor)
    .await?)
}

/// Makes a dead job pending again with a fresh set of attempts, to run now. `false` when there is no such
/// dead job. [`StoreError::Conflict`] when a job with the same unique key was queued meanwhile.
pub async fn retry_dead(tx: &mut WriteTx, id: i64, now: Timestamp) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE jobs SET state = 'pending', attempts = 0, run_at = $2, updated_at = $2 \
         WHERE id = $1 AND state = 'dead'",
    )
    .bind(id)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Deletes a job that is not running. `false` when there is none.
pub async fn delete(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM jobs WHERE id = $1 AND state <> 'running'")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Deletes the dead jobs that last changed before `cutoff`. Returns how many.
pub async fn purge_dead_before(tx: &mut WriteTx, cutoff: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM jobs WHERE state = 'dead' AND updated_at < $1")
        .bind(cutoff)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}

/// When a periodic task last ran and runs next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ScheduleRow {
    /// The last time the scheduler queued it.
    pub last_run_at: Option<Timestamp>,
    /// Not before this time is it queued again.
    pub next_run_at: Timestamp,
}

/// The schedule of a periodic task.
pub async fn schedule_get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    name: &str,
) -> Result<Option<ScheduleRow>, StoreError> {
    Ok(
        sqlx::query_as("SELECT last_run_at, next_run_at FROM job_schedules WHERE name = $1")
            .bind(name)
            .fetch_optional(executor)
            .await?,
    )
}

/// Stores the schedule of a periodic task.
pub async fn schedule_put(
    tx: &mut WriteTx,
    name: &str,
    last_run_at: Option<Timestamp>,
    next_run_at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO job_schedules (name, last_run_at, next_run_at) VALUES ($1, $2, $3) \
         ON CONFLICT (name) DO UPDATE SET last_run_at = excluded.last_run_at, \
         next_run_at = excluded.next_run_at",
    )
    .bind(name)
    .bind(last_run_at)
    .bind(next_run_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Forgets the schedules whose names are not in `keep` (tasks that no longer exist).
pub async fn schedule_retain(tx: &mut WriteTx, keep: &[&str]) -> Result<(), StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("DELETE FROM job_schedules WHERE name NOT IN (");
    let mut list = query.separated(", ");
    for name in keep {
        list.push_bind(*name);
    }
    list.push_unseparated(")");
    // `NOT IN ()` is not valid in every SQL dialect: with nothing to keep, delete everything.
    if keep.is_empty() {
        sqlx::query("DELETE FROM job_schedules").execute(tx).await?;
    } else {
        query.build().execute(tx).await?;
    }
    Ok(())
}
