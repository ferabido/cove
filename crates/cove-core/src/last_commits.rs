//! The last-commit cache (E07.6): for a directory of a commit, the commit that last changed each entry
//! (what a tree page shows next to every file). Developer documentation: `docs/dev/code-cache.md`.
//!
//! **Internal, no MCP tool, no permission check.** [`last_commits_for_dir`] is called by the services that
//! list a directory, *after* they checked that the actor may read the repository: it takes no `Actor` and
//! trusts its caller. Never expose it to an interface directly.
//!
//! | Step | What happens |
//! |---|---|
//! | hit | the map for `(repository, commit, dir)` is in the table: returned without a library call |
//! | reuse | the directory's tree id at the commit equals the one at its first parent *and* the parent's map is cached: the map is copied (nothing changed in the directory, so no entry's last commit changed) |
//! | compute | one library walk with the short budget (`last_commits.quick_budget_ms`); a complete map is stored |
//! | partial | the walk ran out of budget: the entries found so far are returned (`complete == false`), and a job `last_commits.fill` computes the whole map with the long budget (`last_commits.job_budget_secs`) and stores it, so the next call is a hit |
//!
//! Only complete maps are stored and rows are immutable (the history below a commit never changes). The
//! table is capped (`last_commits.cache_bytes`): every store evicts the least recently used rows above the
//! cap. A hit refreshes `last_used_at` at most every ten minutes, so reads stay off the write lock.
//! Rows of a deleted repository go with it (`ON DELETE CASCADE`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cove_store::StoreError;
use cove_store::ids::RepoId;
use cove_store::jobs::{Enqueued, NewJob};
use cove_store::last_commits as store;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};

/// The name of the job that completes an incomplete map; register [`run_job`] under it.
pub const JOB: &str = "last_commits.fill";

/// Longest time one library call of the short path may take, besides the budget.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// A hit refreshes the row's last-used time when it is older than this.
const TOUCH_AFTER: Duration = Duration::from_secs(10 * 60);

/// Settings of the cache (`last_commits.*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastCommitPolicy {
    /// The most the cache may hold, in estimated bytes. 0 switches the cache and its jobs off: every call
    /// computes with the short budget and nothing is stored.
    pub cache_bytes: u64,
    /// How long a call may walk the history before it answers with a partial map.
    pub quick_budget: Duration,
    /// How long the job may walk.
    pub job_budget: Duration,
}

impl Default for LastCommitPolicy {
    fn default() -> Self {
        LastCommitPolicy {
            cache_bytes: 256 * 1024 * 1024,
            quick_budget: Duration::from_millis(150),
            job_budget: Duration::from_secs(120),
        }
    }
}

/// The live state in the context: the policy and the counters.
#[derive(Default)]
pub(crate) struct State {
    policy: std::sync::RwLock<LastCommitPolicy>,
    counters: Counters,
}

impl State {
    pub(crate) fn new(policy: LastCommitPolicy) -> State {
        State {
            policy: std::sync::RwLock::new(policy),
            counters: Counters::default(),
        }
    }

    fn policy(&self) -> LastCommitPolicy {
        *self.policy.read().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    reused: AtomicU64,
    computed: AtomicU64,
    partial: AtomicU64,
    jobs_queued: AtomicU64,
    jobs_completed: AtomicU64,
    evicted_rows: AtomicU64,
}

/// Counters of the cache since the start, for tests and the metrics endpoint ([`Ctx::last_commit_stats`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LastCommitStats {
    /// Calls answered from the table.
    pub hits: u64,
    /// Calls answered by copying the map of the parent commit.
    pub reused: u64,
    /// Calls that walked the history and finished in the short budget.
    pub computed: u64,
    /// Calls that ran out of the short budget and answered partially.
    pub partial: u64,
    /// Jobs queued (not counting duplicates).
    pub jobs_queued: u64,
    /// Jobs that stored a complete map.
    pub jobs_completed: u64,
    /// Rows evicted by the size cap.
    pub evicted_rows: u64,
}

impl Ctx {
    /// The settings of the last-commit cache.
    pub fn last_commit_policy(&self) -> LastCommitPolicy {
        self.last_commits_state().policy()
    }

    /// Replaces the settings of the last-commit cache at run time (what is cached stays; a smaller cap
    /// takes effect at the next store).
    pub fn set_last_commit_policy(&self, policy: LastCommitPolicy) {
        *self
            .last_commits_state()
            .policy
            .write()
            .unwrap_or_else(|e| e.into_inner()) = policy;
    }

    /// The counters of the last-commit cache.
    pub fn last_commit_stats(&self) -> LastCommitStats {
        let c = &self.last_commits_state().counters;
        LastCommitStats {
            hits: c.hits.load(Ordering::Relaxed),
            reused: c.reused.load(Ordering::Relaxed),
            computed: c.computed.load(Ordering::Relaxed),
            partial: c.partial.load(Ordering::Relaxed),
            jobs_queued: c.jobs_queued.load(Ordering::Relaxed),
            jobs_completed: c.jobs_completed.load(Ordering::Relaxed),
            evicted_rows: c.evicted_rows.load(Ordering::Relaxed),
        }
    }
}

/// Where a [`LastCommitMap`] came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LastCommitSource {
    /// The table: no library call.
    Cache,
    /// Copied from the first parent, whose directory tree is the same.
    Reused,
    /// Walked now, within the short budget.
    Computed,
    /// Walked now and out of budget: some entries have no commit yet.
    Partial,
}

/// One entry of the directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastCommitItem {
    /// The name of the entry (one path component; lossy UTF-8).
    pub name: String,
    /// The commit that last changed it (hex); `None` in a partial map.
    pub commit: Option<String>,
}

/// The last commit of every entry of a directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LastCommitMap {
    /// The commit asked about (hex).
    pub commit: String,
    /// The directory, normalized (`""` is the root).
    pub dir: String,
    /// The entries in tree order.
    pub entries: Vec<LastCommitItem>,
    /// Every entry has its commit.
    pub complete: bool,
    /// Where the map came from.
    pub source: LastCommitSource,
    /// A job was queued (or is already queued) to complete a partial map: ask again later.
    pub job_queued: bool,
}

impl LastCommitMap {
    /// The last commit of the entry `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.name == name)
            .and_then(|e| e.commit.as_deref())
    }
}

/// The payload of the job [`JOB`].
#[derive(Serialize, Deserialize)]
struct Payload {
    repo: i64,
    commit: String,
    dir: String,
}

/// Why [`run_job`] failed: whether trying again can help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFailure {
    /// A later attempt may succeed (the library timed out, the database was busy).
    pub retryable: bool,
    /// What went wrong, for the job's `last_error`.
    pub message: String,
}

/// The directory as the cache keys it: no leading or trailing `/`, no empty, `.` or `..` component.
fn normalize_dir(dir: &str) -> Result<String, Error> {
    let trimmed = dir.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed
        .split('/')
        .any(|c| c.is_empty() || c == "." || c == ".." || c.contains('\0'))
    {
        return Err(Error::invalid("dir", codes::INVALID));
    }
    Ok(trimmed.to_owned())
}

/// A commit name as the cache keys it: lower-case hex of 40 or 64 digits.
fn normalize_commit(commit: &str) -> Result<String, Error> {
    let lower = commit.to_ascii_lowercase();
    if matches!(lower.len(), 40 | 64) && lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(lower)
    } else {
        Err(Error::invalid("commit", codes::INVALID))
    }
}

/// The last commit of every entry of directory `dir` (`""` or `/` for the root; `src/lib`) at `commit` (full
/// hex name) in repository `repo`, from the cache when possible. See the module documentation for the
/// steps.
///
/// **Internal:** the caller has checked that the actor may read `repo` (the directory-listing service);
/// this function checks nothing and is no MCP tool.
///
/// Errors: `Invalid` for a malformed `commit` or `dir`; `NotFound` when the repository is gone or `dir` is
/// no directory of `commit`; `DeadlineExceeded` when the request's deadline passed; `Internal`.
pub async fn last_commits_for_dir(
    ctx: &Ctx,
    repo: RepoId,
    commit: &str,
    dir: &str,
) -> Result<LastCommitMap, Error> {
    let commit = normalize_commit(commit)?;
    let dir = normalize_dir(dir)?;
    let state = ctx.last_commits_state();
    let policy = state.policy();
    let enabled = policy.cache_bytes > 0;

    if enabled && let Some(map) = lookup(ctx, repo, &commit, &dir).await? {
        state.counters.hits.fetch_add(1, Ordering::Relaxed);
        return Ok(map);
    }
    let filled = fill(ctx, repo, &commit, &dir, policy.quick_budget).await?;
    let mut map = match filled {
        Filled::Gone => return Err(Error::NotFound),
        Filled::Reused(map) => {
            state.counters.reused.fetch_add(1, Ordering::Relaxed);
            map
        }
        Filled::Complete(map) => {
            state.counters.computed.fetch_add(1, Ordering::Relaxed);
            map
        }
        Filled::Partial(map) => {
            state.counters.partial.fetch_add(1, Ordering::Relaxed);
            map
        }
    };
    if !map.complete && enabled {
        map.job_queued = queue_job(ctx, repo, &commit, &dir).await?;
    }
    Ok(map)
}

/// The handler of the job [`JOB`]: computes the map with the long budget and stores it. `payload` is the
/// job's JSON text. A repository that is gone, or a map that is cached already, is success.
pub async fn run_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let permanent = |message: String| JobFailure {
        retryable: false,
        message,
    };
    let Payload { repo, commit, dir } =
        serde_json::from_str(payload).map_err(|e| permanent(format!("invalid payload: {e}")))?;
    let repo = RepoId::new(repo);
    let state = ctx.last_commits_state();
    let policy = state.policy();
    if policy.cache_bytes == 0 {
        return Ok(());
    }
    if store::get(ctx.store().reader(), repo, &commit, &dir)
        .await
        .map_err(|e| JobFailure {
            retryable: true,
            message: e.to_string(),
        })?
        .is_some()
    {
        return Ok(());
    }
    match fill(ctx, repo, &commit, &dir, policy.job_budget).await {
        Ok(Filled::Gone) => Ok(()),
        Ok(Filled::Reused(_) | Filled::Complete(_)) => {
            state.counters.jobs_completed.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        Ok(Filled::Partial(_)) => Err(permanent(format!(
            "the history walk did not finish within last_commits.job_budget_secs ({} s)",
            policy.job_budget.as_secs()
        ))),
        Err(e) => Err(JobFailure {
            retryable: matches!(e, Error::DeadlineExceeded | Error::Internal),
            message: e.to_string(),
        }),
    }
}

enum Filled {
    /// The repository or the directory does not exist (any more).
    Gone,
    Reused(LastCommitMap),
    Complete(LastCommitMap),
    Partial(LastCommitMap),
}

/// Reads the table; refreshes the last-used time when it is old enough.
async fn lookup(ctx: &Ctx, repo: RepoId, commit: &str, dir: &str) -> Result<Option<LastCommitMap>, Error> {
    let Some(row) = store::get(ctx.store().reader(), repo, commit, dir).await? else {
        return Ok(None);
    };
    let Some(items) = parse_entries(&row.entries) else {
        tracing::error!(repo = %repo, "a last-commit cache row does not parse; ignoring it");
        return Ok(None);
    };
    let now = ctx.now();
    let stale = now
        .checked_sub(TOUCH_AFTER)
        .is_some_and(|limit| row.last_used_at < limit);
    if stale {
        let mut uow = ctx.write(&Actor::System).await?;
        store::touch(uow.tx(), repo, commit, dir, now).await?;
        uow.commit().await?;
    }
    Ok(Some(map_of(commit, dir, items, LastCommitSource::Cache)))
}

fn parse_entries(text: &str) -> Option<Vec<LastCommitItem>> {
    let pairs: Vec<(String, String)> = serde_json::from_str(text).ok()?;
    Some(
        pairs
            .into_iter()
            .map(|(name, commit)| LastCommitItem {
                name,
                commit: Some(commit),
            })
            .collect(),
    )
}

fn map_of(commit: &str, dir: &str, entries: Vec<LastCommitItem>, source: LastCommitSource) -> LastCommitMap {
    LastCommitMap {
        commit: commit.to_owned(),
        dir: dir.to_owned(),
        complete: entries.iter().all(|e| e.commit.is_some()),
        entries,
        source,
        job_queued: false,
    }
}

/// Reuses the parent's map or walks the history with `budget`; stores what is complete.
async fn fill(ctx: &Ctx, repo: RepoId, commit: &str, dir: &str, budget: Duration) -> Result<Filled, Error> {
    let git = ctx.repos();
    let enabled = ctx.last_commit_policy().cache_bytes > 0;
    let deadline = library_deadline(CALL_TIMEOUT + budget);
    let trees = match git
        .dir_trees(repo.get(), commit, dir, library_deadline(CALL_TIMEOUT))
        .await
    {
        Ok(Some(trees)) => trees,
        Ok(None) | Err(cove_git::GitError::NotFound) => return Ok(Filled::Gone),
        Err(e) => return Err(git_failed(repo, &e)),
    };

    // Reuse: the first parent with the same directory tree decides (as the history walk follows the
    // first parent a commit is identical to). Its map must be cached.
    if enabled
        && let Some((parent, _)) = trees
            .parents
            .iter()
            .find(|(_, tree)| tree.as_deref() == Some(trees.tree.as_str()))
        && let Some(row) = store::get(ctx.store().reader(), repo, parent, dir).await?
        && let Some(items) = parse_entries(&row.entries)
    {
        store_map(ctx, repo, commit, dir, &row.entries).await?;
        return Ok(Filled::Reused(map_of(
            commit,
            dir,
            items,
            LastCommitSource::Reused,
        )));
    }

    let found = match git
        .last_commits(repo.get(), commit, dir, Some(budget), deadline)
        .await
    {
        Ok(Some(found)) => found,
        Ok(None) | Err(cove_git::GitError::NotFound) => return Ok(Filled::Gone),
        Err(e) => return Err(git_failed(repo, &e)),
    };
    let items: Vec<LastCommitItem> = found
        .entries
        .into_iter()
        .map(|e| LastCommitItem {
            name: e.name,
            commit: e.commit,
        })
        .collect();
    if found.complete {
        if enabled {
            let pairs: Vec<(&str, &str)> = items
                .iter()
                .filter_map(|e| Some((e.name.as_str(), e.commit.as_deref()?)))
                .collect();
            let text = serde_json::to_string(&pairs).map_err(|_| Error::Internal)?;
            store_map(ctx, repo, commit, dir, &text).await?;
        }
        Ok(Filled::Complete(map_of(
            commit,
            dir,
            items,
            LastCommitSource::Computed,
        )))
    } else {
        let mut map = map_of(commit, dir, items, LastCommitSource::Partial);
        map.complete = false;
        Ok(Filled::Partial(map))
    }
}

/// Stores a complete map and evicts above the cap, in one transaction. A repository deleted meanwhile is
/// not an error.
async fn store_map(ctx: &Ctx, repo: RepoId, commit: &str, dir: &str, entries: &str) -> Result<(), Error> {
    let state = ctx.last_commits_state();
    let cap = i64::try_from(state.policy().cache_bytes).unwrap_or(i64::MAX);
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    match store::insert(uow.tx(), repo, commit, dir, entries, now).await {
        Ok(_) => {}
        Err(StoreError::ForeignKey { .. }) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let evicted = store::evict_to(uow.tx(), cap).await?;
    uow.commit().await?;
    if evicted.rows > 0 {
        state
            .counters
            .evicted_rows
            .fetch_add(evicted.rows, Ordering::Relaxed);
    }
    Ok(())
}

/// Queues the job that completes the map (once while one is pending or running). Returns whether a job
/// exists for it now.
async fn queue_job(ctx: &Ctx, repo: RepoId, commit: &str, dir: &str) -> Result<bool, Error> {
    let payload = Payload {
        repo: repo.get(),
        commit: commit.to_owned(),
        dir: dir.to_owned(),
    };
    let job = NewJob::new(JOB)
        .payload(&payload)
        .map_err(|_| Error::Internal)?
        .unique(format!("{JOB}:{}:{commit}:{dir}", repo.get()))
        .max_attempts(2);
    let queued = crate::jobs::enqueue(ctx, &Actor::System, &job).await?;
    if matches!(queued, Enqueued::Queued(_)) {
        ctx.last_commits_state()
            .counters
            .jobs_queued
            .fetch_add(1, Ordering::Relaxed);
    }
    Ok(true)
}

fn git_failed(repo: RepoId, error: &cove_git::GitError) -> Error {
    if matches!(error, cove_git::GitError::DeadlineExceeded) {
        tracing::warn!(repo = %repo, "the last-commit walk ran out of time");
        return Error::DeadlineExceeded;
    }
    tracing::error!(repo = %repo, error = %error, "cannot compute the last commits");
    Error::Internal
}
