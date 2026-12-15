//! Periodic tasks: the scheduler queues a job for each task when it is due, and remembers the times in
//! the database, so a restart neither forgets nor repeats a run.

use std::time::Duration;

use cove_store::jobs::{self, NewJob};
use cove_store::{Store, StoreError, Timestamp};

/// A periodic task: a job queued every `interval`, plus a random delay of up to `jitter` after each run
/// (so tasks and instances do not all fire at the same second).
///
/// The first run is one interval after the task first appears in the database. After downtime a task
/// that is overdue runs once, not once per missed interval. The job is unique, so a run that is still
/// pending or running is not queued again.
#[derive(Clone, Debug)]
pub struct Schedule {
    /// The name of the task (the key of its row in `job_schedules`).
    pub name: String,
    /// The job to queue.
    pub job: NewJob,
    /// Time between two runs.
    pub interval: Duration,
    /// The most random delay added to each interval.
    pub jitter: Duration,
}

impl Schedule {
    /// A task named like the job, every `interval`, with a jitter of a tenth of it.
    pub fn every(job: NewJob, interval: Duration) -> Self {
        Self {
            name: job.name().to_owned(),
            job,
            interval,
            jitter: interval / 10,
        }
    }

    /// With another jitter.
    pub fn jitter(mut self, jitter: Duration) -> Self {
        self.jitter = jitter;
        self
    }

    /// With another task name (when one job name serves several tasks).
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    fn next_after(&self, now: Timestamp) -> Timestamp {
        let jitter = crate::runner::random_below(self.jitter);
        now.checked_add(self.interval + jitter).unwrap_or(now)
    }
}

/// One pass: queues what is due. Returns how many jobs were queued.
pub(crate) async fn tick(store: &Store, schedules: &[Schedule], now: Timestamp) -> Result<u32, StoreError> {
    let mut queued = 0;
    for schedule in schedules {
        // A read first: most passes find nothing due and never take the write lock.
        let known = jobs::schedule_get(store.reader(), &schedule.name).await?;
        if known.is_some_and(|row| row.next_run_at > now) {
            continue;
        }
        let mut tx = store.write().await?;
        let row = jobs::schedule_get(&mut tx, &schedule.name).await?;
        match row {
            None => {
                // New task: first run one interval from now.
                jobs::schedule_put(&mut tx, &schedule.name, None, schedule.next_after(now)).await?;
            }
            Some(row) if row.next_run_at > now => {}
            Some(_) => {
                let job = schedule.job.clone().unique(format!("schedule:{}", schedule.name));
                if matches!(
                    jobs::enqueue(&mut tx, &job, now).await?,
                    jobs::Enqueued::Queued(_)
                ) {
                    queued += 1;
                }
                jobs::schedule_put(&mut tx, &schedule.name, Some(now), schedule.next_after(now)).await?;
            }
        }
        tx.commit().await?;
    }
    Ok(queued)
}

/// Forgets the stored schedules of tasks that no longer exist.
pub(crate) async fn retain(store: &Store, schedules: &[Schedule]) -> Result<(), StoreError> {
    let names: Vec<&str> = schedules.iter().map(|s| s.name.as_str()).collect();
    let mut tx = store.write().await?;
    jobs::schedule_retain(&mut tx, &names).await?;
    tx.commit().await
}
