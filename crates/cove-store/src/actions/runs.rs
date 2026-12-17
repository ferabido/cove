//! The tables `action_runs`, `action_jobs`, `action_tasks`, `action_task_steps` and `action_task_outputs`
//! (migrations `0141`, `0142`, `0144`).
//!
//! The state machine, the assignment of jobs to runners and the rules of what may be changed when are in
//! `cove_core::actions::runs` and `cove_core::actions::tasks`; this module stores and finds rows.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{ActionJobId, ActionRunId, ActionTaskId, RepoId, RunnerId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

const RUN_COLUMNS: &str = "id, repository_id, run_number, workflow_file, workflow_name, title, event, \
     event_payload, git_ref, commit_sha, trigger_user_id, status, need_approval, approved_by, \
     concurrency_group, cancel_in_progress, created_at, started_at, stopped_at, updated_at";

/// A run as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RunRow {
    /// The id.
    pub id: ActionRunId,
    /// The repository.
    pub repository_id: RepoId,
    /// The number inside the repository.
    pub run_number: i64,
    /// The path of the workflow file.
    pub workflow_file: String,
    /// The name of the workflow.
    pub workflow_name: String,
    /// The title (commit subject, pull request title or `run-name`).
    pub title: String,
    /// `push` or `pull_request`.
    pub event: String,
    /// JSON: `github.event`.
    pub event_payload: String,
    /// The reference.
    pub git_ref: String,
    /// The commit.
    pub commit_sha: String,
    /// Who caused it.
    pub trigger_user_id: Option<UserId>,
    /// The state.
    pub status: String,
    /// Waits for a maintainer's approval.
    #[sqlx(try_from = "Flag")]
    pub need_approval: bool,
    /// Who approved it.
    pub approved_by: Option<UserId>,
    /// The concurrency group; empty: none.
    pub concurrency_group: String,
    /// A newer run of the group cancels this one.
    #[sqlx(try_from = "Flag")]
    pub cancel_in_progress: bool,
    /// Created.
    pub created_at: Timestamp,
    /// The first job started.
    pub started_at: Option<Timestamp>,
    /// The last job ended.
    pub stopped_at: Option<Timestamp>,
    /// Last changed.
    pub updated_at: Timestamp,
}

/// A run to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewRun<'a> {
    /// The repository.
    pub repository: RepoId,
    /// The workflow file.
    pub workflow_file: &'a str,
    /// The workflow name.
    pub workflow_name: &'a str,
    /// The title.
    pub title: &'a str,
    /// The event.
    pub event: &'a str,
    /// JSON: `github.event`.
    pub event_payload: &'a str,
    /// The reference.
    pub git_ref: &'a str,
    /// The commit.
    pub commit_sha: &'a str,
    /// Who caused it.
    pub trigger_user: Option<UserId>,
    /// The first state.
    pub status: &'a str,
    /// Needs approval.
    pub need_approval: bool,
    /// The concurrency group.
    pub concurrency_group: &'a str,
    /// Cancels earlier runs of the group.
    pub cancel_in_progress: bool,
    /// The time.
    pub now: Timestamp,
}

/// Stores a run with the next number of its repository.
pub async fn insert_run(tx: &mut WriteTx, run: &NewRun<'_>) -> Result<(ActionRunId, i64), StoreError> {
    let number: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(run_number), 0) + 1 FROM action_runs WHERE repository_id = $1",
    )
    .bind(run.repository)
    .fetch_one(&mut *tx)
    .await?;
    let id = sqlx::query_scalar(
        "INSERT INTO action_runs (repository_id, run_number, workflow_file, workflow_name, title, event, \
         event_payload, git_ref, commit_sha, trigger_user_id, status, need_approval, concurrency_group, \
         cancel_in_progress, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $15) RETURNING id",
    )
    .bind(run.repository)
    .bind(number)
    .bind(run.workflow_file)
    .bind(run.workflow_name)
    .bind(run.title)
    .bind(run.event)
    .bind(run.event_payload)
    .bind(run.git_ref)
    .bind(run.commit_sha)
    .bind(run.trigger_user)
    .bind(run.status)
    .bind(flag(run.need_approval))
    .bind(run.concurrency_group)
    .bind(flag(run.cancel_in_progress))
    .bind(run.now)
    .fetch_one(tx)
    .await?;
    Ok((id, number))
}

/// The run with this id.
pub async fn get_run<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ActionRunId,
) -> Result<Option<RunRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(RUN_COLUMNS)
        .push(" FROM action_runs WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The run of a repository by its number.
pub async fn get_run_by_number<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    number: i64,
) -> Result<Option<RunRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(RUN_COLUMNS)
        .push(" FROM action_runs WHERE repository_id = ")
        .push_bind(repository)
        .push(" AND run_number = ")
        .push_bind(number);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Which runs of a repository to list.
#[derive(Clone, Debug, Default)]
pub struct RunFilter {
    /// Only this state.
    pub status: Option<String>,
    /// Only this event.
    pub event: Option<String>,
    /// Only this workflow file.
    pub workflow_file: Option<String>,
    /// Only runs caused by this user.
    pub trigger_user: Option<UserId>,
    /// Only runs for this reference.
    pub git_ref: Option<String>,
    /// Only runs for this commit.
    pub commit_sha: Option<String>,
}

/// The runs of a repository, newest first (by id), after `after`.
pub async fn list_runs<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    filter: &RunFilter,
    after: Option<ActionRunId>,
    limit: u32,
) -> Result<Vec<RunRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(RUN_COLUMNS)
        .push(" FROM action_runs WHERE repository_id = ")
        .push_bind(repository);
    if let Some(status) = &filter.status {
        query.push(" AND status = ").push_bind(status.clone());
    }
    if let Some(event) = &filter.event {
        query.push(" AND event = ").push_bind(event.clone());
    }
    if let Some(file) = &filter.workflow_file {
        query.push(" AND workflow_file = ").push_bind(file.clone());
    }
    if let Some(user) = filter.trigger_user {
        query.push(" AND trigger_user_id = ").push_bind(user);
    }
    if let Some(git_ref) = &filter.git_ref {
        query.push(" AND git_ref = ").push_bind(git_ref.clone());
    }
    if let Some(sha) = &filter.commit_sha {
        query.push(" AND commit_sha = ").push_bind(sha.clone());
    }
    if let Some(after) = after {
        query.push(" AND id < ").push_bind(after);
    }
    query.push(" ORDER BY id DESC LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The most recent run of a workflow (for the badge), optionally for one reference.
pub async fn latest_run_of_workflow<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    workflow_file: &str,
    git_ref: Option<&str>,
) -> Result<Option<RunRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(RUN_COLUMNS)
        .push(" FROM action_runs WHERE repository_id = ")
        .push_bind(repository)
        .push(" AND workflow_file = ")
        .push_bind(workflow_file.to_owned());
    if let Some(git_ref) = git_ref {
        query.push(" AND git_ref = ").push_bind(git_ref.to_owned());
    }
    query.push(" ORDER BY id DESC LIMIT 1");
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Sets the state of a run and, when given, its start and end.
pub async fn set_run_state(
    tx: &mut WriteTx,
    id: ActionRunId,
    status: &str,
    started_at: Option<Timestamp>,
    stopped_at: Option<Timestamp>,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_runs SET status = $2, started_at = COALESCE($3, started_at), stopped_at = $4, \
         updated_at = $5 WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(started_at)
    .bind(stopped_at)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Forgets how far a run got (a rerun): no start, no end.
pub async fn reset_run(
    tx: &mut WriteTx,
    id: ActionRunId,
    status: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_runs SET status = $2, started_at = NULL, stopped_at = NULL, updated_at = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Records the approval of a run.
pub async fn approve_run(
    tx: &mut WriteTx,
    id: ActionRunId,
    by: Option<UserId>,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_runs SET need_approval = 0, approved_by = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(by)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// The runs of a concurrency group of a repository that are not done, newest first.
pub async fn open_runs_of_group<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    group: &str,
) -> Result<Vec<RunRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(RUN_COLUMNS)
        .push(" FROM action_runs WHERE repository_id = ")
        .push_bind(repository)
        .push(" AND concurrency_group = ")
        .push_bind(group.to_owned())
        .push(" AND status IN ('blocked', 'waiting', 'running') ORDER BY id DESC");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

const JOB_COLUMNS: &str = "id, run_id, repository_id, job_key, name, needs, runs_on, workflow_payload, \
     has_condition, status, attempt, task_id, timeout_minutes, created_at, started_at, stopped_at, updated_at";

/// A job as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct JobRow {
    /// The id.
    pub id: ActionJobId,
    /// The run.
    pub run_id: ActionRunId,
    /// The repository.
    pub repository_id: RepoId,
    /// The key in the workflow file.
    pub job_key: String,
    /// The display name.
    pub name: String,
    /// JSON array: the keys of the jobs it needs.
    pub needs: String,
    /// JSON array: the labels it needs.
    pub runs_on: String,
    /// The one-job workflow (JSON text).
    pub workflow_payload: String,
    /// The job has an `if` the runner evaluates.
    #[sqlx(try_from = "Flag")]
    pub has_condition: bool,
    /// The state.
    pub status: String,
    /// The attempt.
    pub attempt: i64,
    /// The task of the current attempt.
    pub task_id: Option<ActionTaskId>,
    /// `timeout-minutes`; 0: none.
    pub timeout_minutes: i64,
    /// Created.
    pub created_at: Timestamp,
    /// Started.
    pub started_at: Option<Timestamp>,
    /// Ended.
    pub stopped_at: Option<Timestamp>,
    /// Last changed.
    pub updated_at: Timestamp,
}

/// A job to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewJob<'a> {
    /// The run.
    pub run: ActionRunId,
    /// The repository.
    pub repository: RepoId,
    /// The key.
    pub job_key: &'a str,
    /// The name.
    pub name: &'a str,
    /// JSON array of the needs.
    pub needs: &'a str,
    /// JSON array of the labels.
    pub runs_on: &'a str,
    /// The one-job workflow.
    pub workflow_payload: &'a str,
    /// Has an `if`.
    pub has_condition: bool,
    /// The first state.
    pub status: &'a str,
    /// `timeout-minutes`.
    pub timeout_minutes: i64,
    /// The time.
    pub now: Timestamp,
}

/// Stores a job.
pub async fn insert_job(tx: &mut WriteTx, job: &NewJob<'_>) -> Result<ActionJobId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO action_jobs (run_id, repository_id, job_key, name, needs, runs_on, workflow_payload, \
         has_condition, status, timeout_minutes, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11) RETURNING id",
    )
    .bind(job.run)
    .bind(job.repository)
    .bind(job.job_key)
    .bind(job.name)
    .bind(job.needs)
    .bind(job.runs_on)
    .bind(job.workflow_payload)
    .bind(flag(job.has_condition))
    .bind(job.status)
    .bind(job.timeout_minutes)
    .bind(job.now)
    .fetch_one(tx)
    .await?)
}

/// The job with this id.
pub async fn get_job<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ActionJobId,
) -> Result<Option<JobRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(JOB_COLUMNS)
        .push(" FROM action_jobs WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The jobs of a run, in the order they were planned.
pub async fn jobs_of_run<'e>(
    executor: impl Executor<'e, Database = Db>,
    run: ActionRunId,
) -> Result<Vec<JobRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(JOB_COLUMNS)
        .push(" FROM action_jobs WHERE run_id = ")
        .push_bind(run)
        .push(" ORDER BY id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The jobs of several runs, for a page of runs.
pub async fn jobs_of_runs<'e>(
    executor: impl Executor<'e, Database = Db>,
    runs: &[ActionRunId],
) -> Result<Vec<JobRow>, StoreError> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(JOB_COLUMNS)
        .push(" FROM action_jobs WHERE run_id IN (");
    let mut list = query.separated(", ");
    for run in runs {
        list.push_bind(*run);
    }
    query.push(") ORDER BY run_id, id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Sets the state of a job and, when given, its start and end.
pub async fn set_job_state(
    tx: &mut WriteTx,
    id: ActionJobId,
    status: &str,
    started_at: Option<Timestamp>,
    stopped_at: Option<Timestamp>,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_jobs SET status = $2, started_at = COALESCE($3, started_at), \
         stopped_at = COALESCE($4, stopped_at), updated_at = $5 WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(started_at)
    .bind(stopped_at)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Starts the next attempt of a job: no task, no times, a new state.
pub async fn reset_job(
    tx: &mut WriteTx,
    id: ActionJobId,
    status: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_jobs SET status = $2, attempt = attempt + 1, task_id = NULL, started_at = NULL, \
         stopped_at = NULL, updated_at = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// A job that waits for a runner, with what the assignment needs to know.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct WaitingJob {
    /// The job.
    pub id: ActionJobId,
    /// The repository.
    pub repository_id: RepoId,
    /// The owner of the repository.
    pub owner_id: UserId,
    /// JSON array: the labels it needs.
    pub runs_on: String,
}

/// The jobs waiting for a runner, oldest first.
pub async fn waiting_jobs<'e>(
    executor: impl Executor<'e, Database = Db>,
    limit: u32,
) -> Result<Vec<WaitingJob>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT j.id, j.repository_id, r.owner_id, j.runs_on FROM action_jobs j \
         JOIN repositories r ON r.id = j.repository_id WHERE j.status = 'waiting' ORDER BY j.id LIMIT $1",
    )
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// Takes a waiting job: `true` when it was waiting and now runs.
pub async fn claim_job(
    tx: &mut WriteTx,
    id: ActionJobId,
    task: ActionTaskId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    Ok(sqlx::query(
        "UPDATE action_jobs SET status = 'running', task_id = $2, started_at = $3, updated_at = $3 \
         WHERE id = $1 AND status = 'waiting'",
    )
    .bind(id)
    .bind(task)
    .bind(now)
    .execute(tx)
    .await?
    .rows_affected()
        > 0)
}

const TASK_COLUMNS: &str = "id, job_id, run_id, repository_id, runner_id, attempt, status, log_length, \
     log_complete, created_at, started_at, stopped_at, last_seen_at, updated_at, token_hash";

/// A task as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TaskRow {
    /// The id.
    pub id: ActionTaskId,
    /// The job.
    pub job_id: ActionJobId,
    /// The run.
    pub run_id: ActionRunId,
    /// The repository.
    pub repository_id: RepoId,
    /// The runner running it.
    pub runner_id: Option<RunnerId>,
    /// The attempt of the job.
    pub attempt: i64,
    /// The state.
    pub status: String,
    /// The log lines received.
    pub log_length: i64,
    /// The runner has sent the last line.
    #[sqlx(try_from = "Flag")]
    pub log_complete: bool,
    /// Created.
    pub created_at: Timestamp,
    /// Started.
    pub started_at: Option<Timestamp>,
    /// Ended.
    pub stopped_at: Option<Timestamp>,
    /// The last report of the runner.
    pub last_seen_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
    /// The SHA-256 of the job token.
    pub token_hash: Option<String>,
}

/// A task to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewTask<'a> {
    /// The job.
    pub job: ActionJobId,
    /// The run.
    pub run: ActionRunId,
    /// The repository.
    pub repository: RepoId,
    /// The runner.
    pub runner: RunnerId,
    /// The attempt.
    pub attempt: i64,
    /// The SHA-256 of the job token.
    pub token_hash: Option<&'a str>,
    /// The time.
    pub now: Timestamp,
}

/// Stores a running task.
pub async fn insert_task(tx: &mut WriteTx, task: &NewTask<'_>) -> Result<ActionTaskId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO action_tasks (job_id, run_id, repository_id, runner_id, attempt, status, created_at, \
         started_at, last_seen_at, updated_at, token_hash) \
         VALUES ($1, $2, $3, $4, $5, 'running', $6, $6, $6, $6, $7) RETURNING id",
    )
    .bind(task.job)
    .bind(task.run)
    .bind(task.repository)
    .bind(task.runner)
    .bind(task.attempt)
    .bind(task.now)
    .bind(task.token_hash)
    .fetch_one(tx)
    .await?)
}

/// The task with this id.
pub async fn get_task<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ActionTaskId,
) -> Result<Option<TaskRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(TASK_COLUMNS)
        .push(" FROM action_tasks WHERE id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The task whose job token has this hash.
pub async fn get_task_by_token<'e>(
    executor: impl Executor<'e, Database = Db>,
    hash: &str,
) -> Result<Option<TaskRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(TASK_COLUMNS)
        .push(" FROM action_tasks WHERE token_hash = ")
        .push_bind(hash.to_owned());
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Ends a task with `status`.
pub async fn finish_task(
    tx: &mut WriteTx,
    id: ActionTaskId,
    status: &str,
    stopped_at: Timestamp,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_tasks SET status = $2, stopped_at = $3, last_seen_at = $4, updated_at = $4, \
         token_hash = NULL WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(stopped_at)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Records a report of the runner on a running task.
pub async fn touch_task(tx: &mut WriteTx, id: ActionTaskId, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_tasks SET last_seen_at = $2, updated_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// The runners among `ids` that run a task.
pub async fn busy_runners<'e>(
    executor: impl Executor<'e, Database = Db>,
    ids: &[RunnerId],
) -> Result<Vec<RunnerId>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = sqlx::QueryBuilder::<Db>::new(
        "SELECT DISTINCT runner_id FROM action_tasks WHERE status = 'running' AND runner_id IN (",
    );
    let mut list = query.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    query.push(")");
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// Running tasks whose runner has not reported since `before`, oldest first.
pub async fn stale_tasks<'e>(
    executor: impl Executor<'e, Database = Db>,
    before: Timestamp,
    limit: u32,
) -> Result<Vec<TaskRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(TASK_COLUMNS)
        .push(" FROM action_tasks WHERE status = 'running' AND last_seen_at < ")
        .push_bind(before)
        .push(" ORDER BY last_seen_at LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Running tasks that started before `before`, oldest first.
pub async fn endless_tasks<'e>(
    executor: impl Executor<'e, Database = Db>,
    before: Timestamp,
    limit: u32,
) -> Result<Vec<TaskRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(TASK_COLUMNS)
        .push(" FROM action_tasks WHERE status = 'running' AND started_at < ")
        .push_bind(before)
        .push(" ORDER BY started_at LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Jobs that have waited for a runner since before `before`.
pub async fn abandoned_jobs<'e>(
    executor: impl Executor<'e, Database = Db>,
    before: Timestamp,
    limit: u32,
) -> Result<Vec<JobRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new("SELECT ");
    query
        .push(JOB_COLUMNS)
        .push(" FROM action_jobs WHERE status = 'waiting' AND created_at < ")
        .push_bind(before)
        .push(" ORDER BY id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// A step as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct StepRow {
    /// The id.
    pub id: i64,
    /// The task.
    pub task_id: ActionTaskId,
    /// The display position.
    pub position: i64,
    /// The name.
    pub name: String,
    /// The stage the runner reports.
    pub stage: String,
    /// The state.
    pub status: String,
    /// The first log line.
    pub log_index: i64,
    /// How many log lines.
    pub log_length: i64,
    /// Started.
    pub started_at: Option<Timestamp>,
    /// Ended.
    pub stopped_at: Option<Timestamp>,
}

/// A step to store at a position of a task: a new one or the update of the one there.
#[derive(Clone, Copy, Debug)]
pub struct StepWrite<'a> {
    /// The task.
    pub task: ActionTaskId,
    /// The display position.
    pub position: i64,
    /// The name; empty keeps the name of the step there.
    pub name: &'a str,
    /// The stage.
    pub stage: &'a str,
    /// The state.
    pub status: &'a str,
    /// The first log line.
    pub log_index: i64,
    /// How many log lines.
    pub log_length: i64,
    /// Started.
    pub started_at: Option<Timestamp>,
    /// Ended.
    pub stopped_at: Option<Timestamp>,
}

/// Stores a step, replacing the one at the same position of the task.
pub async fn upsert_step(tx: &mut WriteTx, step: &StepWrite<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO action_task_steps (task_id, position, name, stage, status, log_index, log_length, \
         started_at, stopped_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (task_id, position) DO UPDATE SET \
         name = CASE WHEN excluded.name = '' THEN action_task_steps.name ELSE excluded.name END, \
         stage = CASE WHEN excluded.stage = '' THEN action_task_steps.stage ELSE excluded.stage END, \
         status = excluded.status, log_index = excluded.log_index, log_length = excluded.log_length, \
         started_at = excluded.started_at, stopped_at = excluded.stopped_at",
    )
    .bind(step.task)
    .bind(step.position)
    .bind(step.name)
    .bind(step.stage)
    .bind(step.status)
    .bind(step.log_index)
    .bind(step.log_length)
    .bind(step.started_at)
    .bind(step.stopped_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Removes the steps of a task from `from_position` on.
pub async fn delete_steps_from(
    tx: &mut WriteTx,
    task: ActionTaskId,
    from_position: i64,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM action_task_steps WHERE task_id = $1 AND position >= $2")
        .bind(task)
        .bind(from_position)
        .execute(tx)
        .await?;
    Ok(())
}

/// The steps of a task in display order.
pub async fn steps_of_task<'e>(
    executor: impl Executor<'e, Database = Db>,
    task: ActionTaskId,
) -> Result<Vec<StepRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, task_id, position, name, stage, status, log_index, log_length, started_at, stopped_at \
         FROM action_task_steps WHERE task_id = $1 ORDER BY position",
    )
    .bind(task)
    .fetch_all(executor)
    .await?)
}

/// Marks the steps of a task that are not done: `status` for those still waiting or running.
pub async fn close_open_steps(
    tx: &mut WriteTx,
    task: ActionTaskId,
    status: &str,
    stopped_at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_task_steps SET status = $2, stopped_at = COALESCE(stopped_at, $3) \
         WHERE task_id = $1 AND status IN ('waiting', 'running')",
    )
    .bind(task)
    .bind(status)
    .bind(stopped_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Stores outputs of a task (a later value of a name replaces the earlier).
pub async fn set_outputs(
    tx: &mut WriteTx,
    task: ActionTaskId,
    outputs: &[(String, String)],
) -> Result<(), StoreError> {
    for (name, value) in outputs {
        sqlx::query(
            "INSERT INTO action_task_outputs (task_id, name, value) VALUES ($1, $2, $3) \
             ON CONFLICT (task_id, name) DO UPDATE SET value = excluded.value",
        )
        .bind(task)
        .bind(name)
        .bind(value)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// The names of the outputs a task has.
pub async fn output_names<'e>(
    executor: impl Executor<'e, Database = Db>,
    task: ActionTaskId,
) -> Result<Vec<String>, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT name FROM action_task_outputs WHERE task_id = $1 ORDER BY name")
            .bind(task)
            .fetch_all(executor)
            .await?,
    )
}

/// The outputs of the current task of every job of a run: `(job key, name, value)`.
pub async fn outputs_of_run<'e>(
    executor: impl Executor<'e, Database = Db>,
    run: ActionRunId,
) -> Result<Vec<(String, String, String)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT j.job_key, o.name, o.value FROM action_jobs j JOIN action_task_outputs o ON o.task_id = j.task_id \
         WHERE j.run_id = $1 ORDER BY j.id, o.name",
    )
    .bind(run)
    .fetch_all(executor)
    .await?)
}
