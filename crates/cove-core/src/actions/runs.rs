//! Runs, jobs and their state machine (E22.3).
//!
//! | Function | Who may |
//! |---|---|
//! | [`list_runs`], [`get_run`] | whoever may read the code of the repository |
//! | [`cancel_run`], [`rerun`], [`approve_run`] | whoever may write the code of the repository (a token: `write:repository`) |
//! | [`on_push`], [`on_pull_request`], [`reap`] | the server itself (event handling and the reaper) |
//!
//! # States
//!
//! A job is `blocked` (it waits for the jobs it needs, for an approval or for its concurrency group),
//! `waiting` (a runner may take it), `running`, `success`, `failure`, `cancelled` or `skipped`. A job
//! becomes `waiting` when every job it needs is done and succeeded; when one of them failed, was cancelled
//! or skipped it becomes `skipped`, unless it has an `if` (a job with `if: always()` or `failure()` is
//! waiting then: the runner evaluates the condition). Ported in behaviour from Gitea
//! (`services/actions/job_emitter.go`, MIT; see THIRD-PARTY-NOTICES.md).
//!
//! A run is done when all its jobs are; its state is `skipped` when all are skipped, `success` when all
//! succeeded or were skipped, `cancelled` when one was cancelled, else `failure`. While jobs are open it
//! is `running` (one runs), `waiting` or `blocked`.
//!
//! # Triggers
//!
//! A push of a branch or tag starts the workflows of the pushed commit; a new pull request, and every move
//! of its head, those of the head commit (with `pull_request`). A pull request from another repository by
//! someone without write access to the base repository waits for [`approve_run`]. A workflow with a
//! `concurrency` group cancels the runs before it (`cancel-in-progress: true`) or waits for them; of the
//! runs waiting, only the newest is kept.

use std::collections::HashMap;
use std::time::Duration;

use cove_store::Timestamp;
use cove_store::actions::runs::{self as store, JobRow, NewJob, NewRun, RunFilter, RunRow};
use cove_store::ids::{ActionJobId, ActionRunId, ActionTaskId, RepoId, UserId};
use serde::Serialize;

use super::contexts::{EventFacts, RepoFacts};
use super::discover::{self, PlannedRun, WorkflowProblem};
use crate::actor::{Actor, ActorRef};
use crate::code::{self, GetCommit};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{IssueChange, PullRequestHeadMoved, RepositoryPushed};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

/// A running task that its runner has not reported on for this long is abandoned and fails.
pub const ZOMBIE_TASK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// A task that runs longer than this fails, whatever its runner reports.
pub const ENDLESS_TASK_TIMEOUT: Duration = Duration::from_secs(3 * 3600);
/// A job that waits longer than this for a runner is cancelled.
pub const ABANDONED_JOB_TIMEOUT: Duration = Duration::from_secs(24 * 3600);

/// The name of the scheduled job that runs [`reap`].
pub const REAP_JOB: &str = "actions.reap";

const RUNS_LIST: &str = "action_runs";

/// The state of a run, a job, a task or a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Waits for something else.
    Blocked,
    /// Waits for a runner.
    Waiting,
    /// Runs.
    Running,
    /// Passed.
    Success,
    /// Failed.
    Failure,
    /// Cancelled.
    Cancelled,
    /// Not run.
    Skipped,
}

impl Status {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Waiting => "waiting",
            Self::Running => "running",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }

    /// The state of a name.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "blocked" => Self::Blocked,
            "waiting" => Self::Waiting,
            "running" => Self::Running,
            "success" => Self::Success,
            "failure" => Self::Failure,
            "cancelled" => Self::Cancelled,
            "skipped" => Self::Skipped,
            _ => return None,
        })
    }

    /// Whether it is final.
    pub fn is_done(self) -> bool {
        matches!(
            self,
            Self::Success | Self::Failure | Self::Cancelled | Self::Skipped
        )
    }
}

pub(crate) fn status_of(text: &str) -> Result<Status, Error> {
    Status::parse(text).ok_or_else(|| {
        tracing::error!(status = text, "unknown Actions status in the database");
        Error::Internal
    })
}

/// A job of a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Job {
    /// The id.
    pub id: ActionJobId,
    /// The key in the workflow file.
    pub key: String,
    /// The display name (user content).
    pub name: String,
    /// The keys of the jobs it needs.
    pub needs: Vec<String>,
    /// The labels a runner needs.
    pub runs_on: Vec<String>,
    /// The state.
    pub status: Status,
    /// The attempt (1, or more after a rerun).
    pub attempt: i64,
    /// The task of the current attempt.
    pub task: Option<ActionTaskId>,
    /// When it started.
    pub started_at: Option<Timestamp>,
    /// When it ended.
    pub stopped_at: Option<Timestamp>,
}

impl Job {
    pub(crate) fn from_row(row: JobRow) -> Result<Self, Error> {
        Ok(Self {
            id: row.id,
            key: row.job_key,
            name: row.name,
            needs: serde_json::from_str(&row.needs).map_err(|_| Error::Internal)?,
            runs_on: serde_json::from_str(&row.runs_on).map_err(|_| Error::Internal)?,
            status: status_of(&row.status)?,
            attempt: row.attempt,
            task: row.task_id,
            started_at: row.started_at,
            stopped_at: row.stopped_at,
        })
    }
}

/// A run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Run {
    /// The id.
    pub id: ActionRunId,
    /// The number inside the repository.
    pub number: i64,
    /// The repository.
    pub repository: RepoId,
    /// The path of the workflow file.
    pub workflow_file: String,
    /// The name of the workflow (user content).
    pub workflow_name: String,
    /// The title (user content).
    pub title: String,
    /// `push` or `pull_request`.
    pub event: String,
    /// The reference.
    pub git_ref: String,
    /// The commit.
    pub commit: String,
    /// Who caused it.
    pub trigger_user: Option<UserId>,
    /// The state.
    pub status: Status,
    /// Waits for an approval.
    pub need_approval: bool,
    /// Who approved it.
    pub approved_by: Option<UserId>,
    /// Created.
    pub created_at: Timestamp,
    /// The first job started.
    pub started_at: Option<Timestamp>,
    /// The last job ended.
    pub stopped_at: Option<Timestamp>,
    /// The jobs; empty in lists.
    pub jobs: Vec<Job>,
}

impl Run {
    pub(crate) fn from_row(row: RunRow, jobs: Vec<Job>) -> Result<Self, Error> {
        Ok(Self {
            id: row.id,
            number: row.run_number,
            repository: row.repository_id,
            workflow_file: row.workflow_file,
            workflow_name: row.workflow_name,
            title: row.title,
            event: row.event,
            git_ref: row.git_ref,
            commit: row.commit_sha,
            trigger_user: row.trigger_user_id,
            status: status_of(&row.status)?,
            need_approval: row.need_approval,
            approved_by: row.approved_by,
            created_at: row.created_at,
            started_at: row.started_at,
            stopped_at: row.stopped_at,
            jobs,
        })
    }
}

/// Which runs [`list_runs`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunQuery {
    /// Only this state.
    pub status: Option<Status>,
    /// Only this event.
    pub event: Option<String>,
    /// Only this workflow file.
    pub workflow_file: Option<String>,
    /// Only runs caused by this user.
    pub trigger_user: Option<UserId>,
    /// Only runs for this reference.
    pub git_ref: Option<String>,
    /// Only runs for this commit.
    pub commit: Option<String>,
}

/// The aggregate state of the jobs of a run (see the module documentation).
pub fn aggregate(jobs: &[Status]) -> Status {
    if jobs.is_empty() {
        return Status::Skipped;
    }
    if jobs.iter().all(|s| s.is_done()) {
        if jobs.iter().all(|s| *s == Status::Skipped) {
            Status::Skipped
        } else if jobs
            .iter()
            .all(|s| matches!(s, Status::Success | Status::Skipped))
        {
            Status::Success
        } else if jobs.contains(&Status::Cancelled) {
            Status::Cancelled
        } else {
            Status::Failure
        }
    } else if jobs.contains(&Status::Running) {
        Status::Running
    } else if jobs.contains(&Status::Waiting) {
        Status::Waiting
    } else {
        Status::Blocked
    }
}

/// What becomes of the blocked jobs of a run, given the states of all its jobs: the jobs that can leave
/// `blocked`, with their new state. `held` runs (waiting for an approval or a concurrency group) change
/// nothing. Ported from Gitea (`jobStatusResolver`, MIT).
pub fn resolve(
    jobs: &[(ActionJobId, String, Vec<String>, bool, Status)],
    held: bool,
) -> Vec<(ActionJobId, Status)> {
    if held {
        return Vec::new();
    }
    let mut states: HashMap<ActionJobId, Status> = jobs.iter().map(|j| (j.0, j.4)).collect();
    let mut changes: Vec<(ActionJobId, Status)> = Vec::new();
    loop {
        let mut progressed = false;
        for (id, _, needs, has_condition, _) in jobs {
            if states[id] != Status::Blocked {
                continue;
            }
            let (mut all_done, mut all_succeed) = (true, true);
            for need in needs {
                for (other, key, ..) in jobs {
                    if key != need {
                        continue;
                    }
                    let state = states[other];
                    all_done &= state.is_done();
                    all_succeed &= state == Status::Success;
                }
            }
            if !all_done {
                continue;
            }
            let next = if all_succeed || *has_condition {
                // With an `if` the runner decides after a need failed, was cancelled or skipped.
                Status::Waiting
            } else {
                Status::Skipped
            };
            states.insert(*id, next);
            changes.retain(|(changed, _)| changed != id);
            changes.push((*id, next));
            progressed = true;
        }
        if !progressed {
            return changes;
        }
    }
}

// ---- reading ----

fn query_filter(query: &RunQuery) -> RunFilter {
    RunFilter {
        status: query.status.map(|s| s.as_str().to_owned()),
        event: query.event.clone(),
        workflow_file: query.workflow_file.clone(),
        trigger_user: query.trigger_user,
        git_ref: query.git_ref.clone(),
        commit_sha: query.commit.clone(),
    }
}

/// The runs of a repository, newest first, without their jobs.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_runs(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    query: RunQuery,
    page: PageRequest,
) -> Result<Page<Run>, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let repository = granted.row().id;
    let after: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(RUNS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list_runs(
        ctx.store().reader(),
        repository,
        &query_filter(&query),
        after.map(ActionRunId::new),
        limit + 1,
    )
    .await?;
    let runs = rows
        .into_iter()
        .map(|row| Run::from_row(row, Vec::new()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Page::from_probe(
        runs,
        limit,
        |last| Cursor::encode(RUNS_LIST, &last.id.get()),
        |item| item,
    ))
}

/// A run with its jobs.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (also for a run of another repository).
pub async fn get_run(ctx: &Ctx, actor: &Actor, repo: RepoRef, number: i64) -> Result<Run, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    load_run(ctx, granted.row().id, number).await
}

pub(crate) async fn load_run(ctx: &Ctx, repository: RepoId, number: i64) -> Result<Run, Error> {
    let row = store::get_run_by_number(ctx.store().reader(), repository, number)
        .await?
        .ok_or(Error::NotFound)?;
    let jobs = store::jobs_of_run(ctx.store().reader(), row.id)
        .await?
        .into_iter()
        .map(Job::from_row)
        .collect::<Result<Vec<_>, _>>()?;
    Run::from_row(row, jobs)
}

/// The state of the latest run of a workflow (`workflow_file`: the path of the file, or its name inside
/// the workflow directory), optionally on one branch; `None` when it never ran. For the status badge.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn latest_status(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    workflow_file: &str,
    branch: Option<&str>,
) -> Result<Option<Status>, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let repository = granted.row().id;
    let git_ref = branch.map(|b| format!("refs/heads/{b}"));
    let mut candidates = vec![workflow_file.to_owned()];
    if !workflow_file.contains('/') {
        candidates.extend(
            super::workflow::WORKFLOW_DIRS
                .iter()
                .map(|d| format!("{d}/{workflow_file}")),
        );
    }
    let mut best: Option<RunRow> = None;
    for file in candidates {
        let found =
            store::latest_run_of_workflow(ctx.store().reader(), repository, &file, git_ref.as_deref())
                .await?;
        if let Some(found) = found
            && best.as_ref().is_none_or(|b| found.id > b.id)
        {
            best = Some(found);
        }
    }
    best.map(|row| status_of(&row.status)).transpose()
}

pub(crate) async fn authorize_write(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<RepoId, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::write(Unit::Code))
        .await?;
    Ok(granted.row().id)
}

// ---- state changes inside a transaction ----

/// The jobs that changed state in a command, for the checks (E22.5).
#[derive(Debug, Default)]
pub(crate) struct Changed {
    pub(crate) jobs: Vec<ActionJobId>,
    /// Runs that are done now (their concurrency group may let the next one start).
    pub(crate) done_runs: Vec<ActionRunId>,
    /// Ephemeral runners that finished their task.
    pub(crate) spent_runners: Vec<cove_store::ids::RunnerId>,
}

pub(crate) async fn set_job(
    tx: &mut cove_store::WriteTx,
    job: &JobRow,
    status: Status,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<(), Error> {
    let started = (status == Status::Running).then_some(now);
    let stopped = status.is_done().then_some(now);
    store::set_job_state(tx, job.id, status.as_str(), started, stopped, now).await?;
    changed.jobs.push(job.id);
    Ok(())
}

/// Moves the blocked jobs of a run forward as far as their needs allow, and refreshes the state of the
/// run. Returns the state of the run.
pub(crate) async fn settle_run(
    tx: &mut cove_store::WriteTx,
    run_id: ActionRunId,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<Status, Error> {
    let run = store::get_run(&mut *tx, run_id).await?.ok_or(Error::Internal)?;
    let held = run.need_approval || (run.status == "blocked" && is_concurrency_held(&mut *tx, &run).await?);
    let jobs = store::jobs_of_run(&mut *tx, run_id).await?;
    let table = jobs
        .iter()
        .map(|j| {
            Ok((
                j.id,
                j.job_key.clone(),
                serde_json::from_str::<Vec<String>>(&j.needs).map_err(|_| Error::Internal)?,
                j.has_condition,
                status_of(&j.status)?,
            ))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut statuses: HashMap<ActionJobId, Status> = table.iter().map(|j| (j.0, j.4)).collect();
    for (id, next) in resolve(&table, held) {
        if let Some(job) = jobs.iter().find(|j| j.id == id) {
            set_job(tx, job, next, now, changed).await?;
            statuses.insert(id, next);
        }
    }
    let all: Vec<Status> = jobs.iter().map(|j| statuses[&j.id]).collect();
    let status = if held && !all.iter().any(|s| s.is_done()) {
        Status::Blocked
    } else {
        aggregate(&all)
    };
    let was_done = status_of(&run.status)?.is_done();
    if status.as_str() != run.status {
        let started =
            (status == Status::Running || status.is_done()).then_some(run.started_at.unwrap_or(now));
        let stopped = status.is_done().then_some(now);
        store::set_run_state(tx, run_id, status.as_str(), started, stopped, now).await?;
        if status.is_done() && !was_done {
            changed.done_runs.push(run_id);
        }
    }
    Ok(status)
}

/// A run in a concurrency group that waits for the runs before it. Such a run is `blocked` without an
/// approval and has a group; it starts when [`release_group`] says so.
async fn is_concurrency_held(tx: &mut cove_store::WriteTx, run: &RunRow) -> Result<bool, Error> {
    if run.concurrency_group.is_empty() {
        return Ok(false);
    }
    let open = store::open_runs_of_group(&mut *tx, run.repository_id, &run.concurrency_group).await?;
    Ok(open
        .iter()
        .any(|other| other.id != run.id && other.status != "blocked" && other.id < run.id))
}

/// After a run of a group ended: the waiting run of the group starts.
pub(crate) async fn release_group(
    tx: &mut cove_store::WriteTx,
    repository: RepoId,
    group: &str,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<(), Error> {
    if group.is_empty() {
        return Ok(());
    }
    let open = store::open_runs_of_group(&mut *tx, repository, group).await?;
    if open.iter().any(|r| r.status != "blocked") {
        return Ok(());
    }
    // The oldest waiting run starts first; there is at most one that was kept.
    if let Some(next) = open.iter().rev().find(|r| !r.need_approval) {
        settle_run(tx, next.id, now, changed).await?;
    }
    Ok(())
}

/// Cancels the jobs of a run that are not done; a running task ends cancelled (its runner learns it with
/// its next report).
pub(crate) async fn cancel_in_tx(
    tx: &mut cove_store::WriteTx,
    run_id: ActionRunId,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<(), Error> {
    let jobs = store::jobs_of_run(&mut *tx, run_id).await?;
    for job in &jobs {
        let status = status_of(&job.status)?;
        if status.is_done() {
            continue;
        }
        if status == Status::Running
            && let Some(task) = job.task_id
        {
            super::tasks::finish_task_in_tx(tx, task, Status::Cancelled, now, changed).await?;
        }
        set_job(tx, job, Status::Cancelled, now, changed).await?;
    }
    // The run is cancelled even when it had no open job (an unapproved run).
    let run = store::get_run(&mut *tx, run_id).await?.ok_or(Error::Internal)?;
    let all: Vec<Status> = store::jobs_of_run(&mut *tx, run_id)
        .await?
        .iter()
        .map(|j| status_of(&j.status))
        .collect::<Result<_, _>>()?;
    let status = aggregate(&all);
    if status.as_str() != run.status {
        let was_done = status_of(&run.status)?.is_done();
        store::set_run_state(
            tx,
            run_id,
            status.as_str(),
            Some(run.started_at.unwrap_or(now)),
            Some(now),
            now,
        )
        .await?;
        if status.is_done() && !was_done {
            changed.done_runs.push(run_id);
        }
    }
    Ok(())
}

/// Ends bookkeeping after a command: concurrency groups of runs that are done start the next, and the
/// version of the tasks moves.
pub(crate) async fn finish_changes(
    tx: &mut cove_store::WriteTx,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<(), Error> {
    let mut handled = 0;
    while handled < changed.done_runs.len() {
        let run_id = changed.done_runs[handled];
        handled += 1;
        if let Some(run) = store::get_run(&mut *tx, run_id).await? {
            let group = run.concurrency_group.clone();
            release_group(tx, run.repository_id, &group, now, changed).await?;
        }
    }
    if !changed.jobs.is_empty() {
        cove_store::actions::bump_tasks_version(tx).await?;
    }
    Ok(())
}

// ---- commands ----

/// Cancels a run: waiting and blocked jobs are cancelled, running ones are stopped.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` `already_done` is not raised: cancelling
/// a finished run changes nothing.
pub async fn cancel_run(ctx: &Ctx, actor: &Actor, repo: RepoRef, number: i64) -> Result<Run, Error> {
    let repository = authorize_write(ctx, actor, &repo).await?;
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    let row = store::get_run_by_number(&mut tx, repository, number)
        .await?
        .ok_or(Error::NotFound)?;
    let mut changed = Changed::default();
    cancel_in_tx(&mut tx, row.id, now, &mut changed).await?;
    finish_changes(&mut tx, now, &mut changed).await?;
    tx.commit().await?;
    super::checks::report(ctx, &changed.jobs).await;
    load_run(ctx, repository, number).await
}

/// Runs a finished run again: every job gets a new attempt (a new task, its own log); the old tasks and
/// their logs stay.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` `not_done` while the run is open.
pub async fn rerun(ctx: &Ctx, actor: &Actor, repo: RepoRef, number: i64) -> Result<Run, Error> {
    let repository = authorize_write(ctx, actor, &repo).await?;
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    let row = store::get_run_by_number(&mut tx, repository, number)
        .await?
        .ok_or(Error::NotFound)?;
    if !status_of(&row.status)?.is_done() {
        return Err(Error::conflict(codes::NOT_DONE));
    }
    if !super::admin::is_enabled(ctx, repository).await? {
        return Err(Error::conflict(codes::DISABLED));
    }
    let mut changed = Changed::default();
    store::reset_run(&mut tx, row.id, Status::Blocked.as_str(), now).await?;
    for job in store::jobs_of_run(&mut tx, row.id).await? {
        store::reset_job(&mut tx, job.id, Status::Blocked.as_str(), now).await?;
        changed.jobs.push(job.id);
    }
    settle_run(&mut tx, row.id, now, &mut changed).await?;
    finish_changes(&mut tx, now, &mut changed).await?;
    tx.commit().await?;
    super::checks::report(ctx, &changed.jobs).await;
    load_run(ctx, repository, number).await
}

/// Approves a run of a pull request that waits for it (a fork's): its jobs may start.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` `not_waiting` when the run does not wait
/// for an approval.
pub async fn approve_run(ctx: &Ctx, actor: &Actor, repo: RepoRef, number: i64) -> Result<Run, Error> {
    let repository = authorize_write(ctx, actor, &repo).await?;
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    let row = store::get_run_by_number(&mut tx, repository, number)
        .await?
        .ok_or(Error::NotFound)?;
    if !row.need_approval {
        return Err(Error::conflict(codes::NOT_WAITING));
    }
    store::approve_run(&mut tx, row.id, actor.user_id(), now).await?;
    let mut changed = Changed::default();
    settle_run(&mut tx, row.id, now, &mut changed).await?;
    finish_changes(&mut tx, now, &mut changed).await?;
    tx.commit().await?;
    super::checks::report(ctx, &changed.jobs).await;
    load_run(ctx, repository, number).await
}

// ---- starting runs ----

/// What starts the runs of one commit.
pub(crate) struct Start {
    pub(crate) repo: RepoFacts,
    pub(crate) repository: RepoId,
    pub(crate) event: EventFacts,
    pub(crate) trigger_user: Option<UserId>,
    pub(crate) need_approval: bool,
    /// The files the event changes, or `None` to find out.
    pub(crate) changed: Option<Vec<String>>,
    /// The base commit of the change, for the files of a pull request.
    pub(crate) compare_base: Option<(String, bool)>,
    /// Plan only this workflow file (a dispatch or a schedule), or all of them.
    pub(crate) only_file: Option<String>,
}

/// Plans and stores the runs a commit starts. Returns the numbers of the runs and the problems of the
/// workflow files.
pub(crate) async fn start_runs(ctx: &Ctx, start: Start) -> Result<(Vec<i64>, Vec<WorkflowProblem>), Error> {
    if discover::skips_workflows(&start.event.commit_message) {
        return Ok((Vec::new(), Vec::new()));
    }
    if !super::admin::is_enabled(ctx, start.repository).await? {
        return Ok((Vec::new(), Vec::new()));
    }
    let files = discover::read_workflow_files(ctx, start.repository, &start.event.sha).await?;
    let off = super::admin::disabled_files(ctx, start.repository).await?;
    // Switched-off and unselected files stay in `files`: they are the library reusable workflows are read
    // from. They are skipped when planning.
    let wanted = |f: &&discover::WorkflowFile| {
        !off.contains(&f.path) && start.only_file.as_ref().is_none_or(|only| &f.path == only)
    };
    if !files.iter().any(|f| wanted(&f)) {
        return Ok((Vec::new(), Vec::new()));
    }
    let wants_paths = files.iter().filter(wanted).any(|f| f.content.contains("paths"));
    let changed = match start.changed.clone() {
        Some(changed) => Some(changed),
        None if wants_paths => match &start.compare_base {
            Some((base, three_dot)) => {
                discover::changed_paths(ctx, start.repository, Some(base), &start.event.sha, *three_dot).await
            }
            None => discover::changed_paths(ctx, start.repository, None, &start.event.sha, false).await,
        },
        None => None,
    };
    let owner = cove_store::repos::get(ctx.store().reader(), start.repository)
        .await?
        .ok_or(Error::NotFound)?
        .owner_id;
    let vars = super::secrets::effective_variables(ctx, start.repository, owner).await?;
    let plan = discover::plan_event_filtered(
        ctx,
        &start.repo,
        &start.event,
        &files,
        changed.as_deref(),
        &vars,
        start.only_file.as_deref(),
        &off,
    );
    if plan.runs.is_empty() {
        return Ok((Vec::new(), plan.problems));
    }
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    let mut changed_jobs = Changed::default();
    let mut numbers = Vec::new();
    for planned in &plan.runs {
        let number = store_run(&mut tx, &start, planned, now, &mut changed_jobs).await?;
        numbers.push(number);
    }
    finish_changes(&mut tx, now, &mut changed_jobs).await?;
    tx.commit().await?;
    super::checks::report(ctx, &changed_jobs.jobs).await;
    Ok((numbers, plan.problems))
}

async fn store_run(
    tx: &mut cove_store::WriteTx,
    start: &Start,
    planned: &PlannedRun,
    now: Timestamp,
    changed: &mut Changed,
) -> Result<i64, Error> {
    let event = &start.event;
    let (group, cancel) = planned
        .plan
        .concurrency
        .as_ref()
        .map_or(("", false), |c| (c.group.as_str(), c.cancel_in_progress));
    // The runs of the group before this one.
    let mut held = false;
    if !group.is_empty() {
        let open = store::open_runs_of_group(&mut *tx, start.repository, group).await?;
        for earlier in &open {
            if cancel || earlier.status == "blocked" {
                // Cancelling the run in progress, or dropping a run that only waited: only the newest
                // waiting run of a group is kept.
                cancel_in_tx(tx, earlier.id, now, changed).await?;
            }
        }
        if !cancel {
            let open = store::open_runs_of_group(&mut *tx, start.repository, group).await?;
            held = open.iter().any(|r| r.status != "blocked");
        }
    }
    let title = planned
        .plan
        .run_name
        .clone()
        .or_else(|| (event.name == "pull_request").then(|| event.pull_title.clone()))
        .unwrap_or_else(|| {
            event
                .commit_message
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_owned()
        });
    let title: String = title.chars().take(255).collect();
    let payload = serde_json::to_string(&event_payload_of(start)).map_err(|_| Error::Internal)?;
    let (run_id, number) = store::insert_run(
        tx,
        &NewRun {
            repository: start.repository,
            workflow_file: &planned.file,
            workflow_name: &planned.name,
            title: &title,
            event: &event.name,
            event_payload: &payload,
            git_ref: &event.git_ref,
            commit_sha: &event.sha,
            trigger_user: start.trigger_user,
            status: Status::Blocked.as_str(),
            need_approval: start.need_approval,
            concurrency_group: group,
            cancel_in_progress: cancel,
            now,
        },
    )
    .await?;
    for job in &planned.plan.jobs {
        let needs = serde_json::to_string(&job.needs).map_err(|_| Error::Internal)?;
        let runs_on = serde_json::to_string(&job.runs_on).map_err(|_| Error::Internal)?;
        let status = if job.skipped {
            Status::Skipped
        } else {
            Status::Blocked
        };
        let id = store::insert_job(
            tx,
            &NewJob {
                run: run_id,
                repository: start.repository,
                job_key: &job.key,
                name: &job.name,
                needs: &needs,
                runs_on: &runs_on,
                workflow_payload: &job.payload,
                has_condition: job.has_condition,
                status: status.as_str(),
                timeout_minutes: i64::from(job.timeout_minutes),
                now,
            },
        )
        .await?;
        changed.jobs.push(id);
    }
    if held {
        // Waits for the group: marked by the group and a blocked state; settle keeps it blocked.
        store::set_run_state(tx, run_id, Status::Blocked.as_str(), None, None, now).await?;
    }
    settle_run(tx, run_id, now, changed).await?;
    Ok(number)
}

/// The stored `github.event` of a run.
fn event_payload_of(start: &Start) -> serde_json::Value {
    serde_json::json!({
        "event_name": start.event.name,
        "ref": start.event.git_ref,
        "sha": start.event.sha,
        "before": start.event.before,
        "base_ref": start.event.base_ref,
        "head_ref": start.event.head_ref,
        "action": start.event.action,
        "pull_number": start.event.pull_number,
        "pull_title": start.event.pull_title,
        "actor": start.event.actor,
        "commit_message": start.event.commit_message,
        "extra": start.event.extra,
        "inputs": start.event.inputs,
    })
}

/// The facts of a repository for contexts.
pub(crate) async fn repo_facts(ctx: &Ctx, repository: RepoId) -> Result<RepoFacts, Error> {
    let row = cove_store::repos::get(ctx.store().reader(), repository)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(RepoFacts {
        owner: row.owner_name,
        name: row.name,
        default_branch: row.default_branch,
        private: row.visibility == "private",
    })
}

pub(super) async fn actor_name(ctx: &Ctx, actor: ActorRef) -> (Option<UserId>, String) {
    let Some(user) = actor.user() else {
        return (None, "system".to_owned());
    };
    let name = cove_store::users::get(ctx.store().reader(), user)
        .await
        .ok()
        .flatten()
        .map_or_else(|| "unknown".to_owned(), |u| u.name);
    (Some(user), name)
}

pub(super) async fn commit_message(ctx: &Ctx, repository: RepoId, commit: &str) -> String {
    code::get_commit(
        ctx,
        &Actor::System,
        GetCommit {
            repo: RepoRef::Id(repository),
            rev: Some(commit.to_owned()),
            containing: false,
        },
    )
    .await
    .ok()
    .and_then(|details| details.commit.message)
    .unwrap_or_default()
}

/// Starts the workflows a push triggers: for every branch or tag the push created or moved.
pub async fn on_push(ctx: &Ctx, pushed: &RepositoryPushed, by: ActorRef) -> Result<(), Error> {
    let repo = repo_facts(ctx, pushed.repository).await?;
    let (user, actor) = actor_name(ctx, by).await;
    for update in &pushed.refs {
        let Some(new) = &update.new else { continue };
        if !update.name.starts_with("refs/heads/") && !update.name.starts_with("refs/tags/") {
            continue;
        }
        let message = commit_message(ctx, pushed.repository, new).await;
        let event = EventFacts {
            name: "push".to_owned(),
            git_ref: update.name.clone(),
            sha: new.clone(),
            before: update.old.clone(),
            base_ref: String::new(),
            head_ref: String::new(),
            action: None,
            pull_number: None,
            pull_title: String::new(),
            actor: actor.clone(),
            commit_message: message,
            extra: serde_json::Value::Null,
            inputs: serde_json::Value::Null,
        };
        let compare_base = update.old.clone().map(|old| (old, false));
        let (_, problems) = start_runs(
            ctx,
            Start {
                repo: repo.clone(),
                repository: pushed.repository,
                event,
                trigger_user: user,
                need_approval: false,
                changed: None,
                compare_base,
                only_file: None,
            },
        )
        .await?;
        for problem in problems {
            tracing::info!(repository = %pushed.repository, path = %problem.path, "a workflow cannot be used");
        }
    }
    Ok(())
}

/// Starts the workflows of a pull request (`action`: `opened` or `synchronize`).
pub async fn on_pull_request(
    ctx: &Ctx,
    change: &IssueChange,
    action: &str,
    by: ActorRef,
) -> Result<(), Error> {
    let Some(pull) = cove_store::pulls::get(ctx.store().reader(), change.issue).await? else {
        return Ok(());
    };
    let Some(issue) = cove_store::issues::get_by_id(ctx.store().reader(), change.issue).await? else {
        return Ok(());
    };
    if pull.is_draft {
        // Gitea runs workflows for drafts too; so do we.
    }
    let repo = repo_facts(ctx, change.repository).await?;
    let (user, actor) = actor_name(ctx, by).await;
    let message = commit_message(ctx, change.repository, &pull.head_commit).await;
    // A pull request from another repository by someone who may not write here waits for a maintainer.
    let need_approval =
        pull.is_cross_repository() && !may_write(ctx, change.repository, issue.author_id).await;
    let event = EventFacts {
        name: "pull_request".to_owned(),
        git_ref: format!("refs/pull/{}/head", change.number),
        sha: pull.head_commit.clone(),
        before: None,
        base_ref: pull.base_branch.clone(),
        head_ref: pull.head_branch.clone(),
        action: Some(action.to_owned()),
        pull_number: Some(change.number),
        pull_title: issue.title.clone(),
        actor,
        commit_message: message,
        extra: serde_json::Value::Null,
        inputs: serde_json::Value::Null,
    };
    start_runs(
        ctx,
        Start {
            repo,
            repository: change.repository,
            event,
            trigger_user: user.or(issue.author_id),
            need_approval,
            changed: None,
            compare_base: Some((pull.base_commit.clone(), true)),
            only_file: None,
        },
    )
    .await?;
    Ok(())
}

/// Whether `user` may write the code of the repository (by their own rights).
pub(super) async fn may_write(ctx: &Ctx, repository: RepoId, user: Option<UserId>) -> bool {
    let Some(user) = user else { return false };
    let Ok(Some(row)) = cove_store::repos::get(ctx.store().reader(), repository).await else {
        return false;
    };
    let is_admin = cove_store::users::get(ctx.store().reader(), user)
        .await
        .ok()
        .flatten()
        .is_some_and(|u| u.is_admin);
    access::user_may(
        Db::Reader(ctx.store()),
        &row,
        user,
        is_admin,
        Wanted::write(Unit::Code),
    )
    .await
    .unwrap_or(false)
}

/// The move of the head of a pull request: starts the `synchronize` runs.
pub async fn on_pull_head_moved(ctx: &Ctx, moved: &PullRequestHeadMoved, by: ActorRef) -> Result<(), Error> {
    on_pull_request(ctx, &moved.issue, "synchronize", by).await
}

// ---- the reaper ----

/// Ends what nobody works on any more: tasks whose runner went silent or that run too long fail, jobs
/// that wait for a runner for a day are cancelled. Returns how many tasks and jobs it ended.
pub async fn reap(ctx: &Ctx) -> Result<(u32, u32), Error> {
    let now = ctx.now();
    let ago = |d: Duration| Timestamp::from_unix_millis(now.as_unix_millis() - d.as_millis() as i64);
    let mut tasks = 0;
    let mut jobs = 0;
    let mut tx = ctx.store().write().await?;
    let mut changed = Changed::default();
    let mut stale = store::stale_tasks(&mut tx, ago(ZOMBIE_TASK_TIMEOUT), 100).await?;
    stale.extend(store::endless_tasks(&mut tx, ago(ENDLESS_TASK_TIMEOUT), 100).await?);
    let mut seen = Vec::new();
    for task in stale {
        if seen.contains(&task.id) {
            continue;
        }
        seen.push(task.id);
        super::tasks::fail_task_in_tx(&mut tx, task.id, now, &mut changed).await?;
        tasks += 1;
    }
    for job in store::abandoned_jobs(&mut tx, ago(ABANDONED_JOB_TIMEOUT), 100).await? {
        set_job(&mut tx, &job, Status::Cancelled, now, &mut changed).await?;
        settle_run(&mut tx, job.run_id, now, &mut changed).await?;
        jobs += 1;
    }
    finish_changes(&mut tx, now, &mut changed).await?;
    tx.commit().await?;
    super::checks::report(ctx, &changed.jobs).await;
    Ok((tasks, jobs))
}

// ---- the event subscriber ----

/// The event subscriber that starts runs: made before the context (the bus is part of it), registered with
/// [`subscribe`](Self::subscribe) and bound to the context with [`bind`](Self::bind). Cheap to clone.
#[derive(Clone, Default)]
pub struct RunTracker {
    ctx: std::sync::Arc<std::sync::OnceLock<crate::ctx::WeakCtx>>,
}

impl std::fmt::Debug for RunTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunTracker")
            .field("bound", &self.ctx.get().is_some())
            .finish()
    }
}

impl RunTracker {
    /// A tracker that is not bound yet; until [`bind`](Self::bind) it ignores events.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the task subscriber `actions`: pushes, new pull requests and moves of their heads start
    /// the workflows of the commit.
    pub fn subscribe(&self, builder: crate::events::EventBusBuilder) -> crate::events::EventBusBuilder {
        let tracker = self.clone();
        builder.task("actions", move |envelope| {
            let tracker = tracker.clone();
            async move { tracker.handle(&envelope).await }
        })
    }

    /// Tells the tracker which context to work on (it holds it weakly).
    pub fn bind(&self, ctx: &Ctx) {
        let _ = self.ctx.set(ctx.downgrade());
    }

    async fn handle(&self, envelope: &crate::events::Envelope) -> crate::events::SubscriberResult {
        use crate::events::Event;
        let Some(ctx) = self.ctx.get().and_then(crate::ctx::WeakCtx::upgrade) else {
            return Ok(());
        };
        match &envelope.event {
            Event::RepositoryPushed(pushed) => on_push(&ctx, pushed, envelope.actor).await?,
            Event::IssueOpened(change) => on_pull_request(&ctx, change, "opened", envelope.actor).await?,
            Event::PullRequestHeadMoved(moved) => on_pull_head_moved(&ctx, moved, envelope.actor).await?,
            _ => {}
        }
        super::events::on_event(&ctx, &envelope.event, envelope.actor).await?;
        Ok(())
    }
}
