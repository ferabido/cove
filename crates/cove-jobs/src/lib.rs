//! Persistent job queue, workers and scheduler (E01.11; docs/dev/jobs.md).
//!
//! - The queue is the `jobs` table of the database. A job has a name, a JSON payload, a priority, a
//!   `run_at` time (delayed jobs), an optional unique key, attempts and a lease. Queue it with
//!   [`NewJob`] and [`enqueue`] inside the transaction of the change that causes it (services use
//!   `UnitOfWork::enqueue`), or with [`enqueue_now`] on its own.
//! - Handlers are plain async functions registered by name on a [`Registry`]; they get the application
//!   context and the [`Job`] and return `Ok`, a retryable or a permanent [`JobError`].
//! - [`Runner::start`] runs a pool of workers and the scheduler of periodic [`Schedule`]s; [`Runner::stop`]
//!   waits for running jobs (with a limit).
//!
//! This crate is generic over the application context `C` (the services' `Ctx` in the server), so it
//! depends on `cove-store` only.

mod registry;
mod runner;
mod scheduler;

pub use cove_store::jobs::{DEFAULT_MAX_ATTEMPTS, Enqueued, JobCount, JobRow, ListJobs, NewJob, enqueue};
pub use registry::{Job, JobError, Registry};
pub use runner::{Metrics, NowFn, Options, Runner, StopReport, stats};
pub use scheduler::Schedule;

use cove_store::{Store, StoreError, Timestamp};

/// Queues a job in a transaction of its own (for code outside a unit of work; inside one, use
/// [`enqueue`] on its transaction so the job and the change commit together).
pub async fn enqueue_now(store: &Store, job: &NewJob, now: Timestamp) -> Result<Enqueued, StoreError> {
    let mut tx = store.write().await?;
    let queued = enqueue(&mut tx, job, now).await?;
    tx.commit().await?;
    Ok(queued)
}
