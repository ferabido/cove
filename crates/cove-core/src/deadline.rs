//! The deadline of the call a service is answering.
//!
//! An interface that limits the time of a request (the MCP server's per-call timeout) runs the service
//! call inside [`with_deadline`]. Services hand the earlier of their own time limit and that deadline to
//! the library calls they make ([`library_deadline`]), so the library work stops through its `Cancel`
//! token when the request's time is up, and the service answers [`Error::DeadlineExceeded`] instead of
//! running on for nobody.
//!
//! The deadline is a task-local value: it covers the service calls awaited inside the future, not work
//! spawned onto other tasks. Without [`with_deadline`] (the command line, jobs, tests) services keep their
//! own limits.
//!
//! [`Error::DeadlineExceeded`]: crate::Error::DeadlineExceeded

use std::future::Future;
use std::time::{Duration, Instant};

use cove_git::Deadline;

tokio::task_local! {
    static CALL_DEADLINE: Instant;
}

/// Runs `call` with `deadline`: library calls the services make inside it end at `deadline` at the
/// latest (their own, shorter limits still apply). Nested calls keep the earlier deadline.
pub async fn with_deadline<F: Future>(deadline: Instant, call: F) -> F::Output {
    let deadline = match current_deadline() {
        Some(outer) if outer < deadline => outer,
        _ => deadline,
    };
    CALL_DEADLINE.scope(deadline, call).await
}

/// The deadline of the current call, if an interface set one with [`with_deadline`].
pub fn current_deadline() -> Option<Instant> {
    CALL_DEADLINE.try_with(|deadline| *deadline).ok()
}

/// The deadline of a library call a service allows `timeout` for: `timeout` from now, or the call's
/// deadline when that comes first.
pub(crate) fn library_deadline(timeout: Duration) -> Deadline {
    let own = Deadline::after(timeout);
    match current_deadline() {
        Some(call) if call < own.instant() => Deadline::at(call),
        _ => own,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_earlier_deadline_wins() {
        assert_eq!(current_deadline(), None);
        let long = Duration::from_secs(3600);
        let far = library_deadline(long);
        assert!(far.remaining() > Duration::from_secs(3590));

        let soon = Instant::now() + Duration::from_secs(5);
        let later = soon + Duration::from_secs(60);
        with_deadline(soon, async {
            assert_eq!(current_deadline(), Some(soon));
            assert_eq!(library_deadline(long).instant(), soon);
            // A short limit of the service itself still applies.
            assert!(library_deadline(Duration::from_millis(10)).instant() < soon);
            // A nested, later deadline does not extend the outer one.
            with_deadline(later, async {
                assert_eq!(current_deadline(), Some(soon));
            })
            .await;
        })
        .await;
        assert_eq!(current_deadline(), None);
    }
}
