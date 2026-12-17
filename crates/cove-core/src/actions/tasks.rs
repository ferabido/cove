//! Tasks (E22.1 protocol shapes; E22.3 assignment and state): what a runner fetches, reports and logs.

use std::collections::BTreeMap;

use cove_store::Timestamp;
use cove_store::actions::runs as store;
use cove_store::ids::ActionTaskId;
use serde_json::Value;

use super::contexts::{EventFacts, RunFacts, github_context};
use super::runners::RunnerAuth;
use super::runs::{self, Changed, Status};
use super::{RunnerScope, hash_secret, label_name, new_secret};
use crate::ctx::Ctx;
use crate::error::Error;

/// The prefix of a job token (E22.6).
pub const JOB_TOKEN_PREFIX: &str = "cvjt_";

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
///
/// The oldest waiting job whose labels the runner has and whose repository is in the runner's scope is
/// taken. `known_version` is the version of the tasks the runner saw last: when nothing changed since,
/// nothing is looked up.
pub async fn fetch_task(ctx: &Ctx, auth: &RunnerAuth, known_version: i64) -> Result<FetchedTask, Error> {
    let version = cove_store::actions::tasks_version(ctx.store().reader()).await?;
    let none = FetchedTask {
        task: None,
        tasks_version: version,
    };
    if auth.disabled || (known_version != 0 && known_version == version) {
        return Ok(none);
    }
    let have: Vec<&str> = auth.labels.iter().map(|l| label_name(l)).collect();
    let waiting = store::waiting_jobs(ctx.store().reader(), 500).await?;
    let mut chosen = None;
    for job in waiting {
        let in_scope = match auth.scope {
            RunnerScope::Instance => true,
            RunnerScope::Owner { owner } => owner == job.owner_id,
            RunnerScope::Repository { repository } => repository == job.repository_id,
        };
        if !in_scope {
            continue;
        }
        let wanted: Vec<String> = serde_json::from_str(&job.runs_on).map_err(|_| Error::Internal)?;
        if wanted.iter().all(|label| have.contains(&label.as_str())) {
            chosen = Some(job);
            break;
        }
    }
    let Some(chosen) = chosen else { return Ok(none) };
    let token = format!("{JOB_TOKEN_PREFIX}{}", new_secret()?);
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    let Some(job) = store::get_job(&mut tx, chosen.id).await? else {
        return Ok(none);
    };
    if job.status != "waiting" {
        // Another runner was faster.
        return Ok(none);
    }
    let task = store::insert_task(
        &mut tx,
        &store::NewTask {
            job: job.id,
            run: job.run_id,
            repository: job.repository_id,
            runner: auth.id,
            attempt: job.attempt,
            token_hash: Some(&hash_secret(&token)),
            now,
        },
    )
    .await?;
    store::claim_job(&mut tx, job.id, task, now).await?;
    let run = store::get_run(&mut tx, job.run_id)
        .await?
        .ok_or(Error::Internal)?;
    let mut changed = Changed::default();
    changed.jobs.push(job.id);
    runs::settle_run(&mut tx, run.id, now, &mut changed).await?;
    runs::finish_changes(&mut tx, now, &mut changed).await?;
    let outputs = store::outputs_of_run(&mut tx, run.id).await?;
    let siblings = store::jobs_of_run(&mut tx, run.id).await?;
    tx.commit().await?;
    crate::actions::checks::report(ctx, &changed.jobs).await;

    let event = event_of_run(&run)?;
    let repo = runs::repo_facts(ctx, run.repository_id).await?;
    let context = github_context(
        ctx,
        &repo,
        &event,
        RunFacts {
            run_id: run.id.get(),
            run_number: run.run_number,
            attempt: job.attempt,
            workflow: &run.workflow_name,
            job: &job.job_key,
        },
        Some(&token),
    );
    let needs_keys: Vec<String> = serde_json::from_str(&job.needs).map_err(|_| Error::Internal)?;
    let mut needs = BTreeMap::new();
    for key in needs_keys {
        let mut need = TaskNeed {
            result: TaskResult::Success,
            ..Default::default()
        };
        for other in siblings.iter().filter(|j| j.job_key == key) {
            if other.status != "success" {
                need.result = match other.status.as_str() {
                    "cancelled" => TaskResult::Cancelled,
                    "skipped" => TaskResult::Skipped,
                    _ => TaskResult::Failure,
                };
            }
        }
        for (job_key, name, value) in &outputs {
            if *job_key == key {
                need.outputs.insert(name.clone(), value.clone());
            }
        }
        needs.insert(key, need);
    }
    Ok(FetchedTask {
        task: Some(TaskPayload {
            id: task.get(),
            workflow_payload: job.workflow_payload.into_bytes(),
            context,
            secrets: BTreeMap::new(),
            needs,
            vars: BTreeMap::new(),
        }),
        tasks_version: cove_store::actions::tasks_version(ctx.store().reader()).await?,
    })
}

/// The event of a run as stored with it.
pub(crate) fn event_of_run(run: &store::RunRow) -> Result<EventFacts, Error> {
    let v: Value = serde_json::from_str(&run.event_payload).map_err(|_| Error::Internal)?;
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    Ok(EventFacts {
        name: run.event.clone(),
        git_ref: run.git_ref.clone(),
        sha: run.commit_sha.clone(),
        before: v["before"].as_str().map(str::to_owned),
        base_ref: text("base_ref"),
        head_ref: text("head_ref"),
        action: v["action"].as_str().map(str::to_owned),
        pull_number: v["pull_number"].as_i64(),
        pull_title: text("pull_title"),
        actor: text("actor"),
        commit_message: text("commit_message"),
    })
}

fn status_of_result(result: TaskResult) -> Option<Status> {
    match result {
        TaskResult::Unspecified => None,
        TaskResult::Success => Some(Status::Success),
        TaskResult::Failure => Some(Status::Failure),
        TaskResult::Cancelled => Some(Status::Cancelled),
        TaskResult::Skipped => Some(Status::Skipped),
    }
}

fn result_of_status(status: &str) -> TaskResult {
    match status {
        "success" => TaskResult::Success,
        "failure" => TaskResult::Failure,
        "cancelled" => TaskResult::Cancelled,
        "skipped" => TaskResult::Skipped,
        _ => TaskResult::Unspecified,
    }
}

const STEPS_MAX: usize = 1000;

fn stage_name(stage: i32) -> &'static str {
    match stage {
        1 => "pre",
        2 => "main",
        3 => "post",
        _ => "",
    }
}

/// Ends a task in a transaction: the task gets its end, steps still open end alike, the runner of an
/// ephemeral kind is spent. The job and run are the caller's.
pub(crate) async fn finish_task_in_tx(
    tx: &mut cove_store::WriteTx,
    task: ActionTaskId,
    status: Status,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<(), Error> {
    let Some(row) = store::get_task(&mut *tx, task).await? else {
        return Ok(());
    };
    if row.status != "running" && row.status != "waiting" {
        return Ok(());
    }
    store::finish_task(tx, task, status.as_str(), now, now).await?;
    let step_status = if status == Status::Success {
        Status::Skipped
    } else {
        Status::Cancelled
    };
    store::close_open_steps(tx, task, step_status.as_str(), now).await?;
    if let Some(runner) = row.runner_id {
        changed.spent_runners.push(runner);
    }
    Ok(())
}

/// A task that nobody works on any more fails with its job.
pub(crate) async fn fail_task_in_tx(
    tx: &mut cove_store::WriteTx,
    task: ActionTaskId,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<(), Error> {
    let Some(row) = store::get_task(&mut *tx, task).await? else {
        return Ok(());
    };
    finish_task_in_tx(tx, task, Status::Failure, now, changed).await?;
    if let Some(job) = store::get_job(&mut *tx, row.job_id).await?
        && job.task_id == Some(task)
        && job.status == "running"
    {
        runs::set_job(tx, &job, Status::Failure, now, changed).await?;
        runs::settle_run(tx, job.run_id, now, changed).await?;
    }
    Ok(())
}

/// Takes the state a runner reports for a task (`RunnerService.UpdateTask`).
///
/// Steps are stored as reported (`reported_steps` when present, else `steps`). With a result the task
/// ends: its job takes the result, the run is settled and the jobs that waited for it move on. A task
/// that was cancelled on the server answers with `Cancelled` so its runner stops. A report on an ended
/// task changes nothing.
pub async fn update_task(ctx: &Ctx, auth: &RunnerAuth, report: TaskReport) -> Result<TaskUpdated, Error> {
    let id = ActionTaskId::new(report.id);
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    let task = store::get_task(&mut tx, id).await?.ok_or(Error::NotFound)?;
    if task.runner_id != Some(auth.id) {
        return Err(Error::NotFound);
    }
    let sent = |names: Vec<String>, result| TaskUpdated {
        id: report.id,
        result,
        sent_outputs: names,
    };
    if task.status != "running" {
        let names = store::output_names(&mut tx, id).await?;
        return Ok(sent(names, result_of_status(&task.status)));
    }
    store::touch_task(&mut tx, id, now).await?;
    let steps = if report.reported_steps.is_empty() {
        &report.steps
    } else {
        &report.reported_steps
    };
    for step in steps.iter().take(STEPS_MAX) {
        let status = match status_of_result(step.result) {
            Some(status) => status,
            None if step.started_at.is_some() => Status::Running,
            None => Status::Waiting,
        };
        store::upsert_step(
            &mut tx,
            &store::StepWrite {
                task: id,
                position: step.id,
                name: &step.name.chars().take(255).collect::<String>(),
                stage: stage_name(step.stage),
                status: status.as_str(),
                log_index: step.log_index,
                log_length: step.log_length,
                started_at: step.started_at,
                stopped_at: step.stopped_at,
            },
        )
        .await?;
    }
    let outputs: Vec<(String, String)> = report
        .outputs
        .iter()
        .filter(|(name, value)| name.len() <= 255 && value.len() <= 1 << 20)
        .map(|(n, v)| (n.clone(), v.clone()))
        .collect();
    store::set_outputs(&mut tx, id, &outputs).await?;
    let mut changed = Changed::default();
    let mut result = TaskResult::Unspecified;
    if let Some(status) = status_of_result(report.result) {
        finish_task_in_tx(
            &mut tx,
            id,
            status,
            report.stopped_at.unwrap_or(now),
            &mut changed,
        )
        .await?;
        if let Some(job) = store::get_job(&mut tx, task.job_id).await?
            && job.task_id == Some(id)
        {
            runs::set_job(&mut tx, &job, status, now, &mut changed).await?;
            runs::settle_run(&mut tx, job.run_id, now, &mut changed).await?;
        }
        runs::finish_changes(&mut tx, now, &mut changed).await?;
        result = report.result;
    }
    let names = store::output_names(&mut tx, id).await?;
    for runner in &changed.spent_runners {
        // An ephemeral runner serves one task.
        if let Some(row) = cove_store::actions::runners::get(&mut tx, *runner).await?
            && row.ephemeral
        {
            cove_store::actions::runners::delete(&mut tx, *runner).await?;
        }
    }
    tx.commit().await?;
    crate::actions::checks::report(ctx, &changed.jobs).await;
    Ok(sent(names, result))
}

/// Takes log lines of a task (`RunnerService.UpdateLog`) and returns the index up to which the server has
/// them.
pub async fn update_log(_ctx: &Ctx, _auth: &RunnerAuth, _upload: LogUpload) -> Result<i64, Error> {
    Err(Error::NotFound)
}
