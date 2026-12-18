//! Repository maintenance (E14.9): garbage collection and commit-graph through the library, an integrity
//! check on demand, size accounting, run one repository at a time. Administrators and `System` only (a
//! token needs `write:admin`, `read:admin` for the check).
//!
//! - **Never blocks pushes.** `gc` keeps unreachable objects younger than the prune date, so an object a
//!   concurrent push has written is not removed; the library calls run on the git executor with a deadline
//!   and one repository at a time, so a run holds at most one of the pool's permits.
//! - **Excludes backups.** A backup and a maintenance run hold `Ctx::operations_gate` in turn
//!   ([`crate::backup`]).
//! - **Sizes.** Every run measures the object storage afterwards and records it (`git_size`, which the
//!   dashboard and the size limit read).
//! - **Scheduled.** [`run_all`] with `System` is what the job `repositories.maintain` calls; it continues
//!   after a repository that fails and reports the failures.

use std::time::Duration;

use cove_git::{Deadline, GitError, MaintenanceTask};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::instance::administer;
use crate::repos::{RepoRef, get_repository};
use crate::security_log::{NewEntry, kinds};
use crate::{Access, RepoId};

/// The name of the job the scheduler queues for the maintenance of all repositories.
pub const JOB: &str = "repositories.maintain";

/// The name of the job that packs the loose objects of one repository after a push (E24.9).
pub const AUTO_PACK_JOB: &str = "repositories.auto_pack";

/// The longest one repository may take.
const REPOSITORY_TIMEOUT: Duration = Duration::from_secs(3600);

/// What to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// Garbage collection: pack, prune old unreachable objects, expire reflogs, write the commit-graph.
    Gc,
    /// Write the commit-graph only.
    CommitGraph,
    /// Only measure the object storage and record the size.
    Sizes,
}

impl Task {
    /// The name of the task.
    pub fn as_str(self) -> &'static str {
        match self {
            Task::Gc => "gc",
            Task::CommitGraph => "commit_graph",
            Task::Sizes => "sizes",
        }
    }

    /// The task of a name.
    pub fn parse(name: &str) -> Option<Task> {
        match name {
            "gc" => Some(Task::Gc),
            "commit_graph" => Some(Task::CommitGraph),
            "sizes" => Some(Task::Sizes),
            _ => None,
        }
    }
}

/// What one run did to one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryOutcome {
    /// The repository.
    pub repository: RepoId,
    /// The task.
    pub task: Task,
    /// Whether the task ran (a `gc` that finds another running does not).
    pub ran: bool,
    /// Bytes of the object storage before the run, as last measured.
    pub size_before: u64,
    /// Bytes of the object storage after the run.
    pub size_after: u64,
    /// Packs written.
    pub packs_written: u64,
    /// Packs deleted.
    pub packs_deleted: u64,
}

/// Runs `task` on one repository.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no such repository, or no directory on disk),
/// `DeadlineExceeded`, `Internal`.
pub async fn maintain_repository(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    task: Task,
) -> Result<RepositoryOutcome, Error> {
    administer(actor, Access::Write)?;
    let found = get_repository(ctx, actor, repo).await?;
    let outcome = run_one(ctx, found.id, found.git_size, task).await?;
    let mut uow = ctx.write(actor).await?;
    uow.audit(
        NewEntry::new(kinds::MAINTENANCE_RUN)
            .detail("repository", found.full_name)
            .detail("task", task.as_str()),
    );
    uow.commit().await?;
    Ok(outcome)
}

async fn run_one(ctx: &Ctx, id: RepoId, size_before: u64, task: Task) -> Result<RepositoryOutcome, Error> {
    let _gate = ctx.operations_gate().lock().await;
    let deadline = Deadline::after(REPOSITORY_TIMEOUT);
    let (ran, size_after, packs_written, packs_deleted) = match task {
        Task::Sizes => {
            let size = ctx.repos().object_storage_size(id.get(), deadline).await;
            (true, size.map_err(map(id))?, 0, 0)
        }
        Task::Gc | Task::CommitGraph => {
            let git_task = if task == Task::Gc {
                MaintenanceTask::Gc
            } else {
                MaintenanceTask::CommitGraph
            };
            let report = ctx
                .repos()
                .maintain(id.get(), git_task, deadline)
                .await
                .map_err(map(id))?;
            (
                report.ran,
                report.size_bytes,
                report.packs_written,
                report.packs_deleted,
            )
        }
    };
    let mut uow = ctx.write(&Actor::System).await?;
    cove_store::system::set_repository_size(
        uow.tx(),
        id.get(),
        i64::try_from(size_after).unwrap_or(i64::MAX),
    )
    .await?;
    uow.commit().await?;
    Ok(RepositoryOutcome {
        repository: id,
        task,
        ran,
        size_before,
        size_after,
        packs_written,
        packs_deleted,
    })
}

fn map(id: RepoId) -> impl Fn(GitError) -> Error {
    move |error| match error {
        GitError::NotFound => Error::NotFound,
        GitError::DeadlineExceeded => Error::DeadlineExceeded,
        other => {
            tracing::error!(repo = %id, error = %other, "repository maintenance failed");
            Error::Internal
        }
    }
}

/// The result of an integrity check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrityOutcome {
    /// The repository.
    pub repository: RepoId,
    /// Objects checked.
    pub objects: u64,
    /// Findings at the error level.
    pub errors: u64,
    /// Findings at the warning level.
    pub warnings: u64,
    /// Whether nothing is wrong.
    pub ok: bool,
}

/// Verifies every object and the connectivity of one repository (`fsck`).
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`, `DeadlineExceeded`, `Internal`.
pub async fn check_repository_integrity(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<IntegrityOutcome, Error> {
    administer(actor, Access::Read)?;
    let found = get_repository(ctx, actor, repo).await?;
    let report = ctx
        .repos()
        .check_integrity(found.id.get(), Deadline::after(REPOSITORY_TIMEOUT))
        .await
        .map_err(map(found.id))?;
    Ok(IntegrityOutcome {
        repository: found.id,
        objects: report.objects,
        errors: report.errors,
        warnings: report.warnings,
        ok: report.ok,
    })
}

/// What a run over all repositories did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Repositories the task ran on.
    pub repositories: u64,
    /// Repositories that failed (logged).
    pub failed: u64,
    /// Bytes of all object storages after the run, of the repositories it ran on.
    pub bytes: u64,
}

/// Runs `task` on every repository, one after the other. A failing repository is logged and counted; the
/// run goes on.
///
/// Errors: `Unauthenticated`, `Forbidden`, `Internal` (the list of repositories cannot be read).
pub async fn run_all(ctx: &Ctx, actor: &Actor, task: Task) -> Result<Summary, Error> {
    administer(actor, Access::Write)?;
    let mut summary = Summary::default();
    let mut after = 0;
    loop {
        let page = cove_store::system::repository_sizes(ctx.store(), after, 100).await?;
        let Some(&(last, _)) = page.last() else { break };
        after = last;
        for (id, size) in page {
            let id = RepoId::new(id);
            match run_one(ctx, id, u64::try_from(size).unwrap_or(0), task).await {
                Ok(outcome) => {
                    summary.repositories += 1;
                    summary.bytes += outcome.size_after;
                }
                // Deleted or moved while the run went on, or its directory is missing (the doctor says so).
                Err(Error::NotFound) => {}
                Err(error) => {
                    summary.failed += 1;
                    tracing::warn!(repo = %id, %error, task = task.as_str(), "maintenance of a repository failed");
                }
            }
        }
    }
    let mut uow = ctx.write(actor).await?;
    uow.audit(
        NewEntry::new(kinds::MAINTENANCE_RUN)
            .detail("repository", "*")
            .detail("task", task.as_str()),
    );
    uow.commit().await?;
    Ok(summary)
}

/// The payload of [`AUTO_PACK_JOB`].
#[derive(serde::Serialize, serde::Deserialize)]
struct AutoPackPayload {
    repo: i64,
}

/// Queues the packing of repository `repo` after a push (once while one is pending or running). A push
/// below `receive.unpackLimit` leaves its objects loose; the weekly `gc` is too late for that, and a
/// repository of loose objects is slower to clone. The job does nothing while the loose objects are few.
/// Failing to queue is logged only: the push is stored either way.
pub async fn queue_auto_pack(ctx: &Ctx, repo: RepoId) {
    let queued = async {
        let job = cove_store::jobs::NewJob::new(AUTO_PACK_JOB)
            .payload(&AutoPackPayload { repo: repo.get() })
            .map_err(|_| Error::Internal)?
            .unique(format!("{AUTO_PACK_JOB}:{}", repo.get()))
            .max_attempts(1);
        crate::jobs::enqueue(ctx, &Actor::System, &job).await
    }
    .await;
    if let Err(error) = queued {
        tracing::warn!(%repo, %error, "cannot queue the packing of a repository");
    }
}

/// Runs [`AUTO_PACK_JOB`]: packs the loose objects of the repository of the payload when there are more
/// than the limits allow, and records the new size. A repository deleted meanwhile is skipped.
///
/// Errors: `Internal` (invalid payload, the library failed), `DeadlineExceeded`.
pub async fn run_auto_pack_job(ctx: &Ctx, payload: &str) -> Result<(), Error> {
    let AutoPackPayload { repo } = serde_json::from_str(payload).map_err(|_| Error::Internal)?;
    let id = RepoId::new(repo);
    let _gate = ctx.operations_gate().lock().await;
    let deadline = Deadline::after(REPOSITORY_TIMEOUT);
    let report = match ctx
        .repos()
        .auto_pack(id.get(), cove_git::AutoPackLimits::default(), deadline)
        .await
    {
        Ok(report) => report,
        Err(GitError::NotFound) => return Ok(()),
        Err(error) => return Err(map(id)(error)),
    };
    if report.packed {
        tracing::debug!(repo = %id, ?report, "packed the loose objects");
        let mut uow = ctx.write(&Actor::System).await?;
        cove_store::system::set_repository_size(
            uow.tx(),
            id.get(),
            i64::try_from(report.size_bytes).unwrap_or(i64::MAX),
        )
        .await?;
        uow.commit().await?;
    }
    Ok(())
}
