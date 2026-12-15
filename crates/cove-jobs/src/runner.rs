//! The worker pool and the scheduler task.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cove_store::jobs::{self, JobCount, JobRow};
use cove_store::{Store, StoreError, Timestamp};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinHandle};

use crate::registry::{Handler, Job, JobError, Registry};
use crate::scheduler::{self, Schedule};

/// The built-in job that deletes dead jobs after `dead_retention`.
const PURGE_DEAD: &str = "jobs.purge_dead";

/// Where the runner reads the time (the services' clock in the server; tests move it by hand).
pub type NowFn = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// How the runner behaves.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Options {
    /// Jobs that run at the same time. 0 starts no workers (jobs are queued and the scheduler runs, but
    /// nothing executes: for a node that only enqueues).
    pub workers: usize,
    /// How long [`Runner::stop`] waits for running jobs before it interrupts them.
    pub shutdown_grace: Duration,
    /// How often an idle worker looks for work (a cheap read), and the scheduler for due tasks.
    pub poll_interval: Duration,
    /// How long a worker holds a job before another may take it. Running jobs renew it every third of it.
    pub lease: Duration,
    /// The wait after the first failed attempt; it doubles with every further one.
    pub backoff_base: Duration,
    /// The longest wait between attempts.
    pub backoff_max: Duration,
    /// How long dead jobs are kept (0 keeps them until someone deletes them).
    pub dead_retention: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            workers: 4,
            shutdown_grace: Duration::from_secs(30),
            poll_interval: Duration::from_secs(1),
            lease: Duration::from_secs(300),
            backoff_base: Duration::from_secs(10),
            backoff_max: Duration::from_secs(3600),
            dead_retention: Duration::from_secs(30 * 24 * 3600),
        }
    }
}

impl Options {
    /// The wait before the attempt after attempt number `attempt` (from 1): `backoff_base` doubled for each
    /// earlier failure, at most `backoff_max`, with a random spread of plus or minus a fifth.
    pub fn backoff(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(32);
        let exact = self
            .backoff_base
            .saturating_mul(1u32.checked_shl(doublings).unwrap_or(u32::MAX))
            .min(self.backoff_max);
        // 80 % to 120 %.
        let spread = random_below(exact / 5 * 2);
        (exact - exact / 5 + spread).min(self.backoff_max)
    }
}

/// Counters of what this runner did since it started (the counts by state are in [`stats`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    /// Attempts started.
    pub started: u64,
    /// Attempts that succeeded.
    pub succeeded: u64,
    /// Attempts that failed and were scheduled again.
    pub retried: u64,
    /// Jobs parked as dead.
    pub dead: u64,
    /// Handlers that panicked (also counted as retried or dead).
    pub panicked: u64,
}

#[derive(Default)]
struct Counters {
    started: AtomicU64,
    succeeded: AtomicU64,
    retried: AtomicU64,
    dead: AtomicU64,
    panicked: AtomicU64,
}

/// What [`Runner::stop`] found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StopReport {
    /// Jobs still running when the grace period ended; they were interrupted and are pending again.
    pub interrupted: u64,
}

/// The counts of jobs by name and state, read from the database.
pub async fn stats(store: &Store) -> Result<Vec<JobCount>, StoreError> {
    jobs::counts(store.reader()).await
}

struct Shared<C> {
    store: Store,
    app: C,
    registry: Registry<C>,
    now: NowFn,
    options: Options,
    owner: String,
    counters: Counters,
}

/// A running worker pool and scheduler. Stop it with [`Runner::stop`].
pub struct Runner<C> {
    shared: Arc<Shared<C>>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl<C> fmt::Debug for Runner<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runner")
            .field("owner", &self.shared.owner)
            .field("workers", &self.shared.options.workers)
            .finish_non_exhaustive()
    }
}

impl<C: Clone + Send + Sync + 'static> Runner<C> {
    /// Starts the workers and the scheduler.
    ///
    /// First, jobs a previous process left `running` are made pending again (the data directory lock
    /// allows one server, so they are nobody's). `schedules` are the periodic tasks; stored schedules of
    /// tasks not in the list are forgotten. `now` is the clock.
    pub async fn start(
        store: Store,
        app: C,
        registry: Registry<C>,
        mut schedules: Vec<Schedule>,
        now: NowFn,
        options: Options,
    ) -> Result<Self, StoreError> {
        let mut tx = store.write().await?;
        let recovered = jobs::recover_running(&mut tx, now()).await?;
        tx.commit().await?;
        if recovered > 0 {
            tracing::info!(
                recovered,
                "jobs interrupted by the last shutdown are pending again"
            );
        }
        if !options.dead_retention.is_zero() {
            schedules.push(Schedule::every(
                jobs::NewJob::new(PURGE_DEAD).max_attempts(1),
                Duration::from_secs(24 * 3600),
            ));
        }
        scheduler::retain(&store, &schedules).await?;

        let mut id = [0u8; 8];
        getrandom::fill(&mut id).map_err(|_| StoreError::Closed)?;
        let owner = format!(
            "runner-{}",
            id.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        let workers = options.workers;
        let shared = Arc::new(Shared {
            store,
            app,
            registry,
            now,
            options,
            owner,
            counters: Counters::default(),
        });
        let (stop, stopped) = watch::channel(false);
        let mut tasks = Vec::new();
        for _ in 0..workers {
            tasks.push(tokio::spawn(cove_store::background(worker(
                Arc::clone(&shared),
                stopped.clone(),
            ))));
        }
        tasks.push(tokio::spawn(cove_store::background(schedule_loop(
            Arc::clone(&shared),
            schedules,
            stopped,
        ))));
        Ok(Runner { shared, stop, tasks })
    }

    /// What this runner did since it started.
    pub fn metrics(&self) -> Metrics {
        let c = &self.shared.counters;
        Metrics {
            started: c.started.load(Ordering::Relaxed),
            succeeded: c.succeeded.load(Ordering::Relaxed),
            retried: c.retried.load(Ordering::Relaxed),
            dead: c.dead.load(Ordering::Relaxed),
            panicked: c.panicked.load(Ordering::Relaxed),
        }
    }

    /// Stops taking jobs and waits for the running ones for at most `shutdown_grace`. What is still running
    /// then is interrupted and made pending again (the interrupted attempt does not count).
    pub async fn stop(mut self) -> StopReport {
        let _ = self.stop.send(true);
        let grace = self.shared.options.shutdown_grace;
        let aborts: Vec<AbortHandle> = self.tasks.iter().map(JoinHandle::abort_handle).collect();
        let waiting = async {
            for task in &mut self.tasks {
                let _ = task.await;
            }
        };
        let mut report = StopReport::default();
        if tokio::time::timeout(grace, waiting).await.is_err() {
            for abort in &aborts {
                abort.abort();
            }
            // The aborted workers drop their handler tasks, which stops them; give that a moment.
            tokio::task::yield_now().await;
            let now = (self.shared.now)();
            let released = async {
                let mut tx = self.shared.store.write().await?;
                let released = jobs::release_owner(&mut tx, &self.shared.owner, now).await?;
                tx.commit().await?;
                Ok::<_, StoreError>(released)
            }
            .await;
            match released {
                Ok(count) => report.interrupted = count,
                Err(error) => tracing::warn!(%error, "cannot give back the interrupted jobs"),
            }
            tracing::warn!(
                interrupted = report.interrupted,
                "jobs were still running at the end of the grace period"
            );
        }
        report
    }
}

impl<C> Drop for Runner<C> {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn schedule_loop<C: Clone + Send + Sync + 'static>(
    shared: Arc<Shared<C>>,
    schedules: Vec<Schedule>,
    mut stopped: watch::Receiver<bool>,
) {
    loop {
        match scheduler::tick(&shared.store, &schedules, (shared.now)()).await {
            Ok(queued) if queued > 0 => tracing::debug!(queued, "scheduled jobs queued"),
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "the job scheduler failed"),
        }
        if sleep_or_stop(shared.options.poll_interval, &mut stopped).await {
            return;
        }
    }
}

/// Sleeps; `true` when the runner is being stopped.
async fn sleep_or_stop(wait: Duration, stopped: &mut watch::Receiver<bool>) -> bool {
    if *stopped.borrow() {
        return true;
    }
    tokio::select! {
        () = tokio::time::sleep(wait) => *stopped.borrow(),
        _ = stopped.changed() => true,
    }
}

async fn worker<C: Clone + Send + Sync + 'static>(
    shared: Arc<Shared<C>>,
    mut stopped: watch::Receiver<bool>,
) {
    loop {
        if *stopped.borrow() {
            return;
        }
        match claim(&shared).await {
            Ok(Some(row)) => run_job(&shared, row).await,
            Ok(None) => {
                if sleep_or_stop(shared.options.poll_interval, &mut stopped).await {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "a job worker cannot take a job");
                if sleep_or_stop(shared.options.poll_interval, &mut stopped).await {
                    return;
                }
            }
        }
    }
}

async fn claim<C>(shared: &Shared<C>) -> Result<Option<JobRow>, StoreError> {
    let now = (shared.now)();
    if !jobs::due_exists(shared.store.reader(), now).await? {
        return Ok(None);
    }
    let until = now.checked_add(shared.options.lease).unwrap_or(now);
    let mut tx = shared.store.write().await?;
    let row = jobs::claim(&mut tx, &shared.owner, now, until).await?;
    tx.commit().await?;
    Ok(row)
}

/// Aborts the handler task when dropped (a worker aborted at shutdown takes its handler with it).
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn run_job<C: Clone + Send + Sync + 'static>(shared: &Shared<C>, row: JobRow) {
    shared.counters.started.fetch_add(1, Ordering::Relaxed);
    let job = Job {
        id: row.id,
        name: row.name.clone(),
        payload: row.payload.clone(),
        attempt: u32::try_from(row.attempts).unwrap_or(u32::MAX),
        max_attempts: u32::try_from(row.max_attempts).unwrap_or(u32::MAX),
    };
    let outcome = if row.name == PURGE_DEAD {
        purge_dead(shared).await
    } else if let Some(handler) = shared.registry.get(&row.name) {
        run_handler(shared, handler, job.clone()).await
    } else {
        Err(JobError::permanent(format!(
            "no handler is registered for {}",
            row.name
        )))
    };
    let now = (shared.now)();
    let recorded = match outcome {
        Ok(()) => {
            shared.counters.succeeded.fetch_add(1, Ordering::Relaxed);
            finish(shared, row.id, |tx, owner| {
                Box::pin(async move { jobs::complete(tx, row.id, owner).await })
            })
            .await
        }
        Err(JobError::Retryable { message, after }) if !job.is_last_attempt() => {
            let wait = after.unwrap_or_else(|| shared.options.backoff(job.attempt));
            let at = now.checked_add(wait).unwrap_or(now);
            tracing::warn!(job = %job.name, id = job.id, attempt = job.attempt, error = %message,
                retry_in_secs = wait.as_secs(), "job failed, will be retried");
            shared.counters.retried.fetch_add(1, Ordering::Relaxed);
            finish(shared, row.id, |tx, owner| {
                Box::pin(async move { jobs::reschedule(tx, row.id, owner, at, &message, now).await })
            })
            .await
        }
        Err(JobError::Retryable { message, .. } | JobError::Permanent { message }) => {
            tracing::error!(job = %job.name, id = job.id, attempt = job.attempt, error = %message,
                "job failed for good, kept as dead");
            shared.counters.dead.fetch_add(1, Ordering::Relaxed);
            finish(shared, row.id, |tx, owner| {
                Box::pin(async move { jobs::bury(tx, row.id, owner, &message, now).await })
            })
            .await
        }
    };
    if let Err(error) = recorded {
        // The lease will run out and the job is taken again.
        tracing::error!(%error, id = row.id, "cannot record the outcome of a job");
    }
}

type StoreFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, StoreError>> + Send + 'a>>;

async fn finish<C>(
    shared: &Shared<C>,
    id: i64,
    write: impl for<'a> FnOnce(&'a mut cove_store::WriteTx, &'a str) -> StoreFuture<'a>,
) -> Result<(), StoreError> {
    let mut tx = shared.store.write().await?;
    let held = write(&mut tx, &shared.owner).await?;
    tx.commit().await?;
    if !held {
        tracing::warn!(
            id,
            "a job finished after its lease had been taken over; the outcome is dropped"
        );
    }
    Ok(())
}

/// Runs the handler on its own task (so a panic is caught and a stuck handler can be aborted) and renews
/// the lease while it runs.
async fn run_handler<C: Clone + Send + Sync + 'static>(
    shared: &Shared<C>,
    handler: Handler<C>,
    job: Job,
) -> Result<(), JobError> {
    let id = job.id;
    let mut task = tokio::spawn(cove_store::background(handler(shared.app.clone(), job)));
    let _guard = AbortOnDrop(task.abort_handle());
    let renew_every = (shared.options.lease / 3).max(Duration::from_millis(10));
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + renew_every, renew_every);
    loop {
        tokio::select! {
            joined = &mut task => {
                return match joined {
                    Ok(result) => result,
                    Err(error) => {
                        shared.counters.panicked.fetch_add(1, Ordering::Relaxed);
                        Err(JobError::retryable(if error.is_panic() {
                            "the handler panicked"
                        } else {
                            "the handler was cancelled"
                        }))
                    }
                };
            }
            _ = ticker.tick() => {
                let now = (shared.now)();
                let until = now.checked_add(shared.options.lease).unwrap_or(now);
                let renewed = async {
                    let mut tx = shared.store.write().await?;
                    let held = jobs::renew(&mut tx, id, &shared.owner, until).await?;
                    tx.commit().await?;
                    Ok::<_, StoreError>(held)
                }.await;
                match renewed {
                    Ok(true) => {}
                    Ok(false) => tracing::warn!(id, "the lease of a running job was taken over"),
                    Err(error) => tracing::warn!(%error, id, "cannot renew the lease of a running job"),
                }
            }
        }
    }
}

async fn purge_dead<C>(shared: &Shared<C>) -> Result<(), JobError> {
    let retention = shared.options.dead_retention;
    let now = (shared.now)();
    let cutoff = now.checked_sub(retention).unwrap_or(Timestamp::UNIX_EPOCH);
    let purged = async {
        let mut tx = shared.store.write().await?;
        let purged = jobs::purge_dead_before(&mut tx, cutoff).await?;
        tx.commit().await?;
        Ok::<_, StoreError>(purged)
    }
    .await
    .map_err(JobError::retryable)?;
    if purged > 0 {
        tracing::info!(purged, "dead jobs past their retention deleted");
    }
    Ok(())
}

/// A random duration in `0..=max`.
pub(crate) fn random_below(max: Duration) -> Duration {
    let millis = u64::try_from(max.as_millis()).unwrap_or(u64::MAX);
    if millis == 0 {
        return Duration::ZERO;
    }
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return Duration::ZERO;
    }
    Duration::from_millis(u64::from_le_bytes(bytes) % (millis + 1))
}
