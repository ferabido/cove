//! The mergeability of a pull request (E11.3): whether its head merges into its base without conflicts.
//!
//! A job ([`JOB`], payload: repository and the two tips) runs the library's in-memory tree merge
//! (`cove_git::RepoStorage::check_merge`: the merge base of the tips as base, the base tip as ours, the
//! head tip as theirs; no work tree, no index, no temporary clone, no reference moves). The result is
//! stored **by the pair of tips** (`pull_mergeability`, migration 0068), so a pair is computed once however
//! many pull requests or looks need it, and a pull request whose branches move simply asks for another
//! pair. The job is queued (unique per pair) whenever a pull request is opened and whenever tracking sees
//! its head or base move.
//!
//! [`Mergeability`] is what a pull request shows: `checking` while no result exists for its current pair.
//! Results older than [`KEEP`] that no open pull request uses any more are deleted after a job.

use cove_git::GitError;
use cove_store::ids::RepoId;
use cove_store::pulls::{self as store, MergeabilityRow, NewMergeability, PullRow};
use cove_store::repos as repo_store;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::jobs::NewJob;

/// The name of the job.
pub const JOB: &str = "pulls.mergeability";
/// How long a result stays when no open pull request uses it.
pub const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
/// The longest one merge check may take.
const BUDGET: Duration = Duration::from_secs(60);

/// Whether a pull request merges, as far as the in-memory merge says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Mergeability {
    /// No result for the current pair of tips yet: the job is queued or running.
    Checking,
    /// The head merges into the base without conflicts.
    Mergeable,
    /// The merge conflicts in these files.
    Conflict {
        /// The conflicting paths (at most 1,000, sorted).
        files: Vec<String>,
        /// The number of conflicting paths.
        total: u64,
    },
    /// The head is reachable from the base: there is nothing left to merge.
    AlreadyMerged,
    /// The two branches have no common history.
    Unrelated,
    /// The head branch does not exist, so there is nothing to check.
    Unavailable,
    /// The pull request is not open; nothing is computed.
    Closed,
}

/// Why [`run_job`] failed: whether trying again can help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeabilityFailure {
    /// A later attempt may succeed (the library timed out, the database was busy).
    pub retryable: bool,
    /// What went wrong, for the job's `last_error`.
    pub message: String,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    repo: i64,
    base: String,
    head: String,
}

/// The job that computes the result for a pair of tips (unique while pending or running).
pub(crate) fn job(repo: RepoId, base: &str, head: &str) -> NewJob {
    let payload = Payload {
        repo: repo.get(),
        base: base.to_owned(),
        head: head.to_owned(),
    };
    NewJob::new(JOB)
        .payload(&payload)
        .unwrap_or_else(|_| NewJob::new(JOB))
        .unique(format!("{JOB}:{}:{base}:{head}", repo.get()))
        .max_attempts(3)
}

fn decode(row: &MergeabilityRow) -> Mergeability {
    match row.state.as_str() {
        "mergeable" => Mergeability::Mergeable,
        "conflict" => Mergeability::Conflict {
            files: serde_json::from_str(&row.conflicts).unwrap_or_default(),
            total: u64::try_from(row.conflict_total).unwrap_or(0),
        },
        "already_merged" => Mergeability::AlreadyMerged,
        "unrelated" => Mergeability::Unrelated,
        _ => Mergeability::Checking,
    }
}

/// What the pull request shows now: the cached result for its tracked pair of tips.
pub(crate) async fn of(ctx: &Ctx, closed: bool, pull: &PullRow) -> Result<Mergeability, Error> {
    if closed {
        return Ok(Mergeability::Closed);
    }
    if pull.head_deleted {
        return Ok(Mergeability::Unavailable);
    }
    let row = store::get_mergeability(
        ctx.store().reader(),
        pull.repository_id,
        &pull.base_commit,
        &pull.head_commit,
    )
    .await?;
    Ok(row.as_ref().map_or(Mergeability::Checking, decode))
}

/// Computes the result for the pair and stores it (unless it exists). Returns what was computed or found.
pub(crate) async fn compute(
    ctx: &Ctx,
    repo: RepoId,
    base: &str,
    head: &str,
) -> Result<Mergeability, MergeabilityFailure> {
    let fail = |retryable: bool, message: String| MergeabilityFailure { retryable, message };
    if let Some(row) = store::get_mergeability(ctx.store().reader(), repo, base, head)
        .await
        .map_err(|e| fail(true, e.to_string()))?
    {
        return Ok(decode(&row));
    }
    let check = ctx
        .repos()
        .check_merge(repo.get(), base, head, library_deadline(BUDGET))
        .await
        .map_err(|e| match e {
            GitError::DeadlineExceeded | GitError::Cancelled | GitError::Closed | GitError::Busy => {
                fail(true, e.to_string())
            }
            // A tip that the repository does not have any more (rewritten and collected): nothing to do.
            other => fail(false, other.to_string()),
        })?;
    let (state, mergeability) = if check.already_merged {
        ("already_merged", Mergeability::AlreadyMerged)
    } else if check.merge_base.is_none() {
        ("unrelated", Mergeability::Unrelated)
    } else if check.conflict_total > 0 {
        (
            "conflict",
            Mergeability::Conflict {
                files: check.conflicts.clone(),
                total: check.conflict_total as u64,
            },
        )
    } else {
        ("mergeable", Mergeability::Mergeable)
    };
    let conflicts = serde_json::to_string(&check.conflicts).unwrap_or_else(|_| "[]".to_owned());
    let merge_base = check.merge_base.map(|id| id.to_hex());
    let mut uow = ctx
        .write(&Actor::System)
        .await
        .map_err(|e| fail(true, e.to_string()))?;
    let now = uow.now();
    store::put_mergeability(
        uow.tx(),
        &NewMergeability {
            repository_id: repo,
            base_commit: base,
            head_commit: head,
            state,
            merge_base: merge_base.as_deref(),
            conflicts: &conflicts,
            conflict_total: i64::try_from(check.conflict_total).unwrap_or(i64::MAX),
            now,
        },
    )
    .await
    .map_err(|e| fail(true, e.to_string()))?;
    let cutoff = cove_store::Timestamp::from_unix_millis(
        now.as_unix_millis()
            .saturating_sub(i64::try_from(KEEP.as_millis()).unwrap_or(i64::MAX)),
    );
    store::prune_mergeability(uow.tx(), repo, cutoff)
        .await
        .map_err(|e| fail(true, e.to_string()))?;
    uow.commit().await.map_err(|e| fail(true, e.to_string()))?;
    Ok(mergeability)
}

/// The handler of the job [`JOB`]. `payload` is the job's JSON payload. A repository that is gone, or a
/// pair whose objects are gone, ends the job without an error.
pub async fn run_job(ctx: &Ctx, payload: &str) -> Result<(), MergeabilityFailure> {
    let payload: Payload = serde_json::from_str(payload).map_err(|e| MergeabilityFailure {
        retryable: false,
        message: format!("bad payload: {e}"),
    })?;
    let repo = RepoId::new(payload.repo);
    match repo_store::get(ctx.store().reader(), repo).await {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(()),
        Err(e) => {
            return Err(MergeabilityFailure {
                retryable: true,
                message: e.to_string(),
            });
        }
    }
    match compute(ctx, repo, &payload.base, &payload.head).await {
        Ok(_) => Ok(()),
        Err(failure) if failure.retryable => Err(failure),
        Err(failure) => {
            tracing::info!(repo = %repo, error = %failure.message, "no mergeability for a pair of tips");
            Ok(())
        }
    }
}
