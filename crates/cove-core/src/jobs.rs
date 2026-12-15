//! Background jobs as the services see them (E01.11): queueing, and the administrators' view.
//!
//! - **Queueing.** A service queues a job inside its unit of work with `uow.enqueue(&NewJob::new("mail.send")
//!   .payload(&mail)?)`: the job is a row in the same transaction as the change that causes it, so it exists
//!   exactly when the change committed. [`enqueue`] is the form for code without a unit of work (a job
//!   handler that queues a follow-up). The handlers, the workers and the scheduler are in `cove-jobs`;
//!   `docs/dev/jobs.md` describes both sides.
//! - **Inspection.** [`list_jobs`], [`job_counts`], [`retry_job`] and [`delete_job`]: administrators and
//!   `System` only (a token needs `read:admin`, and `write:admin` to change).

use cove_store::jobs as store;
pub use cove_store::jobs::{DEFAULT_MAX_ATTEMPTS, Enqueued, NewJob};
use cove_store::{StoreError, Timestamp};

use crate::Access;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::instance::administer;
use crate::page::{Cursor, Page, PageRequest};
use crate::security_log::{NewEntry, kinds};

/// Where a job is in its life. A job that succeeds is deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Waiting for its time, or for a worker.
    Pending,
    /// A worker holds it.
    Running,
    /// Failed for good (no attempts left, or a permanent error); kept for inspection.
    Dead,
}

impl JobState {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Pending => "pending",
            JobState::Running => "running",
            JobState::Dead => "dead",
        }
    }

    fn parse(text: &str) -> JobState {
        match text {
            "running" => JobState::Running,
            "dead" => JobState::Dead,
            _ => JobState::Pending,
        }
    }
}

/// A job, as an administrator sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobInfo {
    /// The id.
    pub id: i64,
    /// The name of its handler.
    pub name: String,
    /// The state.
    pub state: JobState,
    /// Higher runs first.
    pub priority: i64,
    /// Not run before this time.
    pub run_at: Timestamp,
    /// Attempts started so far.
    pub attempts: i64,
    /// Attempts allowed.
    pub max_attempts: i64,
    /// The unique key, if it has one.
    pub unique_key: Option<String>,
    /// The error of the last failed attempt.
    pub last_error: Option<String>,
    /// The payload (JSON text; may name people, so it is data).
    pub payload: String,
    /// When it was queued.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

impl From<store::JobRow> for JobInfo {
    fn from(row: store::JobRow) -> Self {
        JobInfo {
            id: row.id,
            name: row.name,
            state: JobState::parse(&row.state),
            priority: row.priority,
            run_at: row.run_at,
            attempts: row.attempts,
            max_attempts: row.max_attempts,
            unique_key: row.unique_key,
            last_error: row.last_error,
            payload: row.payload,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// Which jobs [`list_jobs`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobQuery {
    /// Only this state.
    pub state: Option<JobState>,
    /// Only jobs of this handler.
    pub name: Option<String>,
}

/// How many jobs there are of one name in one state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobCount {
    /// The handler name.
    pub name: String,
    /// The state.
    pub state: JobState,
    /// The number of jobs.
    pub count: u64,
}

const LIST: &str = "jobs";

/// Queues a job in a transaction of its own. Internal, for code outside a unit of work (a handler that
/// queues a follow-up): `System` only.
///
/// Errors: `Forbidden` for any actor but `System`; `Internal` when the database fails.
pub async fn enqueue(ctx: &Ctx, actor: &Actor, job: &NewJob) -> Result<Enqueued, Error> {
    if !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    let mut uow = ctx.write(actor).await?;
    let queued = uow.enqueue(job).await?;
    uow.commit().await?;
    Ok(queued)
}

/// Jobs, newest first, one page at a time. Administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_jobs(
    ctx: &Ctx,
    actor: &Actor,
    query: JobQuery,
    page: PageRequest,
) -> Result<Page<JobInfo>, Error> {
    administer(actor, Access::Read)?;
    let before: Option<i64> = page.cursor.as_ref().map(|c| c.decode(LIST)).transpose()?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        &store::ListJobs {
            state: query.state.map(JobState::as_str),
            name: query.name.as_deref(),
            before_id: before,
            limit: limit + 1,
        },
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LIST, &row.id),
        JobInfo::from,
    ))
}

/// The number of jobs by handler and state: the metrics of the queue. Administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn job_counts(ctx: &Ctx, actor: &Actor) -> Result<Vec<JobCount>, Error> {
    administer(actor, Access::Read)?;
    Ok(store::counts(ctx.store().reader())
        .await?
        .into_iter()
        .map(|row| JobCount {
            name: row.name,
            state: JobState::parse(&row.state),
            count: u64::try_from(row.count).unwrap_or(0),
        })
        .collect())
}

/// One job. Administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn get_job(ctx: &Ctx, actor: &Actor, id: i64) -> Result<JobInfo, Error> {
    administer(actor, Access::Read)?;
    store::get(ctx.store().reader(), id)
        .await?
        .map(JobInfo::from)
        .ok_or(Error::NotFound)
}

/// Makes a dead job pending again with a fresh set of attempts; it runs at once. Administrators and
/// `System` (a token needs `write:admin`).
///
/// Errors: `Unauthenticated`, `Forbidden`; `NotFound` (no such job, or it is not dead); `Conflict`
/// `already_exists` (a job with the same unique key is queued now).
pub async fn retry_job(ctx: &Ctx, actor: &Actor, id: i64) -> Result<JobInfo, Error> {
    administer(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    match store::retry_dead(uow.tx(), id, now).await {
        Ok(true) => {}
        Ok(false) => return Err(Error::NotFound),
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::ALREADY_EXISTS)),
        Err(error) => return Err(error.into()),
    }
    let row = store::get(uow.tx(), id).await?.ok_or(Error::NotFound)?;
    uow.audit(
        NewEntry::new(kinds::JOB_RETRIED)
            .detail("job_id", id)
            .detail("name", row.name.as_str()),
    );
    uow.commit().await?;
    Ok(row.into())
}

/// Deletes a job that is not running (a pending or a dead one). Administrators and `System` (a token
/// needs `write:admin`).
///
/// Errors: `Unauthenticated`, `Forbidden`; `NotFound` (no such job); `Conflict` `current_version` (it is
/// running now).
pub async fn delete_job(ctx: &Ctx, actor: &Actor, id: i64) -> Result<(), Error> {
    administer(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    let Some(row) = store::get(uow.tx(), id).await? else {
        return Err(Error::NotFound);
    };
    if row.state == "running" {
        return Err(Error::conflict(codes::CURRENT_VERSION));
    }
    store::delete(uow.tx(), id).await?;
    uow.audit(
        NewEntry::new(kinds::JOB_DELETED)
            .detail("job_id", id)
            .detail("name", row.name.as_str()),
    );
    uow.commit().await?;
    Ok(())
}
