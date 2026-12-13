//! Test support (feature `test-support`, never in a release build): a slow query whose library work only
//! ends through its `Cancel` token. Interface tests call it from a test-only tool or route to prove that
//! cancelling a request, or reaching its deadline, stops the library call under it.

use std::time::Duration;

pub use cove_git::CancelProbe;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline;
use crate::error::Error;

/// The longest a [`wait_for_cancel`] call may run when no deadline ends it earlier.
const LONGEST: Duration = Duration::from_secs(60);

/// Runs a library call on the git executor that waits until its `Cancel` token fires: the deadline of
/// the call ([`deadline::with_deadline`], at most a minute) passes, or the caller drops this future.
/// `probe` records that the library call started and that it ended through its token. Every actor may
/// call it.
///
/// Errors: [`Error::DeadlineExceeded`] when the deadline fired it; [`Error::Internal`] otherwise.
pub async fn wait_for_cancel(ctx: &Ctx, actor: &Actor, probe: CancelProbe) -> Result<(), Error> {
    let _ = actor;
    match ctx
        .repos()
        .wait_for_cancel(deadline::library_deadline(LONGEST), probe)
        .await
    {
        Ok(()) => Ok(()),
        Err(cove_git::GitError::DeadlineExceeded) => Err(Error::DeadlineExceeded),
        Err(_) => Err(Error::Internal),
    }
}
