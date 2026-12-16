//! Tasks (E22.1 protocol shapes; E22.3 assignment and state): what a runner fetches, reports and logs.

use std::collections::BTreeMap;

use cove_store::Timestamp;
use serde_json::Value;

use super::runners::RunnerAuth;
use crate::ctx::Ctx;
use crate::error::Error;

/// The result of a task or a step (`runner.v1.Result`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskResult {
    /// Not decided yet.
    #[default]
    Unspecified,
    /// Passed.
    Success,
    /// Failed.
    Failure,
    /// Cancelled.
    Cancelled,
    /// Skipped.
    Skipped,
}

impl TaskResult {
    /// The number of the protocol.
    pub fn to_proto(self) -> i32 {
        match self {
            Self::Unspecified => 0,
            Self::Success => 1,
            Self::Failure => 2,
            Self::Cancelled => 3,
            Self::Skipped => 4,
        }
    }

    /// The result of a number of the protocol (an unknown number is unspecified).
    pub fn from_proto(number: i32) -> Self {
        match number {
            1 => Self::Success,
            2 => Self::Failure,
            3 => Self::Cancelled,
            4 => Self::Skipped,
            _ => Self::Unspecified,
        }
    }
}

/// What a job that the task needs left behind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskNeed {
    /// The outputs of the needed job.
    pub outputs: BTreeMap<String, String>,
    /// Its result.
    pub result: TaskResult,
}

/// A task as the runner receives it (`runner.v1.Task`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskPayload {
    /// The id of the task (never reused).
    pub id: i64,
    /// The expanded workflow with the one job to run.
    pub workflow_payload: Vec<u8>,
    /// The `github` context (a JSON object).
    pub context: Value,
    /// The `secrets` context.
    pub secrets: BTreeMap<String, String>,
    /// The `needs` context.
    pub needs: BTreeMap<String, TaskNeed>,
    /// The `vars` context.
    pub vars: BTreeMap<String, String>,
}

/// The answer to `FetchTask`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FetchedTask {
    /// The task; none when nothing is waiting for this runner.
    pub task: Option<TaskPayload>,
    /// The version of the tasks the server knows.
    pub tasks_version: i64,
}

/// One step as a runner reports it (`runner.v1.StepState`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StepReport {
    /// The index (in `steps`) or the display position (in `reported_steps`).
    pub id: i64,
    /// The result.
    pub result: TaskResult,
    /// Start.
    pub started_at: Option<Timestamp>,
    /// End.
    pub stopped_at: Option<Timestamp>,
    /// The first log line of the step.
    pub log_index: i64,
    /// How many log lines it has.
    pub log_length: i64,
    /// The display name (only in `reported_steps`).
    pub name: String,
    /// The stage (`runner.v1.StepStage`), only in `reported_steps`.
    pub stage: i32,
    /// The index of the step in the workflow file.
    pub number: i64,
}

/// What a runner reports with `UpdateTask` (`runner.v1.UpdateTaskRequest`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskReport {
    /// The task.
    pub id: i64,
    /// The result; unspecified while the task runs.
    pub result: TaskResult,
    /// Start.
    pub started_at: Option<Timestamp>,
    /// End.
    pub stopped_at: Option<Timestamp>,
    /// The steps of the workflow file.
    pub steps: Vec<StepReport>,
    /// The steps as executed; when not empty, they replace `steps`.
    pub reported_steps: Vec<StepReport>,
    /// The outputs of the task not sent before.
    pub outputs: BTreeMap<String, String>,
}

/// The answer to `UpdateTask`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskUpdated {
    /// The task.
    pub id: i64,
    /// The result as the server has it: a cancelled task tells its runner to stop.
    pub result: TaskResult,
    /// The names of the outputs the server has.
    pub sent_outputs: Vec<String>,
}

/// One line of a log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogRow {
    /// When the runner logged it.
    pub time: Option<Timestamp>,
    /// The text (ANSI escape sequences included).
    pub content: String,
}

/// What a runner uploads with `UpdateLog`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogUpload {
    /// The task.
    pub task_id: i64,
    /// The index of the first row.
    pub index: i64,
    /// The rows.
    pub rows: Vec<LogRow>,
    /// The runner has no more lines.
    pub no_more: bool,
}

/// Hands the runner the next task it may run (`RunnerService.FetchTask`).
pub async fn fetch_task(ctx: &Ctx, auth: &RunnerAuth, known_version: i64) -> Result<FetchedTask, Error> {
    let _ = (auth, known_version);
    let version = cove_store::actions::tasks_version(ctx.store().reader()).await?;
    Ok(FetchedTask {
        task: None,
        tasks_version: version,
    })
}

/// Takes the state a runner reports for a task (`RunnerService.UpdateTask`).
pub async fn update_task(_ctx: &Ctx, _auth: &RunnerAuth, _report: TaskReport) -> Result<TaskUpdated, Error> {
    Err(Error::NotFound)
}

/// Takes log lines of a task (`RunnerService.UpdateLog`) and returns the index up to which the server has
/// them.
pub async fn update_log(_ctx: &Ctx, _auth: &RunnerAuth, _upload: LogUpload) -> Result<i64, Error> {
    Err(Error::NotFound)
}
