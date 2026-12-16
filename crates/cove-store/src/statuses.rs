//! The `commit_statuses` table (migration `0085_commit_statuses.sql`): the result of a check for a commit.
//!
//! One row per (repository, commit, context); a later report of the same context updates it. How states
//! combine, who may report and what a commit is are rules of `cove_core::statuses`.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::{CommitStatusId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

const COLUMNS: &str = "s.id, s.repository_id, s.sha, s.context, s.state, s.target_url, s.description, \
     s.creator_id, u.name AS creator_name, s.created_at, s.updated_at";

/// A status as stored, with the name of its creator.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct StatusRow {
    /// The id.
    pub id: CommitStatusId,
    /// The repository.
    pub repository_id: RepoId,
    /// The commit (lowercase hexadecimal).
    pub sha: String,
    /// The context.
    pub context: String,
    /// The state (a name of `cove_core::statuses::State`).
    pub state: String,
    /// The link to the details; empty: none.
    pub target_url: String,
    /// A short description; empty: none.
    pub description: String,
    /// Who reported it; `None` after that account was deleted.
    pub creator_id: Option<UserId>,
    /// The creator's name.
    pub creator_name: Option<String>,
    /// First reported.
    pub created_at: Timestamp,
    /// Last reported.
    pub updated_at: Timestamp,
}

/// What to store.
#[derive(Clone, Copy, Debug)]
pub struct NewStatus<'a> {
    /// The repository.
    pub repository: RepoId,
    /// The commit.
    pub sha: &'a str,
    /// The context.
    pub context: &'a str,
    /// The state.
    pub state: &'a str,
    /// The link.
    pub target_url: &'a str,
    /// The description.
    pub description: &'a str,
    /// The reporting user.
    pub creator: Option<UserId>,
    /// The time.
    pub now: Timestamp,
}

/// Stores a report: a new context of the commit, or an update of the existing one (the creation time is
/// kept). Returns the id and whether the row is new.
pub async fn upsert(tx: &mut WriteTx, status: &NewStatus<'_>) -> Result<(CommitStatusId, bool), StoreError> {
    let inserted: Option<CommitStatusId> = sqlx::query_scalar(
        "INSERT INTO commit_statuses (repository_id, sha, context, state, target_url, description, creator_id, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8) \
         ON CONFLICT (repository_id, sha, context) DO NOTHING RETURNING id",
    )
    .bind(status.repository)
    .bind(status.sha)
    .bind(status.context)
    .bind(status.state)
    .bind(status.target_url)
    .bind(status.description)
    .bind(status.creator)
    .bind(status.now)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = inserted {
        return Ok((id, true));
    }
    let id: CommitStatusId = sqlx::query_scalar(
        "UPDATE commit_statuses SET state = $4, target_url = $5, description = $6, creator_id = $7, \
         updated_at = $8 WHERE repository_id = $1 AND sha = $2 AND context = $3 RETURNING id",
    )
    .bind(status.repository)
    .bind(status.sha)
    .bind(status.context)
    .bind(status.state)
    .bind(status.target_url)
    .bind(status.description)
    .bind(status.creator)
    .bind(status.now)
    .fetch_one(tx)
    .await?;
    Ok((id, false))
}

/// The number of contexts reported for a commit.
pub async fn count_of_commit<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    sha: &str,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM commit_statuses WHERE repository_id = $1 AND sha = $2")
            .bind(repository)
            .bind(sha)
            .fetch_one(executor)
            .await?,
    )
}

/// The statuses of a commit, ordered by context (the order is stable and the cursor is the last context),
/// after `after_context`.
pub async fn list_of_commit<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    sha: &str,
    after_context: Option<&str>,
    limit: u32,
) -> Result<Vec<StatusRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM commit_statuses s LEFT JOIN users u ON u.id = s.creator_id WHERE s.repository_id = ")
        .push_bind(repository)
        .push(" AND s.sha = ")
        .push_bind(sha.to_owned());
    if let Some(after) = after_context {
        query.push(" AND s.context > ").push_bind(after.to_owned());
    }
    query
        .push(" ORDER BY s.context LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// At most `limit` statuses of a commit, for the combined state (ordered by context).
pub async fn all_of_commit<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    sha: &str,
    limit: u32,
) -> Result<Vec<StatusRow>, StoreError> {
    list_of_commit(executor, repository, sha, None, limit).await
}

/// The status of one context of a commit.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: CommitStatusId,
) -> Result<Option<StatusRow>, StoreError> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM commit_statuses s LEFT JOIN users u ON u.id = s.creator_id WHERE s.id = ")
        .push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The states of several commits' statuses at once, as `(sha, state)` pairs ordered by commit and
/// context: for the combined state of a page of commits or pull requests. At most `limit` pairs.
pub async fn states_of_commits<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
    shas: &[String],
    limit: u32,
) -> Result<Vec<(String, String)>, StoreError> {
    if shas.is_empty() {
        return Ok(Vec::new());
    }
    let mut query =
        sqlx::QueryBuilder::<Sqlite>::new("SELECT sha, state FROM commit_statuses WHERE repository_id = ");
    query.push_bind(repository).push(" AND sha IN (");
    let mut list = query.separated(", ");
    for sha in shas {
        list.push_bind(sha.clone());
    }
    query
        .push(") ORDER BY sha, context LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
