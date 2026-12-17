//! Reading logs and the structure of a run (E22.4).
//!
//! | Function | Who may |
//! |---|---|
//! | [`get_job_log`] | whoever may read the code of the repository |
//!
//! A job's log is the log of its current task (the latest attempt). A query asks for a range of lines, the
//! tail or the lines that contain a text; the answer also carries the steps (name, state, the lines that
//! belong to them) so a view can fold them, and whether the log is complete.

use cove_store::Timestamp;
use cove_store::actions::{logs as store_logs, runs as store};
use cove_store::ids::{ActionJobId, ActionTaskId};
use serde::Serialize;

use super::runs::{Job, Status};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::repos::RepoRef;

/// The most lines one query returns.
pub const LINES_MAX: u32 = 1000;
/// The longest search text (bytes).
pub const SEARCH_MAX_BYTES: usize = 200;

/// What to read of a log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogQuery {
    /// Up to `limit` lines from index `from` on.
    Range {
        /// The first index.
        from: i64,
        /// How many lines at most (1 to [`LINES_MAX`]).
        limit: u32,
    },
    /// The last `count` lines.
    Tail {
        /// How many lines at most (1 to [`LINES_MAX`]).
        count: u32,
    },
    /// The lines that contain `text` (ASCII case-insensitive).
    Search {
        /// The text.
        text: String,
        /// The first index.
        from: i64,
        /// How many lines at most (1 to [`LINES_MAX`]).
        limit: u32,
    },
}

/// A line of a log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LogLine {
    /// The index, from 0.
    pub line: i64,
    /// When the runner logged it.
    pub time: Timestamp,
    /// The text, with the ANSI escape sequences the program wrote (user content).
    pub text: String,
}

/// A step of a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Step {
    /// The display position.
    pub position: i64,
    /// The name (user content).
    pub name: String,
    /// `pre`, `main`, `post`, or empty.
    pub stage: String,
    /// The state.
    pub status: Status,
    /// The first line of the step.
    pub log_index: i64,
    /// How many lines it has.
    pub log_length: i64,
    /// Started.
    pub started_at: Option<Timestamp>,
    /// Ended.
    pub stopped_at: Option<Timestamp>,
}

/// The log of a job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct JobLog {
    /// The job.
    pub job: Job,
    /// The steps, in display order; empty before the runner reported any.
    pub steps: Vec<Step>,
    /// The lines the query asks for.
    pub lines: Vec<LogLine>,
    /// How many lines the log has now.
    pub total: i64,
    /// Nothing more will come: the job is done and the runner sent its last line.
    pub complete: bool,
}

fn clamp(limit: u32) -> u32 {
    limit.clamp(1, LINES_MAX)
}

/// The log of a job of a run, or a part of it.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the run, the job, or one of another repository);
/// `Invalid` `too_long` for a search text over 200 bytes, `required` for an empty one.
pub async fn get_job_log(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    run_number: i64,
    job: ActionJobId,
    query: LogQuery,
) -> Result<JobLog, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let repository = granted.row().id;
    if let LogQuery::Search { text, .. } = &query {
        if text.is_empty() {
            return Err(Error::invalid("text", codes::REQUIRED));
        }
        if text.len() > SEARCH_MAX_BYTES {
            return Err(Error::invalid("text", codes::TOO_LONG));
        }
    }
    let db = ctx.store().reader();
    let run = store::get_run_by_number(db, repository, run_number)
        .await?
        .ok_or(Error::NotFound)?;
    let row = store::get_job(db, job)
        .await?
        .filter(|j| j.run_id == run.id)
        .ok_or(Error::NotFound)?;
    let task = match row.task_id {
        Some(id) => store::get_task(db, id).await?,
        None => None,
    };
    let job = Job::from_row(row)?;
    let Some(task) = task else {
        return Ok(JobLog {
            complete: job.status.is_done(),
            job,
            steps: Vec::new(),
            lines: Vec::new(),
            total: 0,
        });
    };
    let id: ActionTaskId = task.id;
    let found = match &query {
        LogQuery::Range { from, limit } => store_logs::range(db, id, (*from).max(0), clamp(*limit)).await?,
        LogQuery::Tail { count } => store_logs::tail(db, id, clamp(*count)).await?,
        LogQuery::Search { text, from, limit } => {
            store_logs::search(db, id, text, (*from).max(0), clamp(*limit)).await?
        }
    };
    let steps = store::steps_of_task(db, id)
        .await?
        .into_iter()
        .map(|s| {
            Ok(Step {
                position: s.position,
                name: s.name,
                stage: s.stage,
                status: super::runs::status_of(&s.status)?,
                log_index: s.log_index,
                log_length: s.log_length,
                started_at: s.started_at,
                stopped_at: s.stopped_at,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(JobLog {
        complete: job.status.is_done() && task.log_complete,
        job,
        steps,
        total: task.log_length,
        lines: found
            .into_iter()
            .map(|l| LogLine {
                line: l.line,
                time: l.logged_at,
                text: l.content,
            })
            .collect(),
    })
}

/// The log of a job given by its id alone (the REST API names no run), of the repository `repo`.
///
/// Errors: as [`get_job_log`]; `NotFound` for a job of another repository.
pub async fn get_job_log_by_id(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    job: ActionJobId,
    query: LogQuery,
) -> Result<JobLog, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let db = ctx.store().reader();
    let row = store::get_job(db, job)
        .await?
        .filter(|j| j.repository_id == granted.row().id)
        .ok_or(Error::NotFound)?;
    let run = store::get_run(db, row.run_id).await?.ok_or(Error::NotFound)?;
    get_job_log(ctx, actor, repo, run.run_number, job, query).await
}
