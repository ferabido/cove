//! Test support (feature `test-support`): a library call that only ends through its [`rgit::Cancel`]
//! token, so tests of the interfaces can prove that cancelling a request or reaching its deadline stops
//! the library work under it. Never part of a production build.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::executor::Deadline;
use crate::{GitError, RepoStorage};

/// What a [`RepoStorage::wait_for_cancel`] call saw, shared with the test that started it.
#[derive(Clone, Debug, Default)]
pub struct CancelProbe {
    inner: Arc<ProbeState>,
}

#[derive(Debug, Default)]
struct ProbeState {
    started: AtomicBool,
    cancelled: AtomicBool,
}

impl CancelProbe {
    /// A probe that has seen nothing yet.
    #[must_use]
    pub fn new() -> CancelProbe {
        CancelProbe::default()
    }

    /// Whether the library call has started on the blocking pool.
    #[must_use]
    pub fn started(&self) -> bool {
        self.inner.started.load(Ordering::SeqCst)
    }

    /// Whether the library call ended because its `Cancel` token fired.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }
}

impl RepoStorage {
    /// A library call on the executor that waits until its `Cancel` token fires (the deadline passed or
    /// the caller dropped the future), then records that in `probe` and ends with
    /// [`GitError::Cancelled`] (the executor reports [`GitError::DeadlineExceeded`] when the deadline
    /// fired it).
    ///
    /// # Errors
    /// Always: [`GitError::DeadlineExceeded`], [`GitError::Cancelled`] or [`GitError::Closed`].
    pub async fn wait_for_cancel(
        &self,
        deadline: impl Into<Deadline>,
        probe: CancelProbe,
    ) -> Result<(), GitError> {
        self.executor()
            .run("wait_for_cancel", deadline, move |cancel| {
                probe.inner.started.store(true, Ordering::SeqCst);
                while !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                probe.inner.cancelled.store(true, Ordering::SeqCst);
                Err(GitError::Cancelled)
            })
            .await
    }
}
