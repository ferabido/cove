//! Job results as commit statuses (E22.5).
//!
//! Every change of a job's state is reported as a commit status on the run's commit, with the context
//! `{workflow name} / {job name} ({event})` (Gitea's form), so branch protection can require a job by that
//! context (patterns such as `CI / *` work) and pull requests show it in their merge box. A job that waits
//! or is blocked is `pending` (a required check holds the merge from the moment the run exists), a running
//! one `running`, a passed one `success`, a failed or cancelled one `failure` and a skipped one `skipped`.
//! A rerun reports the same context again, so it replaces the old status.

use cove_store::actions::runs as store;
use cove_store::ids::ActionJobId;

use super::runs::Status;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::RepoRef;
use crate::statuses::{self, CommitState, CreateCommitStatus};

/// The longest part of a context taken from the workflow or the job (the whole is limited to 255).
const PART_MAX: usize = 100;

/// The state a job state is reported as.
pub fn commit_state(status: Status) -> CommitState {
    match status {
        Status::Blocked | Status::Waiting => CommitState::Pending,
        Status::Running => CommitState::Running,
        Status::Success => CommitState::Success,
        Status::Failure | Status::Cancelled => CommitState::Failure,
        Status::Skipped => CommitState::Skipped,
    }
}

/// The context of a job: `{workflow} / {job} ({event})`.
pub fn context_of(workflow: &str, job: &str, event: &str) -> String {
    let cut = |text: &str| -> String { text.chars().take(PART_MAX).collect() };
    format!("{} / {} ({event})", cut(workflow), cut(job))
}

fn description(status: Status) -> &'static str {
    match status {
        Status::Blocked => "Blocked",
        Status::Waiting => "Waiting to run",
        Status::Running => "Running",
        Status::Success => "Successful",
        Status::Failure => "Failing",
        Status::Cancelled => "Cancelled",
        Status::Skipped => "Skipped",
    }
}

/// Reports the state of `jobs` as commit statuses. Failures are logged and never raised: a status that
/// cannot be written (the commit is gone, the limit of contexts is reached) must not undo a job.
pub(crate) async fn report(ctx: &Ctx, jobs: &[ActionJobId]) {
    let mut seen: Vec<ActionJobId> = Vec::new();
    for id in jobs {
        if seen.contains(id) {
            continue;
        }
        seen.push(*id);
        if let Err(error) = report_job(ctx, *id).await {
            tracing::warn!(job = id.get(), %error, "a job result could not be reported as a commit status");
        }
    }
}

async fn report_job(ctx: &Ctx, id: ActionJobId) -> Result<(), Error> {
    let Some(job) = store::get_job(ctx.store().reader(), id).await? else {
        return Ok(());
    };
    let Some(run) = store::get_run(ctx.store().reader(), job.run_id).await? else {
        return Ok(());
    };
    let status = super::runs::status_of(&job.status)?;
    let repo = cove_store::repos::get(ctx.store().reader(), run.repository_id)
        .await?
        .ok_or(Error::NotFound)?;
    let url = format!(
        "{}/{}/{}/actions/runs/{}?job={}",
        ctx.base_url(),
        repo.owner_name,
        repo.name,
        run.run_number,
        job.id.get()
    );
    let mut input = CreateCommitStatus {
        repo: RepoRef::Id(run.repository_id),
        revision: run.commit_sha.clone(),
        context: Some(context_of(&run.workflow_name, &job.name, &run.event)),
        state: commit_state(status),
        target_url: Some(url),
        description: Some(description(status).to_owned()),
    };
    match statuses::create_commit_status(ctx, &Actor::System, input.clone()).await {
        // A base URL the status check does not accept: report without the link.
        Err(Error::Invalid { .. }) => {
            input.target_url = None;
            statuses::create_commit_status(ctx, &Actor::System, input).await?;
        }
        other => {
            other?;
        }
    }
    Ok(())
}
