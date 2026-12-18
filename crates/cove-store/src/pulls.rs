//! Pull requests (migrations `0066_pull_requests.sql` and `0068_pull_mergeability.sql`): the facts a
//! pull request adds to its issue row (`pull_requests`), the timeline entries of pushes, and the cache of
//! mergeability results by pair of tips (`pull_mergeability`).
//!
//! A pull request is an issue (`issues.kind = 'pull_request'`): the number, title, body, state, comments,
//! labels and timeline are the issue's (`issues.rs`); this module stores only what is specific. What the
//! rows mean (states, permissions, which timeline kinds exist) is decided in `cove_core::pulls`.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId, TimelineId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// What a pull request adds to its issue, as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PullRow {
    /// The issue.
    pub issue_id: IssueId,
    /// The repository.
    pub repository_id: RepoId,
    /// The short name of the head branch.
    pub head_branch: String,
    /// The short name of the base branch.
    pub base_branch: String,
    /// The head tip as last tracked (hexadecimal).
    pub head_commit: String,
    /// The base tip as last tracked (hexadecimal).
    pub base_commit: String,
    /// The merge base of the two tracked tips; `None`: unrelated histories.
    pub merge_base: Option<String>,
    /// The head branch does not exist.
    #[sqlx(try_from = "Flag")]
    pub head_deleted: bool,
    /// A draft.
    #[sqlx(try_from = "Flag")]
    pub is_draft: bool,
    /// When it was merged; `None`: not merged.
    pub merged_at: Option<Timestamp>,
    /// Who merged it.
    pub merged_by_id: Option<UserId>,
    /// The commit that holds the work on the base branch.
    pub merge_commit: Option<String>,
    /// The repository of the head branch when it is another one than `repository_id` (`0080`); `None` for
    /// a pull request inside one repository and after the head repository was deleted.
    pub head_repository_id: Option<RepoId>,
    /// `owner/name` of the head repository; `Some` for every cross-repository pull request, also after the
    /// head repository was deleted.
    pub head_repository_label: Option<String>,
    /// People with write access to the base repository may change the head branch of a pull request from
    /// another repository (`0138`).
    #[sqlx(try_from = "Flag")]
    pub allow_maintainer_edits: bool,
    /// How the pull request got its head: [`FLOW_BRANCH`] or [`FLOW_AGIT`] (`0197`).
    pub flow: i64,
}

/// `flow` of a pull request from a branch (of this or another repository).
pub const FLOW_BRANCH: i64 = 0;
/// `flow` of an AGit pull request (`git push origin HEAD:refs/for/<target>`): no head branch, the head is
/// `refs/pull/<n>/head` and `head_branch` is `<user>/<topic>`.
pub const FLOW_AGIT: i64 = 1;

impl PullRow {
    /// An AGit pull request ([`FLOW_AGIT`]).
    #[must_use]
    pub fn is_agit(&self) -> bool {
        self.flow == FLOW_AGIT
    }

    /// The head branch lives in another repository than the base (also when that is deleted now).
    #[must_use]
    pub fn is_cross_repository(&self) -> bool {
        self.head_repository_label.is_some()
    }
}

const PULL_COLUMNS: &str = "p.issue_id, p.repository_id, p.head_branch, p.base_branch, p.head_commit, \
     p.base_commit, p.merge_base, p.head_deleted, p.is_draft, p.merged_at, p.merged_by_id, p.merge_commit, \
     p.head_repository_id, p.head_repository_label, p.allow_maintainer_edits, p.flow";

/// An open pull request a push may concern, with its number.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TrackedPull {
    /// The pull request.
    #[sqlx(flatten)]
    pub pull: PullRow,
    /// The number in the repository.
    pub number: i64,
}

/// A new pull request for [`insert`] (its issue exists already).
#[derive(Clone, Copy, Debug)]
pub struct NewPull<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// The repository.
    pub repository_id: RepoId,
    /// The head branch.
    pub head_branch: &'a str,
    /// The base branch.
    pub base_branch: &'a str,
    /// The head tip.
    pub head_commit: &'a str,
    /// The base tip.
    pub base_commit: &'a str,
    /// The merge base.
    pub merge_base: Option<&'a str>,
    /// A draft.
    pub is_draft: bool,
    /// The head repository and its label (`owner/name`) for a cross-repository pull request.
    pub head_repository: Option<(RepoId, &'a str)>,
    /// An AGit pull request (E02.15, `flow` [`FLOW_AGIT`]): no head branch and no head repository, the head is
    /// the reference `refs/pull/<n>/head`; `head_branch` is `<user>/<topic>`.
    pub agit: bool,
}

/// Stores the pull request part of an issue.
pub async fn insert(tx: &mut WriteTx, pull: &NewPull<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO pull_requests (issue_id, repository_id, head_branch, base_branch, head_commit, \
         base_commit, merge_base, is_draft, head_repository_id, head_repository_label, flow) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(pull.issue_id)
    .bind(pull.repository_id)
    .bind(pull.head_branch)
    .bind(pull.base_branch)
    .bind(pull.head_commit)
    .bind(pull.base_commit)
    .bind(pull.merge_base)
    .bind(flag(pull.is_draft))
    .bind(pull.head_repository.map(|(id, _)| id))
    .bind(pull.head_repository.map(|(_, label)| label))
    .bind(if pull.agit { FLOW_AGIT } else { FLOW_BRANCH })
    .execute(tx)
    .await?;
    Ok(())
}

/// The pull request part of an issue; `None` for an issue that is none.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Option<PullRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT p.issue_id, p.repository_id, p.head_branch, p.base_branch, p.head_commit, p.base_commit, \
         p.merge_base, p.head_deleted, p.is_draft, p.merged_at, p.merged_by_id, p.merge_commit, \
         p.head_repository_id, p.head_repository_label, p.allow_maintainer_edits, p.flow \
         FROM pull_requests p WHERE p.issue_id = $1",
    )
    .bind(issue)
    .fetch_optional(executor)
    .await?)
}

/// The pull request parts of these issues, in one query.
pub async fn get_many<'e>(
    executor: impl Executor<'e, Database = Db>,
    issues: &[IssueId],
) -> Result<Vec<PullRow>, StoreError> {
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(PULL_COLUMNS)
        .push(" FROM pull_requests p WHERE p.issue_id IN (");
    let mut ids = query.separated(", ");
    for id in issues {
        ids.push_bind(*id);
    }
    query.push(")");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The open pull requests of `repo` whose base branch is one of `branches` (short names), or whose head
/// branch is when the head lives in `repo` too (the head of a cross-repository pull request moves with
/// pushes to its own repository: [`open_with_head_in`]).
pub async fn open_touching<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    branches: &[String],
    limit: u32,
) -> Result<Vec<TrackedPull>, StoreError> {
    if branches.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(PULL_COLUMNS)
        .push(", i.number FROM pull_requests p JOIN issues i ON i.id = p.issue_id WHERE p.repository_id = ")
        .push_bind(repo)
        .push(" AND i.is_closed = 0 AND ((p.head_repository_label IS NULL AND p.flow = 0 AND p.head_branch IN (");
    let mut names = query.separated(", ");
    for name in branches {
        names.push_bind(name.clone());
    }
    query.push(")) OR p.base_branch IN (");
    let mut names = query.separated(", ");
    for name in branches {
        names.push_bind(name.clone());
    }
    query
        .push(")) ORDER BY i.number LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The open cross-repository pull requests (of any base repository) whose head branch lives in
/// `head_repo` and is one of `branches`.
pub async fn open_with_head_in<'e>(
    executor: impl Executor<'e, Database = Db>,
    head_repo: RepoId,
    branches: &[String],
    limit: u32,
) -> Result<Vec<TrackedPull>, StoreError> {
    if branches.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(PULL_COLUMNS)
        .push(", i.number FROM pull_requests p JOIN issues i ON i.id = p.issue_id WHERE p.head_repository_id = ")
        .push_bind(head_repo)
        .push(" AND i.is_closed = 0 AND p.head_branch IN (");
    let mut names = query.separated(", ");
    for name in branches {
        names.push_bind(name.clone());
    }
    query.push(") ORDER BY i.id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The number of the open pull request of `repo` from `head` (a branch of `head_repo`, `None`: of `repo`
/// itself) into `base`, if there is one.
pub async fn find_open_pair<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    head_repo: Option<RepoId>,
    head: &str,
    base: &str,
) -> Result<Option<i64>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT i.number FROM pull_requests p JOIN issues i ON i.id = p.issue_id \
         WHERE p.repository_id = $1 AND p.flow = 0 AND p.head_branch = $2 AND p.base_branch = $3 AND i.is_closed = 0 \
         AND p.head_repository_id IS $4 AND ((p.head_repository_label IS NULL) = (CAST($4 AS BIGINT) IS NULL)) \
         ORDER BY i.number LIMIT 1",
    )
    .bind(repo)
    .bind(head)
    .bind(base)
    .bind(head_repo)
    .fetch_optional(executor)
    .await?)
}

/// The open AGit pull request of `repo` with the head name `head` (`<user>/<topic>`) into `base`.
pub async fn open_agit<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    head: &str,
    base: &str,
) -> Result<Option<TrackedPull>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT ");
    query
        .push(PULL_COLUMNS)
        .push(", i.number FROM pull_requests p JOIN issues i ON i.id = p.issue_id WHERE p.repository_id = ")
        .push_bind(repo)
        .push(" AND p.flow = 1 AND i.is_closed = 0 AND p.head_branch = ")
        .push_bind(head.to_owned())
        .push(" AND p.base_branch = ")
        .push_bind(base.to_owned())
        .push(" ORDER BY i.number LIMIT 1");
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Which of `heads` are the head branch of an open pull request of `repo`.
pub async fn heads_with_open<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    heads: &[String],
) -> Result<Vec<String>, StoreError> {
    if heads.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT DISTINCT p.head_branch FROM pull_requests p JOIN issues i ON i.id = p.issue_id \
         WHERE p.head_repository_label IS NULL AND p.flow = 0 AND p.repository_id = ",
    );
    query
        .push_bind(repo)
        .push(" AND i.is_closed = 0 AND p.head_branch IN (");
    let mut names = query.separated(", ");
    for name in heads {
        names.push_bind(name.clone());
    }
    query.push(")");
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// The tracking state of a pull request after a look at its branches ([`set_tracking`]).
#[derive(Clone, Copy, Debug)]
pub struct Tracking<'a> {
    /// The head tip (the last known one while the branch is gone).
    pub head_commit: &'a str,
    /// The base tip (the last known one while the branch is gone).
    pub base_commit: &'a str,
    /// The merge base; `None`: unrelated histories (or a side is gone).
    pub merge_base: Option<&'a str>,
    /// The head branch does not exist.
    pub head_deleted: bool,
}

/// Stores what a look at the branches found, as a change of the issue at `now`.
pub async fn set_tracking(
    tx: &mut WriteTx,
    issue: IssueId,
    tracking: &Tracking<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE pull_requests SET head_commit = $2, base_commit = $3, merge_base = $4, head_deleted = $5 \
         WHERE issue_id = $1",
    )
    .bind(issue)
    .bind(tracking.head_commit)
    .bind(tracking.base_commit)
    .bind(tracking.merge_base)
    .bind(flag(tracking.head_deleted))
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    crate::issues::touch(tx, issue, 0, now).await
}

/// Points the pull request at another base branch, with the tracking of the new pair.
pub async fn set_base(
    tx: &mut WriteTx,
    issue: IssueId,
    base_branch: &str,
    tracking: &Tracking<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE pull_requests SET base_branch = $2 WHERE issue_id = $1")
        .bind(issue)
        .bind(base_branch)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    set_tracking(tx, issue, tracking, now).await
}

/// Sets or clears the draft flag, as a change of the issue at `now`.
pub async fn set_draft(
    tx: &mut WriteTx,
    issue: IssueId,
    draft: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE pull_requests SET is_draft = $2 WHERE issue_id = $1")
        .bind(issue)
        .bind(flag(draft))
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    crate::issues::touch(tx, issue, 0, now).await
}

/// Switches maintainer edits on or off, as a change of the issue at `now`.
pub async fn set_allow_maintainer_edits(
    tx: &mut WriteTx,
    issue: IssueId,
    allow: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE pull_requests SET allow_maintainer_edits = $2 WHERE issue_id = $1")
        .bind(issue)
        .bind(flag(allow))
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    crate::issues::touch(tx, issue, 0, now).await
}

/// The open pull requests from `head_repo` that allow maintainer edits: `(base repository, head branch)`
/// of each, for the check who may write to which branch of a fork.
pub async fn maintainer_edit_targets<'e>(
    executor: impl Executor<'e, Database = Db>,
    head_repo: RepoId,
) -> Result<Vec<(RepoId, String)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT p.repository_id, p.head_branch FROM pull_requests p JOIN issues i ON i.id = p.issue_id \
         WHERE p.head_repository_id = $1 AND p.allow_maintainer_edits = 1 AND i.is_closed = 0 \
         AND p.merged_at IS NULL AND p.head_deleted = 0",
    )
    .bind(head_repo)
    .fetch_all(executor)
    .await?)
}

/// Records the merge of a pull request: when, by whom and the commit on the base branch.
pub async fn set_merged(
    tx: &mut WriteTx,
    issue: IssueId,
    by: Option<UserId>,
    commit: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE pull_requests SET merged_at = $2, merged_by_id = $3, merge_commit = $4 WHERE issue_id = $1",
    )
    .bind(issue)
    .bind(now)
    .bind(by)
    .bind(commit)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// A new timeline entry about a pull request for [`insert_entry`].
#[derive(Clone, Copy, Debug)]
pub struct NewPullEntry<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// The kind (`pull_pushed`, `pull_force_pushed`, ...).
    pub kind: &'a str,
    /// Who did it (`None`: the server).
    pub actor_id: Option<UserId>,
    /// The value before (a commit id, a branch name).
    pub old_value: Option<&'a str>,
    /// The value after.
    pub new_value: Option<&'a str>,
    /// The number of commits the entry is about.
    pub commit_count: Option<i64>,
    /// Creation time.
    pub now: Timestamp,
}

/// Appends an entry about a pull request to the timeline of its issue.
pub async fn insert_entry(tx: &mut WriteTx, entry: &NewPullEntry<'_>) -> Result<TimelineId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, old_value, new_value, commit_count, \
         created_at, updated_at) VALUES ($1, $2, $3, '', $4, $5, $6, $7, $7) RETURNING id",
    )
    .bind(entry.issue_id)
    .bind(entry.kind)
    .bind(entry.actor_id)
    .bind(entry.old_value)
    .bind(entry.new_value)
    .bind(entry.commit_count)
    .bind(entry.now)
    .fetch_one(tx)
    .await?)
}

/// What a list of pull requests selects besides the issue filters (`issues::IssueFilter::pull`).
#[derive(Clone, Copy, Debug, Default)]
pub struct PullFilter<'a> {
    /// `Some(true)`: merged ones; `Some(false)`: not merged (open, or closed without merging).
    pub merged: Option<bool>,
    /// `Some(true)`: drafts; `Some(false)`: not drafts. A pull request is a draft when its flag is set or
    /// its title starts with one of `title_prefixes`.
    pub draft: Option<bool>,
    /// The title prefixes (case-insensitive) that make a pull request a draft (`WIP:`).
    pub title_prefixes: &'a [String],
    /// Only pull requests from this head branch.
    pub head_branch: Option<&'a str>,
    /// Only pull requests into this base branch.
    pub base_branch: Option<&'a str>,
    /// Only pull requests in this review state (E11.9).
    pub review: Option<crate::reviews::ReviewStateFilter>,
    /// Only pull requests a review is requested for from this user or one of their teams (E11.10).
    pub requested_from: Option<UserId>,
}

/// The conditions of a [`PullFilter`], for a query over `issues i`.
pub(crate) fn push_pull_filter(query: &mut QueryBuilder<Db>, filter: &PullFilter<'_>) {
    let PullFilter {
        merged,
        draft,
        title_prefixes,
        head_branch,
        base_branch,
        review,
        requested_from,
    } = *filter;
    if let Some(review) = review {
        crate::reviews::push_review_state(query, review);
    }
    if let Some(user) = requested_from {
        crate::reviews::push_requested_from(query, user);
    }
    if merged.is_none() && draft.is_none() && head_branch.is_none() && base_branch.is_none() {
        return;
    }
    query.push(" AND EXISTS (SELECT 1 FROM pull_requests fp WHERE fp.issue_id = i.id");
    match merged {
        Some(true) => {
            query.push(" AND fp.merged_at IS NOT NULL");
        }
        Some(false) => {
            query.push(" AND fp.merged_at IS NULL");
        }
        None => {}
    }
    if let Some(draft) = draft {
        query.push(if draft {
            " AND (fp.is_draft = 1"
        } else {
            " AND (fp.is_draft = 0"
        });
        for prefix in title_prefixes {
            let pattern = format!("{}%", escape_like(&prefix.to_lowercase()));
            query.push(if draft { " OR " } else { " AND NOT " });
            query
                .push("lower(i.title) LIKE ")
                .push_bind(pattern)
                .push(" ESCAPE '\\'");
        }
        query.push(")");
    }
    if let Some(head) = head_branch {
        query.push(" AND fp.head_branch = ").push_bind(head.to_owned());
    }
    if let Some(base) = base_branch {
        query.push(" AND fp.base_branch = ").push_bind(base.to_owned());
    }
    query.push(")");
}

fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

// ---------------------------------------------------------------------------------------------------
// Mergeability cache

/// A cached result for a pair of tips.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct MergeabilityRow {
    /// `mergeable`, `conflict`, `already_merged` or `unrelated`.
    pub state: String,
    /// The merge base the result was computed against.
    pub merge_base: Option<String>,
    /// A JSON array of the conflicting paths.
    pub conflicts: String,
    /// The real number of conflicting paths (the array may be cut).
    pub conflict_total: i64,
    /// When it was computed.
    pub computed_at: Timestamp,
}

/// The result for `(base, head)` in `repo`, if it was computed.
pub async fn get_mergeability<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    base: &str,
    head: &str,
) -> Result<Option<MergeabilityRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT state, merge_base, conflicts, conflict_total, computed_at FROM pull_mergeability \
         WHERE repository_id = $1 AND base_commit = $2 AND head_commit = $3",
    )
    .bind(repo)
    .bind(base)
    .bind(head)
    .fetch_optional(executor)
    .await?)
}

/// A result to store.
#[derive(Clone, Copy, Debug)]
pub struct NewMergeability<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// The base tip.
    pub base_commit: &'a str,
    /// The head tip.
    pub head_commit: &'a str,
    /// The state.
    pub state: &'a str,
    /// The merge base.
    pub merge_base: Option<&'a str>,
    /// The conflicting paths as a JSON array.
    pub conflicts: &'a str,
    /// The number of conflicting paths.
    pub conflict_total: i64,
    /// When it was computed.
    pub now: Timestamp,
}

/// Stores a result; a result for the pair that exists is kept (two jobs may compute the same pair).
pub async fn put_mergeability(tx: &mut WriteTx, row: &NewMergeability<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO pull_mergeability (repository_id, base_commit, head_commit, state, merge_base, conflicts, \
         conflict_total, computed_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (repository_id, base_commit, head_commit) DO NOTHING",
    )
    .bind(row.repository_id)
    .bind(row.base_commit)
    .bind(row.head_commit)
    .bind(row.state)
    .bind(row.merge_base)
    .bind(row.conflicts)
    .bind(row.conflict_total)
    .bind(row.now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes the results of `repo` computed before `before` that are not the current pair of an open pull
/// request. Returns how many went.
pub async fn prune_mergeability(
    tx: &mut WriteTx,
    repo: RepoId,
    before: Timestamp,
) -> Result<u64, StoreError> {
    let done = sqlx::query(
        "DELETE FROM pull_mergeability WHERE repository_id = $1 AND computed_at < $2 AND NOT EXISTS (\
         SELECT 1 FROM pull_requests p JOIN issues i ON i.id = p.issue_id \
         WHERE p.repository_id = pull_mergeability.repository_id AND i.is_closed = 0 \
         AND p.base_commit = pull_mergeability.base_commit AND p.head_commit = pull_mergeability.head_commit)",
    )
    .bind(repo)
    .bind(before)
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}
