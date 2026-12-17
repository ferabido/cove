//! Repository insights (E17.8): who contributed, how often the default branch changed per week, how many
//! lines were added and removed per week, and a commit graph. Developer documentation:
//! `docs/dev/activity.md`, section "Repository insights".
//!
//! The numbers are computed by a job ([`JOB`], [`run_job`]) that walks the history of the default branch with
//! the library's log and diff calls and stores one JSON document per repository (`repository_insights`,
//! migration 0128). Reading ([`get_repository_insights`]) never walks: it returns the stored document,
//! says whether it is for the current tip, and queues the job when it is not.
//!
//! The walk is bounded: at most [`MAX_COMMITS`] commits are counted for contributors and commit frequency,
//! and line counts come from the newest [`MAX_DIFF_COMMITS`] non-merge commits (the document says so in
//! `truncated` and `diff_commits`). Merge commits add no lines.

mod graph;

use std::collections::HashMap;
use std::time::Duration;

use cove_git::code::{DiffBase, DiffDetail, DiffRequest, LogQuery, LogResume, Whitespace};
use cove_store::ids::RepoId;
use cove_store::jobs::NewJob;
use serde::{Deserialize, Serialize};

pub use graph::GraphCommit;

use crate::actor::Actor;
use crate::code::authorize;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::repos::RepoRef;

/// The name of the job that computes the statistics; register [`run_job`] under it.
pub const JOB: &str = "insights.compute";

/// The most commits the walk counts.
pub const MAX_COMMITS: usize = 20_000;
/// The most commits whose diff is counted for the code frequency.
pub const MAX_DIFF_COMMITS: usize = 400;
/// The commits of the graph.
pub const GRAPH_COMMITS: usize = 100;
/// The most contributors stored (the busiest).
pub const MAX_CONTRIBUTORS: usize = 100;
/// The most weeks stored (the newest).
pub const MAX_WEEKS: usize = 260;

const PAGE: usize = 500;
const WEEK: i64 = 7 * 24 * 3600;
/// Unix time 0 is a Thursday; weeks start on Monday.
const MONDAY_SHIFT: i64 = 3 * 24 * 3600;
const LOG_TIMEOUT: Duration = Duration::from_secs(60);
const DIFF_TIMEOUT: Duration = Duration::from_secs(20);

/// A person who wrote commits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contributor {
    /// The name of the newest commit.
    pub name: String,
    /// The e-mail address, as written (people are told apart by it, ignoring case).
    pub email: String,
    /// Commits.
    pub commits: u64,
    /// Lines added, over the commits whose diff was counted.
    pub insertions: u64,
    /// Lines removed, over the commits whose diff was counted.
    pub deletions: u64,
    /// The first commit, Unix seconds.
    pub first: i64,
    /// The latest commit, Unix seconds.
    pub last: i64,
}

/// One week of the default branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Week {
    /// Monday 00:00 UTC of the week, Unix seconds.
    pub start: i64,
    /// Commits of the week.
    pub commits: u64,
    /// Lines added by the counted commits of the week.
    pub insertions: u64,
    /// Lines removed by the counted commits of the week.
    pub deletions: u64,
}

/// The statistics of a repository's default branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Insights {
    /// The tip they are for (hex).
    pub commit: String,
    /// The branch.
    pub branch: String,
    /// When they were computed, Unix milliseconds.
    pub computed_at: i64,
    /// Commits counted.
    pub commits: u64,
    /// The history is longer than [`MAX_COMMITS`]; older commits are not counted.
    pub truncated: bool,
    /// Commits whose diff was counted for the line numbers.
    pub diff_commits: u64,
    /// The busiest contributors, most commits first.
    pub contributors: Vec<Contributor>,
    /// The weeks from the first to the last commit (at most [`MAX_WEEKS`], the newest), oldest first.
    pub weeks: Vec<Week>,
    /// The newest commits with their lanes.
    pub graph: Vec<GraphCommit>,
}

/// Whether the statistics are for the current tip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InsightsState {
    /// For the tip of the default branch.
    Current,
    /// For an older tip; a job refreshes them.
    Stale,
    /// Nothing is computed yet; a job was queued.
    Pending,
    /// The repository has no commits on its default branch.
    Empty,
}

/// What [`get_repository_insights`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InsightsView {
    /// How up to date `insights` is.
    pub state: InsightsState,
    /// The statistics, when there are any.
    pub insights: Option<Insights>,
}

/// The statistics of the default branch of a repository the actor may read.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (the access to the code unit); `Internal`.
pub async fn get_repository_insights(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<InsightsView, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let branch = granted.row().default_branch.clone();
    let tip = match tip_of(ctx, id, &branch).await? {
        Some(tip) => tip,
        None => {
            return Ok(InsightsView {
                state: InsightsState::Empty,
                insights: None,
            });
        }
    };
    let stored = cove_store::insights::get(ctx.store().reader(), id)
        .await?
        .and_then(|row| serde_json::from_str::<Insights>(&row.data).ok());
    match stored {
        Some(insights) if insights.commit == tip && insights.branch == branch => Ok(InsightsView {
            state: InsightsState::Current,
            insights: Some(insights),
        }),
        other => {
            queue(ctx, id).await?;
            Ok(InsightsView {
                state: if other.is_some() {
                    InsightsState::Stale
                } else {
                    InsightsState::Pending
                },
                insights: other,
            })
        }
    }
}

async fn tip_of(ctx: &Ctx, id: RepoId, branch: &str) -> Result<Option<String>, Error> {
    match ctx
        .repos()
        .resolve_revision(
            id.get(),
            &format!("refs/heads/{branch}"),
            library_deadline(Duration::from_secs(10)),
        )
        .await
    {
        Ok(rev) => Ok(Some(rev.commit.to_hex())),
        Err(cove_git::GitError::RevisionNotFound | cove_git::GitError::NotFound) => Ok(None),
        Err(error) => Err(git_failed(id, &error)),
    }
}

fn git_failed(id: RepoId, error: &cove_git::GitError) -> Error {
    if matches!(error, cove_git::GitError::DeadlineExceeded) {
        tracing::warn!(repo = %id, "the insights ran out of time");
        return Error::DeadlineExceeded;
    }
    tracing::error!(repo = %id, error = %error, "cannot compute the insights");
    Error::Internal
}

#[derive(Serialize, Deserialize)]
struct Payload {
    repo: i64,
}

/// Queues the job for a repository (not twice while one is pending or running).
pub async fn queue(ctx: &Ctx, id: RepoId) -> Result<(), Error> {
    let job = NewJob::new(JOB)
        .payload(&Payload { repo: id.get() })
        .map_err(|_| Error::Internal)?
        .unique(format!("{JOB}:{}", id.get()))
        .max_attempts(3);
    crate::jobs::enqueue(ctx, &Actor::System, &job).await?;
    Ok(())
}

/// What [`compute`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Computed {
    /// The repository is gone.
    Gone,
    /// The stored statistics are for the current tip already.
    Current,
    /// New statistics were stored.
    Stored,
    /// There is no history; stored statistics were removed.
    Cleared,
}

/// Computes and stores the statistics of repository `id`. **Internal**: no actor, no permission check; the
/// job calls it.
///
/// Errors: `DeadlineExceeded`, `Internal`.
pub async fn compute(ctx: &Ctx, id: RepoId) -> Result<Computed, Error> {
    let Some(row) = cove_store::repos::get(ctx.store().reader(), id).await? else {
        return Ok(Computed::Gone);
    };
    let branch = row.default_branch.clone();
    let Some(tip) = tip_of(ctx, id, &branch).await? else {
        let mut uow = ctx.write(&Actor::System).await?;
        cove_store::insights::delete(uow.tx(), id).await?;
        uow.commit().await?;
        return Ok(Computed::Cleared);
    };
    if let Some(stored) = cove_store::insights::get(ctx.store().reader(), id).await?
        && stored.commit_id == tip
        && stored.branch == branch
    {
        return Ok(Computed::Current);
    }
    let insights = walk(ctx, id, &tip, &branch).await?;
    let json = serde_json::to_string(&insights).map_err(|_| Error::Internal)?;
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    match cove_store::insights::put(uow.tx(), id, &tip, &branch, &json, now).await {
        Ok(()) => {}
        Err(cove_store::StoreError::ForeignKey { .. }) => return Ok(Computed::Gone),
        Err(e) => return Err(e.into()),
    }
    uow.commit().await?;
    Ok(Computed::Stored)
}

async fn walk(ctx: &Ctx, id: RepoId, tip: &str, branch: &str) -> Result<Insights, Error> {
    let git = ctx.repos();
    let mut people: HashMap<String, Contributor> = HashMap::new();
    let mut weeks: HashMap<i64, Week> = HashMap::new();
    let mut graph_rows = Vec::new();
    let (mut commits, mut diffed) = (0usize, 0usize);
    let mut truncated = false;
    let mut resume: Option<LogResume> = None;
    'pages: loop {
        let page = git
            .log(
                id.get(),
                LogQuery {
                    rev: tip.to_owned(),
                    resume: resume.take(),
                    limit: PAGE,
                    ..Default::default()
                },
                library_deadline(LOG_TIMEOUT),
            )
            .await
            .map_err(|e| git_failed(id, &e))?;
        for commit in &page.items {
            if commits >= MAX_COMMITS {
                truncated = true;
                break 'pages;
            }
            commits += 1;
            let time = commit.author.time.unwrap_or(0);
            let start = time - (time + MONDAY_SHIFT).rem_euclid(WEEK);
            let week = weeks.entry(start).or_insert(Week {
                start,
                commits: 0,
                insertions: 0,
                deletions: 0,
            });
            week.commits += 1;
            let (mut insertions, mut deletions) = (0u64, 0u64);
            if commit.parents.len() <= 1 && diffed < MAX_DIFF_COMMITS {
                diffed += 1;
                if let Some(totals) = diff_totals(ctx, id, &commit.id.to_hex()).await? {
                    insertions = totals.0;
                    deletions = totals.1;
                }
                week.insertions += insertions;
                week.deletions += deletions;
            }
            let key = commit.author.email.to_lowercase();
            let person = people.entry(key).or_insert_with(|| Contributor {
                name: commit.author.name.clone(),
                email: commit.author.email.clone(),
                commits: 0,
                insertions: 0,
                deletions: 0,
                first: time,
                last: time,
            });
            person.commits += 1;
            person.insertions += insertions;
            person.deletions += deletions;
            person.first = person.first.min(time);
            person.last = person.last.max(time);
            if graph_rows.len() < GRAPH_COMMITS {
                graph_rows.push(graph::Row {
                    id: commit.id.to_hex(),
                    summary: commit.summary().to_owned(),
                    author: commit.author.name.clone(),
                    time,
                    parents: commit.parents.iter().map(cove_git::ObjectId::to_hex).collect(),
                });
            }
        }
        match page.next {
            Some(next) => resume = Some(next),
            None => break,
        }
    }
    let mut contributors: Vec<Contributor> = people.into_values().collect();
    contributors.sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.email.cmp(&b.email)));
    contributors.truncate(MAX_CONTRIBUTORS);
    Ok(Insights {
        commit: tip.to_owned(),
        branch: branch.to_owned(),
        computed_at: ctx.now().as_unix_millis(),
        commits: commits as u64,
        truncated,
        diff_commits: diffed as u64,
        contributors,
        weeks: fill_weeks(weeks),
        graph: graph::layout(graph_rows),
    })
}

/// The weeks in order without gaps, the newest [`MAX_WEEKS`].
fn fill_weeks(mut found: HashMap<i64, Week>) -> Vec<Week> {
    let (Some(&first), Some(&last)) = (found.keys().min(), found.keys().max()) else {
        return Vec::new();
    };
    let first = first.max(last - (MAX_WEEKS as i64 - 1) * WEEK);
    let mut out = Vec::new();
    let mut start = first;
    while start <= last {
        out.push(found.remove(&start).unwrap_or(Week {
            start,
            commits: 0,
            insertions: 0,
            deletions: 0,
        }));
        start += WEEK;
    }
    out
}

/// Lines added and removed by a commit against its first parent; `None` when the library cannot tell.
async fn diff_totals(ctx: &Ctx, id: RepoId, commit: &str) -> Result<Option<(u64, u64)>, Error> {
    let result = ctx
        .repos()
        .diff(
            id.get(),
            DiffRequest {
                old: DiffBase::Parent(0),
                new: commit.to_owned(),
                paths: Vec::new(),
                renames: false,
                copies: false,
                whitespace: Whitespace::Exact,
                ignore_blank_lines: false,
                context: 0,
                detail: DiffDetail::Stats,
                after: None,
                files: 1,
                max_lines: 1,
                max_hunk_lines: 1,
                totals: true,
                totals_budget: Duration::from_secs(10),
            },
            library_deadline(DIFF_TIMEOUT),
        )
        .await;
    match result {
        Ok(done) => Ok(done.totals.map(|t| (t.insertions as u64, t.deletions as u64))),
        Err(cove_git::GitError::DeadlineExceeded) => Ok(None),
        Err(e) => Err(git_failed(id, &e)),
    }
}

/// Why [`run_job`] failed: whether trying again can help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFailure {
    /// A later attempt may succeed.
    pub retryable: bool,
    /// What went wrong, for the job's `last_error`.
    pub message: String,
}

/// The handler of the job [`JOB`]; `payload` is the job's JSON text. A repository that is gone is success.
pub async fn run_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let Payload { repo } = serde_json::from_str(payload).map_err(|e| JobFailure {
        retryable: false,
        message: format!("invalid payload: {e}"),
    })?;
    match compute(ctx, RepoId::new(repo)).await {
        Ok(_) => Ok(()),
        Err(e) => Err(JobFailure {
            retryable: matches!(e, Error::DeadlineExceeded | Error::Internal),
            message: e.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weeks_start_on_monday_utc() {
        // 2026-12-17 is a Thursday; its week starts on Monday 2026-12-14 00:00 UTC.
        let thursday = 1_797_508_800; // 2026-12-17 12:00:00 UTC
        let start = thursday - (thursday + MONDAY_SHIFT).rem_euclid(WEEK);
        assert_eq!(start, 1_797_206_400); // 2026-12-14 00:00:00 UTC
        assert_eq!((start + 3 * 86_400 - 0) % 86_400, 0);
    }

    #[test]
    fn gaps_between_weeks_are_filled_and_the_newest_are_kept() {
        let week = |start: i64| Week {
            start,
            commits: 1,
            insertions: 0,
            deletions: 0,
        };
        let found: HashMap<i64, Week> = [(0, week(0)), (3 * WEEK, week(3 * WEEK))].into();
        let weeks = fill_weeks(found);
        assert_eq!(weeks.iter().map(|w| w.commits).collect::<Vec<_>>(), [1, 0, 0, 1]);
        let many: HashMap<i64, Week> = [(0, week(0)), (400 * WEEK, week(400 * WEEK))].into();
        let kept = fill_weeks(many);
        assert_eq!(kept.len(), MAX_WEEKS);
        assert_eq!(kept.last().unwrap().start, 400 * WEEK);
    }
}
