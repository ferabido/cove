//! The bridge between the async server and the synchronous library (docs/dev/git.md, "The executor").
//!
//! A call waits for a permit of a semaphore (the bound on library calls in flight), then runs on
//! tokio's blocking pool. Its [`Deadline`] covers both: the wait for a permit and the run. When the
//! deadline passes, the call's [`ferabido::Cancel`] token is cancelled and the caller gets
//! [`GitError::DeadlineExceeded`] at once; the library call stops at its next check and only then gives
//! its permit back, so the bound holds for the work really running. Dropping the call's future (the
//! client went away) cancels the token too.

use std::panic::resume_unwind;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use ferabido::Cancel;
use tokio::sync::{Semaphore, TryAcquireError};
use tokio::time::Instant;
use tracing::Instrument;

use crate::cache::{CacheStats, RepoCache};
use crate::{GitError, RepoKey};

/// When a call must be done: a point in time. Built from a timeout (`Duration`, counted from now) or an
/// instant (the deadline of the request a service is answering).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Deadline(Instant);

impl Deadline {
    /// `timeout` from now.
    #[must_use]
    pub fn after(timeout: Duration) -> Deadline {
        let now = Instant::now();
        // A timeout too large to add is as good as none: thirty years.
        Deadline(
            now.checked_add(timeout)
                .unwrap_or_else(|| now + Duration::from_secs(30 * 365 * 24 * 3600)),
        )
    }

    /// At `instant`.
    #[must_use]
    pub fn at(instant: std::time::Instant) -> Deadline {
        Deadline(Instant::from_std(instant))
    }

    /// The deadline as an instant.
    #[must_use]
    pub fn instant(self) -> std::time::Instant {
        self.0.into_std()
    }

    /// The time left; zero once the deadline has passed.
    #[must_use]
    pub fn remaining(self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn is_past(self) -> bool {
        Instant::now() >= self.0
    }
}

impl From<Duration> for Deadline {
    fn from(timeout: Duration) -> Deadline {
        Deadline::after(timeout)
    }
}

impl From<std::time::Instant> for Deadline {
    fn from(instant: std::time::Instant) -> Deadline {
        Deadline::at(instant)
    }
}

/// Settings of a [`GitExecutor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorOptions {
    max_in_flight: usize,
    cache_capacity: usize,
    max_concurrent_packs: usize,
    max_push_bytes: u64,
}

/// The default limit of one push: 2 GiB.
pub const DEFAULT_MAX_PUSH_BYTES: u64 = 2 * 1024 * 1024 * 1024;

impl Default for ExecutorOptions {
    /// Twice the number of processors in flight (library calls mix computing and reading files), 256
    /// cached handles.
    fn default() -> ExecutorOptions {
        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        ExecutorOptions {
            max_in_flight: cpus * 2,
            cache_capacity: 256,
            max_concurrent_packs: cpus,
            max_push_bytes: DEFAULT_MAX_PUSH_BYTES,
        }
    }
}

impl ExecutorOptions {
    /// The default settings.
    #[must_use]
    pub fn new() -> ExecutorOptions {
        ExecutorOptions::default()
    }

    /// At most `n` library calls run at the same time (at least one); more wait for a permit.
    #[must_use]
    pub fn max_in_flight(mut self, n: usize) -> ExecutorOptions {
        self.max_in_flight = n.max(1);
        self
    }

    /// At most `n` fetches generate a pack at the same time (at least one; the serving lane, separate from
    /// `max_in_flight`). Default: the number of processors.
    #[must_use]
    pub fn max_concurrent_packs(mut self, n: usize) -> ExecutorOptions {
        self.max_concurrent_packs = n.max(1);
        self
    }

    /// A push may send at most `bytes` (the repository setting `receive.maxInputSize` of every handle the
    /// executor opens; 0: no limit). Default: [`DEFAULT_MAX_PUSH_BYTES`].
    #[must_use]
    pub fn max_push_bytes(mut self, bytes: u64) -> ExecutorOptions {
        self.max_push_bytes = bytes;
        self
    }

    /// At most `n` open repository handles are cached (at least one).
    #[must_use]
    pub fn cache_capacity(mut self, n: usize) -> ExecutorOptions {
        self.cache_capacity = n.max(1);
        self
    }
}

/// A snapshot of the executor's counters ([`GitExecutor::stats`]), for the metrics endpoint (M09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExecutorStats {
    /// Calls started.
    pub calls: u64,
    /// Library calls running now (holding a permit on the blocking pool).
    pub in_flight: usize,
    /// The most library calls that ran at the same time.
    pub peak_in_flight: usize,
    /// The bound on library calls in flight.
    pub max_in_flight: usize,
    /// Calls that found no free permit and waited for one.
    pub permit_waits: u64,
    /// Calls that ended with [`GitError::DeadlineExceeded`].
    pub deadline_exceeded: u64,
    /// Calls whose caller dropped the future before the result (the token was cancelled).
    pub abandoned: u64,
    /// The repository cache.
    pub cache: CacheStats,
}

/// Runs library calls on tokio's blocking pool, bounded, with deadlines, on cached repository handles.
///
/// Cheap to clone; clones share the permits, the cache and the counters. Create one per instance. Its
/// calls (`with_repo`, `run`) take closures over `ferabido` types and are private to this crate; the forge
/// uses the typed operations of [`RepoStorage`](crate::RepoStorage), which run on it.
///
/// ```no_run
/// # async fn example(data: &std::path::Path) -> Result<(), cove_git::GitError> {
/// use std::time::Duration;
/// use cove_git::{ExecutorOptions, GitExecutor, RepoStorage};
///
/// let git = GitExecutor::new(ExecutorOptions::default());
/// let storage = RepoStorage::new(git, data.join("repos"), data.join("trash"));
/// let facts = storage.facts(42, Duration::from_secs(2)).await?;
/// # let _ = facts;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct GitExecutor {
    inner: Arc<Inner>,
}

struct Inner {
    permits: Arc<Semaphore>,
    max_in_flight: usize,
    cache: Arc<RepoCache>,
    max_push_bytes: u64,
    counters: Counters,
    lane: Arc<crate::serve::Lane>,
}

#[derive(Default)]
struct Counters {
    calls: AtomicU64,
    in_flight: AtomicUsize,
    peak_in_flight: AtomicUsize,
    permit_waits: AtomicU64,
    deadline_exceeded: AtomicU64,
    abandoned: AtomicU64,
}

impl std::fmt::Debug for GitExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitExecutor")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Default for GitExecutor {
    fn default() -> GitExecutor {
        GitExecutor::new(ExecutorOptions::default())
    }
}

impl GitExecutor {
    /// An executor with `options`. Needs no runtime until the first call.
    #[must_use]
    pub fn new(options: ExecutorOptions) -> GitExecutor {
        GitExecutor {
            inner: Arc::new(Inner {
                permits: Arc::new(Semaphore::new(options.max_in_flight)),
                max_in_flight: options.max_in_flight,
                cache: Arc::new(
                    RepoCache::new(options.cache_capacity).with_max_push_bytes(options.max_push_bytes),
                ),
                max_push_bytes: options.max_push_bytes,
                counters: Counters::default(),
                lane: Arc::new(crate::serve::Lane::new(options.max_concurrent_packs)),
            }),
        }
    }

    /// Runs `job` on the blocking pool with the handle of repository `key` at `path` (opened isolated on
    /// the first call and cached). `op` names the operation in the tracing span (`"log"`, `"head"`).
    ///
    /// The job gets the call's [`ferabido::Cancel`] token and must hand it to every long library call
    /// (`LogOptions::cancel`, ...), so the deadline can stop it.
    ///
    /// # Errors
    /// [`GitError::NotFound`] when there is no repository at `path`, [`GitError::DeadlineExceeded`] when
    /// `deadline` passes first, [`GitError::Closed`] after [`GitExecutor::close`], and whatever `job`
    /// returns.
    ///
    /// # Panics
    /// A panic of `job` is resumed in the caller.
    pub(crate) async fn with_repo<T, F>(
        &self,
        key: impl Into<RepoKey>,
        path: impl Into<PathBuf>,
        op: &'static str,
        deadline: impl Into<Deadline>,
        job: F,
    ) -> Result<T, GitError>
    where
        F: FnOnce(&ferabido::Repository, &Cancel) -> Result<T, GitError> + Send + 'static,
        T: Send + 'static,
    {
        let key = key.into();
        let path = path.into();
        let cache = Arc::clone(&self.inner.cache);
        self.call(op, Some(key), deadline.into(), move |cancel| {
            let repo = cache.get(key, &path)?;
            job(&repo, cancel)
        })
        .await
    }

    /// Runs `job` on the blocking pool without a cached handle: for calls that create a repository or
    /// open one on their own. Bounded, timed and cancelled like [`GitExecutor::with_repo`].
    ///
    /// # Errors
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`], and whatever `job` returns.
    ///
    /// # Panics
    /// A panic of `job` is resumed in the caller.
    pub(crate) async fn run<T, F>(
        &self,
        op: &'static str,
        deadline: impl Into<Deadline>,
        job: F,
    ) -> Result<T, GitError>
    where
        F: FnOnce(&Cancel) -> Result<T, GitError> + Send + 'static,
        T: Send + 'static,
    {
        self.call(op, None, deadline.into(), job).await
    }

    pub(crate) fn cache_arc(&self) -> &Arc<RepoCache> {
        &self.inner.cache
    }

    /// The cache of repository handles.
    #[must_use]
    pub fn cache(&self) -> &RepoCache {
        &self.inner.cache
    }

    /// Forgets the cached handle of repository `key` ([`RepoCache::evict`]). Returns whether there was
    /// one.
    pub fn evict(&self, key: impl Into<RepoKey>) -> bool {
        self.inner.cache.evict(key)
    }

    /// Refuses new calls with [`GitError::Closed`]; calls already waiting for a permit get it too, calls
    /// running finish. For the shutdown of the instance.
    pub fn close(&self) {
        self.inner.permits.close();
        self.inner.lane.close();
    }

    /// The limit of one push, as configured.
    pub(crate) fn max_push_bytes(&self) -> u64 {
        self.inner.max_push_bytes
    }

    /// The serving lane (fetches), with its own bound.
    pub(crate) fn lane(&self) -> &Arc<crate::serve::Lane> {
        &self.inner.lane
    }

    /// The counters of the serving lane.
    #[must_use]
    pub fn serve_stats(&self) -> crate::serve::ServeStats {
        self.inner.lane.stats()
    }

    /// The counters now.
    #[must_use]
    pub fn stats(&self) -> ExecutorStats {
        let c = &self.inner.counters;
        ExecutorStats {
            calls: c.calls.load(Ordering::Relaxed),
            in_flight: c.in_flight.load(Ordering::Relaxed),
            peak_in_flight: c.peak_in_flight.load(Ordering::Relaxed),
            max_in_flight: self.inner.max_in_flight,
            permit_waits: c.permit_waits.load(Ordering::Relaxed),
            deadline_exceeded: c.deadline_exceeded.load(Ordering::Relaxed),
            abandoned: c.abandoned.load(Ordering::Relaxed),
            cache: self.inner.cache.stats(),
        }
    }

    /// One call in its tracing span: `git` with the operation and the repository id.
    async fn call<T, F>(
        &self,
        op: &'static str,
        key: Option<RepoKey>,
        deadline: Deadline,
        job: F,
    ) -> Result<T, GitError>
    where
        F: FnOnce(&Cancel) -> Result<T, GitError> + Send + 'static,
        T: Send + 'static,
    {
        let span = tracing::info_span!("git", op, repo = tracing::field::Empty);
        if let Some(RepoKey(id)) = key {
            span.record("repo", id);
        }
        let started = Instant::now();
        let result = self
            .execute(deadline, job, span.clone())
            .instrument(span.clone())
            .await;
        let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        match &result {
            Ok(_) => tracing::debug!(parent: &span, elapsed_us, "git call done"),
            Err(e) => tracing::debug!(parent: &span, elapsed_us, error = %e, "git call failed"),
        }
        result
    }

    /// Permit, blocking job, deadline.
    async fn execute<T, F>(&self, deadline: Deadline, job: F, span: tracing::Span) -> Result<T, GitError>
    where
        F: FnOnce(&Cancel) -> Result<T, GitError> + Send + 'static,
        T: Send + 'static,
    {
        let inner = &self.inner;
        inner.counters.calls.fetch_add(1, Ordering::Relaxed);
        let cancel = Cancel::new();
        // Cancels the token if this future is dropped before it is done.
        let mut abandon = AbandonGuard {
            cancel: Some(cancel.clone()),
            counters: &inner.counters,
        };

        if deadline.is_past() {
            abandon.disarm();
            return Err(self.deadline_exceeded());
        }
        let permit = match Arc::clone(&inner.permits).try_acquire_owned() {
            Ok(permit) => permit,
            Err(TryAcquireError::Closed) => {
                abandon.disarm();
                return Err(GitError::Closed);
            }
            Err(TryAcquireError::NoPermits) => {
                inner.counters.permit_waits.fetch_add(1, Ordering::Relaxed);
                let acquire = Arc::clone(&inner.permits).acquire_owned();
                match tokio::time::timeout_at(deadline.0, acquire).await {
                    Ok(Ok(permit)) => permit,
                    Ok(Err(_closed)) => {
                        abandon.disarm();
                        return Err(GitError::Closed);
                    }
                    Err(_elapsed) => {
                        abandon.disarm();
                        return Err(self.deadline_exceeded());
                    }
                }
            }
        };

        let job_inner = Arc::clone(inner);
        let job_cancel = cancel.clone();
        let handle = tokio::task::spawn_blocking(move || {
            // Held until the library call really ends, even when the caller has given up.
            let _permit = permit;
            let _span = span.enter();
            let _flight = InFlight::enter(&job_inner.counters);
            if job_cancel.is_cancelled() {
                // The deadline passed while the job waited for a thread.
                return Err(GitError::Cancelled);
            }
            job(&job_cancel)
        });

        let outcome = tokio::time::timeout_at(deadline.0, handle).await;
        abandon.disarm();
        match outcome {
            Ok(Ok(Err(GitError::Cancelled))) if deadline.is_past() => {
                // The job saw the token the deadline cancelled.
                Err(self.deadline_exceeded())
            }
            Ok(Ok(result)) => result,
            Ok(Err(join)) if join.is_panic() => resume_unwind(join.into_panic()),
            // The runtime is shutting down.
            Ok(Err(_cancelled)) => Err(GitError::Closed),
            Err(_elapsed) => {
                // The job keeps its permit until it notices the token.
                cancel.cancel();
                Err(self.deadline_exceeded())
            }
        }
    }

    fn deadline_exceeded(&self) -> GitError {
        self.inner
            .counters
            .deadline_exceeded
            .fetch_add(1, Ordering::Relaxed);
        GitError::DeadlineExceeded
    }
}

/// Cancels the token of a call whose future is dropped before it finished.
struct AbandonGuard<'a> {
    cancel: Option<Cancel>,
    counters: &'a Counters,
}

impl AbandonGuard<'_> {
    fn disarm(&mut self) {
        self.cancel = None;
    }
}

impl Drop for AbandonGuard<'_> {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
            self.counters.abandoned.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Counts a running library call, also when the job panics.
struct InFlight<'a>(&'a Counters);

impl<'a> InFlight<'a> {
    fn enter(counters: &'a Counters) -> InFlight<'a> {
        let now = counters.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        counters.peak_in_flight.fetch_max(now, Ordering::Relaxed);
        InFlight(counters)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_from_timeouts_and_instants() {
        let d = Deadline::from(Duration::from_secs(60));
        assert!(!d.is_past());
        assert!(d.remaining() > Duration::from_secs(59));
        let past = Deadline::at(std::time::Instant::now());
        assert!(past.is_past());
        assert_eq!(past.remaining(), Duration::ZERO);
        // Too large to add: still a deadline, far away.
        assert!(!Deadline::after(Duration::MAX).is_past());
    }

    #[test]
    fn options_have_floors() {
        let o = ExecutorOptions::new().max_in_flight(0).cache_capacity(0);
        assert_eq!(o, ExecutorOptions::new().max_in_flight(1).cache_capacity(1));
        assert!(ExecutorOptions::default().max_in_flight >= 2);
    }

    #[tokio::test]
    async fn a_past_deadline_runs_nothing() {
        let git = GitExecutor::default();
        let deadline = Deadline::at(std::time::Instant::now());
        let err = git
            .run("noop", deadline, |_| -> Result<(), GitError> {
                panic!("must not run")
            })
            .await
            .unwrap_err();
        assert!(matches!(err, GitError::DeadlineExceeded), "{err}");
        assert_eq!(git.stats().deadline_exceeded, 1);
    }

    #[tokio::test]
    async fn a_closed_executor_refuses_calls() {
        let git = GitExecutor::default();
        assert_eq!(
            git.run("one", Duration::from_secs(5), |_| Ok(1)).await.unwrap(),
            1
        );
        git.close();
        let err = git
            .run("two", Duration::from_secs(5), |_| Ok(2))
            .await
            .unwrap_err();
        assert!(matches!(err, GitError::Closed), "{err}");
    }

    #[tokio::test]
    #[should_panic(expected = "boom")]
    async fn a_panic_reaches_the_caller() {
        let git = GitExecutor::default();
        let _ = git
            .run("panics", Duration::from_secs(5), |_| -> Result<(), GitError> {
                panic!("boom")
            })
            .await;
    }
}
