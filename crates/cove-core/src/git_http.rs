//! Git over HTTP, the service side (E06.2): resolves `owner/repo`, decides whether the actor may read
//! the code and hands the fetch to the serving lane of `cove-git`. The transport (`cove-transport`) only
//! translates HTTP into these calls.
//!
//! Access is decided by [`git_auth`](crate::git_auth) (E06.4) before this module is called: the caller
//! holds a [`GitAccess`]. An archived repository can still be fetched; a renamed or transferred one is
//! found under its old name too (the redirect rules of [`repos`](crate::repos)).

use std::time::Duration;

use cove_git::GitError;
pub use cove_git::serve::{
    CHUNK_BYTES, INPUT_CHANNEL_CHUNKS, MAX_REQUEST_BYTES, OUTPUT_CHANNEL_CHUNKS, RequestBody, ResponseStream,
    UploadKind, UploadRequest, UploadResponse, body_from_stream, empty_body,
};

use crate::ctx::Ctx;
use crate::deadline;
use crate::error::Error;
use crate::git_auth::GitAccess;

/// The longest a fetch may take (waiting for a pack permit, negotiating, generating and sending). A
/// request deadline set by the interface ([`deadline::with_deadline`]) that comes first wins.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

/// Serves a fetch of the repository `access` was granted on ([`crate::git_auth::access`] with
/// [`GitNeed::Fetch`](crate::git_auth::GitNeed)): the advertisement of `GET info/refs?service=git-upload-pack`
/// or one round of `POST git-upload-pack`, as `request` says. The access decision is made once, by
/// [`crate::git_auth`]; this function only runs the fetch.
///
/// The returned response is a stream; dropping it (the client went away) cancels the pack generation.
///
/// Errors: `DeadlineExceeded`, `RateLimited` (too many packs being generated, `retry_after` set),
/// `Internal` (a failure on disk, logged).
pub async fn upload_pack(
    ctx: &Ctx,
    access: &GitAccess,
    request: UploadRequest,
) -> Result<UploadResponse, Error> {
    let id = access.repository.id;
    let key = if access.wiki {
        cove_git::wiki_key(id.get())
    } else {
        id.get()
    };
    match ctx
        .repos()
        .upload_pack(key, request, deadline::library_deadline(FETCH_TIMEOUT))
        .await
    {
        Ok(response) => Ok(response),
        Err(GitError::DeadlineExceeded) => Err(Error::DeadlineExceeded),
        Err(GitError::Busy) => Err(Error::RateLimited {
            retry_after: Duration::from_secs(5),
        }),
        Err(GitError::Cancelled | GitError::Closed) => Err(Error::DeadlineExceeded),
        Err(e) => {
            tracing::error!(repo = %id, error = %e, "cannot serve a fetch");
            Err(Error::Internal)
        }
    }
}

/// The longest a push may take (waiting for a permit, receiving the pack, checking and recording it). A
/// request deadline set by the interface ([`deadline::with_deadline`]) that comes first wins.
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

/// Serves a push to the repository `access` was granted on ([`crate::git_auth::access`] with
/// [`GitNeed::Push`](crate::git_auth::GitNeed)): the advertisement of
/// `GET info/refs?service=git-receive-pack` or one round of `POST git-receive-pack`. The pack goes to a
/// quarantine; the in-process hooks of `git_receive` check write access again before
/// anything is stored, and record the push afterwards (size, push time, default branch on the first push,
/// the "repository pushed" event, the repository URL for the client). A push that is refused is answered
/// in the git protocol's own report, with the reason as `remote: ...`: this function still returns `Ok`.
///
/// The size limit is the configured `git.max_push_bytes`. Dropping the response (the client went away)
/// cancels the push; a cancelled push has changed nothing.
///
/// Errors: as [`upload_pack`].
pub async fn receive_pack(
    ctx: &Ctx,
    access: &GitAccess,
    request: UploadRequest,
) -> Result<UploadResponse, Error> {
    let id = access.repository.id;
    let result = if access.wiki {
        let hooks = crate::wiki::WikiReceiveHooks::new(ctx, &access.actor, id);
        ctx.repos()
            .receive_pack(
                cove_git::wiki_key(id.get()),
                request,
                hooks,
                deadline::library_deadline(PUSH_TIMEOUT),
            )
            .await
    } else {
        let hooks = crate::git_receive::ReceiveHooks::new(ctx, &access.actor, id);
        ctx.repos()
            .receive_pack(id.get(), request, hooks, deadline::library_deadline(PUSH_TIMEOUT))
            .await
    };
    match result {
        Ok(response) => Ok(response),
        Err(GitError::DeadlineExceeded) => Err(Error::DeadlineExceeded),
        Err(GitError::Busy) => Err(Error::RateLimited {
            retry_after: Duration::from_secs(5),
        }),
        Err(GitError::Cancelled | GitError::Closed) => Err(Error::DeadlineExceeded),
        Err(e) => {
            tracing::error!(repo = %id, error = %e, "cannot serve a push");
            Err(Error::Internal)
        }
    }
}
