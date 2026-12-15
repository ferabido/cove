//! Counting the queries a call runs, for query budgets in tests (docs/dev/database.md).
//!
//! Every statement that goes through a [`Reader`](crate::Reader), [`ReadTx`](crate::ReadTx) or
//! [`WriteTx`](crate::WriteTx) is recorded in two places: the store-wide total
//! ([`Store::query_total`](crate::Store::query_total)) and every counting scope the current task is inside.
//! Scopes are task-local, so tests that run at the same time never see each other's queries.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

tokio::task_local! {
    static SCOPE: Arc<Scope>;
    static BACKGROUND: ();
}

/// One active counting scope, linked to the scope it is nested in.
#[derive(Debug)]
struct Scope {
    counter: Arc<AtomicU64>,
    parent: Option<Arc<Scope>>,
}

/// Adds one query to every scope of the current task. Called by the executors of the store.
pub(crate) fn record() {
    // Outside of any scope there is nothing to do.
    let _ = SCOPE.try_with(|scope| {
        let mut next = Some(scope);
        while let Some(scope) = next {
            scope.counter.fetch_add(1, Ordering::Relaxed);
            next = scope.parent.as_ref();
        }
    });
}

/// A query counter that can be shared and read while the counted work runs.
///
/// [`count_queries`] covers the common case; a `QueryCounter` is for code that must read the count from
/// elsewhere (for example a request middleware that reports the count of each request).
#[derive(Clone, Debug, Default)]
pub struct QueryCounter {
    count: Arc<AtomicU64>,
}

impl QueryCounter {
    /// A counter at zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of queries counted so far.
    pub fn get(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    /// Runs `future` and counts every query it runs into this counter (and into the scopes the caller is
    /// already inside, so scopes nest).
    ///
    /// Work spawned onto other tasks is not counted unless it is wrapped in [`propagate_query_scope`].
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        let parent = SCOPE.try_with(Arc::clone).ok();
        let scope = Arc::new(Scope {
            counter: Arc::clone(&self.count),
            parent,
        });
        SCOPE.scope(scope, future).await
    }
}

/// Runs `future` and returns its output together with the number of queries it ran.
///
/// ```
/// # async fn example(store: &cove_store::Store) -> Result<(), cove_store::StoreError> {
/// let (value, queries) = cove_store::count_queries(cove_store::meta::get(store.reader(), "k")).await;
/// assert_eq!(queries, 1);
/// # value?; Ok(()) }
/// ```
pub async fn count_queries<F: Future>(future: F) -> (F::Output, u64) {
    let counter = QueryCounter::new();
    let output = counter.scope(future).await;
    (output, counter.get())
}

/// Carries the counting scopes of the current task into `future`, for work that is spawned onto another
/// task but belongs to the counted call: `tokio::spawn(propagate_query_scope(work))`.
pub fn propagate_query_scope<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let scope = SCOPE.try_with(Arc::clone).ok();
    async move {
        match scope {
            Some(scope) => SCOPE.scope(scope, future).await,
            None => future.await,
        }
    }
}

/// Runs `future` as background work: its queries still count in the scopes it is inside, but not in the
/// store-wide total ([`Store::query_total`](crate::Store::query_total)). For work that runs on its own,
/// apart from any request: the job workers and the task subscribers of the event bus. A test that counts
/// the total around an HTTP request then sees the request's queries only, not a job poll that happened to
/// run at the same time.
pub fn background<F: Future>(future: F) -> impl Future<Output = F::Output> {
    BACKGROUND.scope((), future)
}

/// The current task runs background work ([`background`]).
pub(crate) fn in_background() -> bool {
    BACKGROUND.try_with(|()| ()).is_ok()
}
