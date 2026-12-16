//! Viewed marks (E11.26): a reviewer ticks off the files of a pull request they have looked at.
//!
//! A mark belongs to the user, the pull request and the path, and **remembers the blob** the file had on the
//! head when it was ticked. [`list_viewed_files`] returns the marks; a page compares each blob with the one
//! the diff shows now, so a push that changes a file shows it as not viewed again, and a push that leaves it
//! alone (or changes another file) keeps the mark. Nothing deletes marks when the head moves: a mark whose
//! blob does not match any more is only stale, and ticking the file again replaces it.
//!
//! Marks are private state of the user. Anyone who may read the pull request (also on a closed pull request or
//! an archived repository) may keep them; an anonymous actor, `System` and a token without the scope that
//! writes issues may not (`Unauthenticated`, `Forbidden`).

use cove_store::pull_marks as store;
use serde::{Deserialize, Serialize};

use super::query::{DiffScope, PullDiffRequest};
use super::reviews::read_pull;
use crate::actor::Actor;
use crate::code::{DiffDetail, DiffView};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::issues::IssueRef;
use crate::repos::access;

/// The most marks one pull request keeps per user (the list is bounded like every list).
pub const VIEWED_MAX: u32 = 5000;
/// The longest path accepted.
const PATH_MAX: usize = 4096;

/// A viewed mark.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ViewedFile {
    /// The path on the head.
    pub path: String,
    /// The blob the file had when it was ticked; empty for a file the pull request deletes.
    pub blob_id: String,
}

/// Input of [`set_file_viewed`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SetFileViewed {
    /// The pull request.
    pub pull: IssueRef,
    /// The file (its path on the head; for a deleted file the old path).
    pub path: String,
    /// Tick (`true`) or untick.
    pub viewed: bool,
}

/// Ticks a file off for the actor (or takes the tick back). Ticking reads the blob the file has on the head of
/// the pull request now and stores it. Unticking a file that has no mark changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid path` (`required`, `too_long`, `invalid`, and
/// `not_in_diff` when the pull request does not change the file).
pub async fn set_file_viewed(ctx: &Ctx, actor: &Actor, input: SetFileViewed) -> Result<(), Error> {
    let path = input.path.as_str();
    if path.is_empty() {
        return Err(Error::invalid("path", codes::REQUIRED));
    }
    if path.len() > PATH_MAX {
        return Err(Error::invalid("path", codes::TOO_LONG));
    }
    if path.contains('\0') {
        return Err(Error::invalid("path", codes::INVALID));
    }
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _pull) = read_pull(ctx, &mut resolver, &input.pull).await?;
    let user = actor.user_id().ok_or(match actor {
        Actor::Anonymous => Error::Unauthenticated,
        _ => Error::Forbidden,
    })?;
    if matches!(actor, Actor::Token(token) if token.read_only()) {
        return Err(Error::Forbidden);
    }
    let blob = if input.viewed {
        let diff = super::get_pull_diff(
            ctx,
            actor,
            PullDiffRequest {
                pull: input.pull.clone(),
                scope: DiffScope::Whole,
                view: DiffView {
                    paths: vec![input.path.clone()],
                    detail: DiffDetail::Stats,
                    files: Some(5),
                    totals: false,
                    ..DiffView::default()
                },
            },
        )
        .await?;
        let file = diff
            .diff
            .files
            .items
            .iter()
            .find(|f| f.path == input.path)
            .ok_or_else(|| Error::invalid("path", super::codes::NOT_IN_DIFF))?;
        Some(file.new_id.clone().unwrap_or_default())
    } else {
        None
    };
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    match blob {
        Some(blob) => store::set_viewed(uow.tx(), row.id, user, path, &blob, now).await?,
        None => {
            store::clear_viewed(uow.tx(), row.id, user, path).await?;
        }
    }
    uow.commit().await?;
    Ok(())
}

/// The actor's viewed marks on a pull request (at most [`VIEWED_MAX`], ordered by path). Empty for an
/// anonymous actor.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_viewed_files(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<Vec<ViewedFile>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _pull) = read_pull(ctx, &mut resolver, &pull).await?;
    let Some(user) = actor.user_id() else {
        return Ok(Vec::new());
    };
    let rows = store::list_viewed(ctx.store().reader(), row.id, user, VIEWED_MAX).await?;
    Ok(rows
        .into_iter()
        .map(|r| ViewedFile {
            path: r.path,
            blob_id: r.blob_id,
        })
        .collect())
}
