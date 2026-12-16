//! The system as an administrator sees it (E14.13, E14.12): the dashboard (version, uptime, counts, storage
//! use), the scheduled tasks with "run now", the recent log entries and the settings the operator fixed at
//! start. Administrators and `System` only (a token needs `read:admin`, and `write:admin` to run a task).
//!
//! - The counts and sizes are database queries ([`get_system_overview`]).
//! - A scheduled task is a row of the scheduler's table; "run now" makes it due, and the scheduler queues
//!   its job at its next pass (a few seconds). The task is not run inside the request.
//! - The log entries are the last [`LOG_CAPACITY`] events of level `INFO` and above that the process
//!   logged, kept in a ring in memory ([`LogBuffer`], filled by a `tracing` layer the binary installs).
//!   They are lost at a restart; the log output is the record.
//! - The fixed settings are what the configuration file, the environment and the flags set
//!   ([`FixedSetting`], handed to the context at start with their source); changing them needs a restart.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use cove_store::{Timestamp, system as store};

use crate::Access;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::instance::administer;
use crate::security_log::{NewEntry, kinds};

/// How many log entries the ring keeps.
pub const LOG_CAPACITY: usize = 500;

/// The version of the program.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A value the operator fixed at start, with where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixedSetting {
    /// The dotted key (`http.listen`).
    pub key: String,
    /// The value as text; secrets are shown as `***`.
    pub value: String,
    /// Where it comes from: `default`, `file <path>`, `env <NAME>` or `flag <--name>`.
    pub source: String,
    /// What it does.
    pub description: String,
}

/// The dashboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemOverview {
    /// The version of the program.
    pub version: &'static str,
    /// The name of the instance.
    pub instance_name: String,
    /// When the instance started.
    pub started_at: Timestamp,
    /// Seconds since the start.
    pub uptime_secs: u64,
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
    /// Jobs waiting for their time or a worker.
    pub jobs_pending: u64,
    /// Jobs a worker holds.
    pub jobs_running: u64,
    /// Jobs that failed for good.
    pub jobs_dead: u64,
}

/// The dashboard.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn get_system_overview(ctx: &Ctx, actor: &Actor) -> Result<SystemOverview, Error> {
    administer(actor, Access::Read)?;
    let counts = store::counts(ctx.store()).await?;
    let jobs = crate::jobs::job_counts(ctx, actor).await?;
    let sum = |state: crate::jobs::JobState| {
        jobs.iter()
            .filter(|c| c.state == state)
            .map(|c| c.count)
            .sum::<u64>()
    };
    let now = ctx.now();
    let started = ctx.started_at();
    Ok(SystemOverview {
        version: VERSION,
        instance_name: ctx.instance_name(),
        started_at: started,
        uptime_secs: now
            .as_unix_millis()
            .saturating_sub(started.as_unix_millis())
            .try_into()
            .map(|ms: u64| ms / 1000)
            .unwrap_or(0),
        users: counts.users,
        organizations: counts.organizations,
        repositories: counts.repositories,
        issues: counts.issues,
        repositories_bytes: counts.repositories_bytes,
        database_bytes: counts.database_bytes,
        jobs_pending: sum(crate::jobs::JobState::Pending),
        jobs_running: sum(crate::jobs::JobState::Running),
        jobs_dead: sum(crate::jobs::JobState::Dead),
    })
}

/// A scheduled task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledTask {
    /// The name.
    pub name: String,
    /// The last time the scheduler queued it.
    pub last_run_at: Option<Timestamp>,
    /// When it is queued next.
    pub next_run_at: Timestamp,
}

/// The scheduled tasks, by name.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn list_scheduled_tasks(ctx: &Ctx, actor: &Actor) -> Result<Vec<ScheduledTask>, Error> {
    administer(actor, Access::Read)?;
    Ok(store::schedules(ctx.store().reader())
        .await?
        .into_iter()
        .map(|row| ScheduledTask {
            name: row.name,
            last_run_at: row.last_run_at,
            next_run_at: row.next_run_at,
        })
        .collect())
}

/// Asks for a scheduled task to run now: it is due at once, and the scheduler queues its job at its next
/// pass. Asking again before that changes nothing more.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no such task).
pub async fn run_scheduled_task(ctx: &Ctx, actor: &Actor, name: &str) -> Result<(), Error> {
    administer(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    if !store::schedule_due_now(uow.tx(), name, now).await? {
        return Err(Error::NotFound);
    }
    uow.audit(NewEntry::new(kinds::TASK_RUN_REQUESTED).detail("task", name));
    uow.commit().await?;
    Ok(())
}

/// The settings fixed at start, with their sources, by key.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub fn list_fixed_settings(ctx: &Ctx, actor: &Actor) -> Result<Vec<FixedSetting>, Error> {
    administer(actor, Access::Read)?;
    Ok(ctx.fixed_settings().to_vec())
}

/// The level of a log entry, from the least to the most severe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// Informational.
    Info,
    /// Something is wrong but the work went on.
    Warn,
    /// Something failed.
    Error,
}

impl LogLevel {
    /// The stable name (`info`, `warn`, `error`).
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }

    /// The level named `text`.
    pub fn parse(text: &str) -> Option<LogLevel> {
        match text {
            "info" => Some(LogLevel::Info),
            "warn" => Some(LogLevel::Warn),
            "error" => Some(LogLevel::Error),
            _ => None,
        }
    }
}

/// A log entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// When it was logged.
    pub at: Timestamp,
    /// How severe.
    pub level: LogLevel,
    /// The module that logged it.
    pub target: String,
    /// The message with its fields.
    pub message: String,
}

/// The ring of recent log entries.
#[derive(Debug, Default)]
pub struct LogBuffer {
    entries: Mutex<VecDeque<LogEntry>>,
}

impl LogBuffer {
    /// The ring of the process: the binary's `tracing` layer fills it, the services read it.
    pub fn global() -> &'static LogBuffer {
        static BUFFER: OnceLock<LogBuffer> = OnceLock::new();
        BUFFER.get_or_init(LogBuffer::default)
    }

    /// Adds an entry; the oldest goes when the ring is full.
    pub fn push(&self, entry: LogEntry) {
        if let Ok(mut entries) = self.entries.lock() {
            if entries.len() == LOG_CAPACITY {
                entries.pop_front();
            }
            entries.push_back(entry);
        }
    }

    fn recent(&self, at_least: LogLevel, limit: usize) -> Vec<LogEntry> {
        let Ok(entries) = self.entries.lock() else {
            return Vec::new();
        };
        entries
            .iter()
            .rev()
            .filter(|e| e.level >= at_least)
            .take(limit)
            .cloned()
            .collect()
    }
}

/// The most recent log entries of `at_least` and above, newest first; at most `limit` (1 to
/// [`LOG_CAPACITY`]).
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `limit` (`out_of_range`).
pub fn recent_log_entries(actor: &Actor, at_least: LogLevel, limit: usize) -> Result<Vec<LogEntry>, Error> {
    administer(actor, Access::Read)?;
    if limit == 0 || limit > LOG_CAPACITY {
        return Err(Error::invalid("limit", codes::OUT_OF_RANGE));
    }
    Ok(LogBuffer::global().recent(at_least, limit))
}

/// Whether `actor` administers the instance (reads its administration pages); the pages call it first when
/// the services they use are open to everyone (the lists of users and repositories).
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub fn ensure_administrator(actor: &Actor) -> Result<(), Error> {
    administer(actor, Access::Read)
}

/// Whether the instance can serve: the database answers. For `/readyz`; no actor, it reveals nothing.
///
/// Errors: `Internal` when the database does not answer.
pub async fn ping(ctx: &Ctx) -> Result<(), Error> {
    cove_store::system::ping(ctx.store()).await.map_err(|error| {
        tracing::error!(%error, "the database does not answer");
        Error::Internal
    })
}

/// The numbers of the metrics endpoint (E14.7).
#[derive(Clone, Debug)]
pub struct Metrics {
    /// Seconds since the start.
    pub uptime_secs: u64,
    /// Queries the store has run since the start.
    pub db_queries: u64,
    /// The counters of the git executor.
    pub git: cove_git::ExecutorStats,
    /// Jobs by name and state.
    pub jobs: Vec<crate::jobs::JobCount>,
    /// Tool calls recorded.
    pub tool_calls: u64,
    /// Tool calls that did not end `ok`.
    pub tool_calls_failed: u64,
    /// Repositories.
    pub repositories: u64,
    /// Users.
    pub users: u64,
    /// Bytes of the object storage of all repositories, as last measured.
    pub repositories_bytes: u64,
    /// Bytes of the database.
    pub database_bytes: u64,
}

/// Collects the numbers of the metrics endpoint. Administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn metrics(ctx: &Ctx, actor: &Actor) -> Result<Metrics, Error> {
    administer(actor, Access::Read)?;
    let counts = store::counts(ctx.store()).await?;
    let (tool_calls, tool_calls_failed) = store::tool_call_counts(ctx.store()).await?;
    let uptime_ms = ctx
        .now()
        .as_unix_millis()
        .saturating_sub(ctx.started_at().as_unix_millis());
    Ok(Metrics {
        uptime_secs: u64::try_from(uptime_ms).unwrap_or(0) / 1000,
        db_queries: ctx.store().query_total(),
        git: ctx.git_stats(),
        jobs: crate::jobs::job_counts(ctx, actor).await?,
        tool_calls,
        tool_calls_failed,
        repositories: counts.repositories,
        users: counts.users,
        repositories_bytes: counts.repositories_bytes,
        database_bytes: counts.database_bytes,
    })
}
