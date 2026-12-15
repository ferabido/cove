//! The background job queue (E01.11) for administrators, toolset `admin`: `list_jobs`, `get_job_counts`,
//! `retry_job` and `delete_job`. The rules and permissions are in `cove_core::jobs`; the tools translate.

use cove_core::jobs::{self, JobCount, JobInfo, JobQuery, JobState};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::check_confirm;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Admin)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// The most bytes of one job's payload or error in a listing.
const TEXT_MAX_BYTES: usize = 1024;

/// `list_jobs`.
pub const LIST_JOBS: ToolSpec = ToolSpec {
    name: "list_jobs",
    title: "List background jobs",
    description: "List the background jobs of the instance (mail, webhooks and other work that runs in the background), newest first, one page at a time. Filter by state (pending, running, dead) and by job name. Dead jobs failed for good (their attempts are used up or the error was permanent) and are kept with their last error so they can be inspected; use retry_job or delete_job on them. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_job_counts`.
pub const GET_JOB_COUNTS: ToolSpec = ToolSpec {
    name: "get_job_counts",
    title: "Count background jobs",
    description: "Count the background jobs by name and state (pending, running, dead): the health of the queue at a glance. A growing pending count means the workers do not keep up; dead jobs need a look with list_jobs. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `retry_job`.
pub const RETRY_JOB: ToolSpec = ToolSpec {
    name: "retry_job",
    title: "Retry a dead job",
    description: "Make a dead background job pending again with a fresh set of attempts; it runs as soon as a worker is free. Only dead jobs can be retried. Fails with a conflict when a job with the same unique key is queued already. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_job`.
pub const DELETE_JOB: ToolSpec = ToolSpec {
    name: "delete_job",
    title: "Delete a background job",
    description: "Delete a pending or dead background job for good; its work is not done. A running job cannot be deleted (wait or let it fail). Give confirm with the job's name. Administrators only.",
    toolset: "admin",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_JOBS, list_jobs)
        .add(GET_JOB_COUNTS, get_job_counts)
        .add(RETRY_JOB, retry_job)
        .add(DELETE_JOB, delete_job);
}

/// The state filter.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateArg {
    Pending,
    Running,
    Dead,
}

impl From<StateArg> for JobState {
    fn from(state: StateArg) -> JobState {
        match state {
            StateArg::Pending => JobState::Pending,
            StateArg::Running => JobState::Running,
            StateArg::Dead => JobState::Dead,
        }
    }
}

/// Input of `list_jobs`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListJobsInput {
    /// Only jobs in this state.
    #[serde(default)]
    pub state: Option<StateArg>,
    /// Only jobs with this name, for example `mail.send`.
    #[serde(default)]
    pub name: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most jobs on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_job_counts`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoInput {}

/// Input of `retry_job`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetryJobInput {
    /// The job's id, from list_jobs.
    pub job: i64,
}

/// Input of `delete_job`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteJobInput {
    /// The job's id, from list_jobs.
    pub job: i64,
    /// The job's name (for example `mail.send`), to confirm which job is deleted. A wrong name changes
    /// nothing.
    pub confirm: String,
}

/// A background job.
#[derive(Debug, Serialize, JsonSchema)]
pub struct JobView {
    /// The id; newer jobs have larger ids.
    pub id: i64,
    /// The name of the handler.
    pub name: String,
    /// `pending`, `running` or `dead`.
    pub state: &'static str,
    /// Higher priorities run first.
    pub priority: i64,
    /// Not run before this time (RFC 3339, UTC).
    pub run_at: String,
    /// Attempts started so far.
    pub attempts: i64,
    /// Attempts allowed before the job is parked as dead.
    pub max_attempts: i64,
    /// The unique key, when the job has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unique_key: Option<String>,
    /// The error of the last failed attempt (data: it can quote remote servers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<Untrusted>,
    /// The payload as JSON text (data: it can hold addresses and names chosen by users).
    pub payload: Untrusted,
    /// When it was queued (RFC 3339, UTC).
    pub created_at: String,
    /// When it last changed (RFC 3339, UTC).
    pub updated_at: String,
}

impl From<JobInfo> for JobView {
    fn from(job: JobInfo) -> JobView {
        JobView {
            id: job.id,
            name: job.name,
            state: job.state.as_str(),
            priority: job.priority,
            run_at: job.run_at.to_string(),
            attempts: job.attempts,
            max_attempts: job.max_attempts,
            unique_key: job.unique_key,
            last_error: job.last_error.map(|e| Untrusted::bounded(&e, TEXT_MAX_BYTES)),
            payload: Untrusted::bounded(&job.payload, TEXT_MAX_BYTES),
            created_at: job.created_at.to_string(),
            updated_at: job.updated_at.to_string(),
        }
    }
}

impl ToolOutput for JobView {}

/// How many jobs of one name are in one state.
#[derive(Debug, Serialize, JsonSchema)]
pub struct JobCountView {
    /// The handler name.
    pub name: String,
    /// `pending`, `running` or `dead`.
    pub state: &'static str,
    /// The number of jobs.
    pub count: u64,
}

impl From<JobCount> for JobCountView {
    fn from(count: JobCount) -> Self {
        JobCountView {
            name: count.name,
            state: count.state.as_str(),
            count: count.count,
        }
    }
}

/// Result of `get_job_counts`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct JobCounts {
    /// One entry per name and state that has jobs; empty when the queue is empty.
    pub counts: Vec<JobCountView>,
}

impl ToolOutput for JobCounts {}

/// Result of `delete_job`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct JobDeleted {
    /// The id of the deleted job.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for JobDeleted {}

async fn list_jobs(call: ToolCall, input: ListJobsInput) -> Result<Listing<JobView>, ToolError> {
    let query = JobQuery {
        state: input.state.map(JobState::from),
        name: input.name,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| jobs::list_jobs(call.ctx(), call.actor(), query.clone(), page),
        JobView::from,
    )
    .await
}

async fn get_job_counts(call: ToolCall, _input: NoInput) -> Result<JobCounts, ToolError> {
    let counts = jobs::job_counts(call.ctx(), call.actor()).await?;
    Ok(JobCounts {
        counts: counts.into_iter().map(JobCountView::from).collect(),
    })
}

async fn retry_job(call: ToolCall, input: RetryJobInput) -> Result<JobView, ToolError> {
    Ok(jobs::retry_job(call.ctx(), call.actor(), input.job).await?.into())
}

async fn delete_job(call: ToolCall, input: DeleteJobInput) -> Result<JobDeleted, ToolError> {
    let job = jobs::get_job(call.ctx(), call.actor(), input.job).await?;
    check_confirm(&input.confirm, &job.name)?;
    jobs::delete_job(call.ctx(), call.actor(), input.job).await?;
    Ok(JobDeleted {
        id: input.job,
        message: "The job is deleted; its work will not be done.".to_owned(),
    })
}
