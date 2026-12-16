//! Branches the actor pushed recently that could become pull requests (E11.22): the banner on the
//! repository page.
//!
//! The push hook (`git_receive.rs`) records who pushed which branch when (`cove_store::pull_marks`, migration
//! 0078). [`list_recent_branches`] reads the records of the actor from the last [`RECENT_WINDOW`] and leaves out
//! what no longer makes sense: the default branch, a branch that has an open pull request as its head, a
//! branch that is gone or has moved on to another tip is kept (the newer push is the record), and a branch
//! the default branch already contains. An archived repository, a repository whose pull requests unit is off
//! and anonymous actors get nothing.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::pull_marks as marks;
use cove_store::pulls as store;
use serde::Serialize;

use super::UNIT;
use crate::actor::Actor;
use crate::code::GIT_TIMEOUT;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// How long a push counts as recent.
pub const RECENT_WINDOW: Duration = Duration::from_secs(2 * 3600);
/// The most branches listed.
pub const RECENT_MAX: u32 = 5;

/// A branch the actor pushed recently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RecentBranch {
    /// The short name.
    pub name: String,
    /// The tip the push left.
    pub commit: String,
    /// When it was pushed.
    pub pushed_at: Timestamp,
}

/// The branches the actor pushed to `repo` within [`RECENT_WINDOW`] that have no open pull request and are
/// not in the default branch yet, newest first (at most [`RECENT_MAX`]).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository and its pull requests unit).
pub async fn list_recent_branches(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<Vec<RecentBranch>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(UNIT))
        .await?;
    let row = granted.into_row();
    let Some(user) = actor.user_id() else {
        return Ok(Vec::new());
    };
    if row.archived || row.is_empty || !row.pull_requests_enabled {
        return Ok(Vec::new());
    }
    let Some(since) = ctx.now().checked_sub(RECENT_WINDOW) else {
        return Ok(Vec::new());
    };
    let pushes =
        marks::recent_branch_pushes(ctx.store().reader(), row.id, user, since, 3 * RECENT_MAX).await?;
    let names: Vec<String> = pushes
        .iter()
        .filter(|p| p.branch != row.default_branch)
        .map(|p| p.branch.clone())
        .collect();
    let taken = store::heads_with_open(ctx.store().reader(), row.id, &names).await?;
    let mut found = Vec::new();
    for push in pushes {
        if push.branch == row.default_branch || taken.contains(&push.branch) {
            continue;
        }
        // Whether the default branch has it already (nothing to propose); a branch that is gone fails here too.
        let contained = ctx
            .repos()
            .is_ancestor_of(
                row.id.get(),
                &format!("refs/heads/{}", push.branch),
                &format!("refs/heads/{}", row.default_branch),
                library_deadline(GIT_TIMEOUT),
            )
            .await;
        if !matches!(contained, Ok(false)) {
            continue;
        }
        found.push(RecentBranch {
            name: push.branch,
            commit: push.commit_id,
            pushed_at: push.pushed_at,
        });
        if found.len() >= RECENT_MAX as usize {
            break;
        }
    }
    Ok(found)
}
