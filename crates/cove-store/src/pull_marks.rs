//! Viewed marks of the files of a pull request (migration `0077_pull_viewed_files.sql`) and the record of
//! recent pushes of branches (`0078_branch_pushes.sql`).
//!
//! The rows only. Whether a viewed mark still counts (the blob of the file on the head is the one stored)
//! and which pushes the banner shows is decided in `cove_core::pulls`.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A viewed mark: the file and the blob it had when it was ticked.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ViewedRow {
    /// The path on the head.
    pub path: String,
    /// The blob on the head; empty for a deleted file.
    pub blob_id: String,
}

/// Ticks `path` off for `user` with the blob it has now (replaces an older mark of the path).
pub async fn set_viewed(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    path: &str,
    blob_id: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO pull_viewed_files (issue_id, user_id, path, blob_id, viewed_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (issue_id, user_id, path) DO UPDATE SET blob_id = excluded.blob_id, \
         viewed_at = excluded.viewed_at",
    )
    .bind(issue)
    .bind(user)
    .bind(path)
    .bind(blob_id)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Takes the mark of `path` off. Returns whether there was one.
pub async fn clear_viewed(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    path: &str,
) -> Result<bool, StoreError> {
    let done =
        sqlx::query("DELETE FROM pull_viewed_files WHERE issue_id = $1 AND user_id = $2 AND path = $3")
            .bind(issue)
            .bind(user)
            .bind(path)
            .execute(tx)
            .await?;
    Ok(done.rows_affected() > 0)
}

/// The marks of `user` on a pull request (at most `limit`).
pub async fn list_viewed<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    user: UserId,
    limit: u32,
) -> Result<Vec<ViewedRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT path, blob_id FROM pull_viewed_files WHERE issue_id = $1 AND user_id = $2 \
         ORDER BY path LIMIT $3",
    )
    .bind(issue)
    .bind(user)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// A push of a branch by a user.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct BranchPushRow {
    /// The short name of the branch.
    pub branch: String,
    /// The tip the push left.
    pub commit_id: String,
    /// When.
    pub pushed_at: Timestamp,
}

/// Remembers that `user` pushed `branch` (short name) to `commit_id`.
pub async fn record_branch_push(
    tx: &mut WriteTx,
    repo: RepoId,
    user: UserId,
    branch: &str,
    commit_id: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO branch_pushes (repository_id, user_id, branch, commit_id, pushed_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (repository_id, user_id, branch) DO UPDATE SET commit_id = excluded.commit_id, \
         pushed_at = excluded.pushed_at",
    )
    .bind(repo)
    .bind(user)
    .bind(branch)
    .bind(commit_id)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Forgets the pushes of a branch that was deleted, of every user.
pub async fn forget_branch(tx: &mut WriteTx, repo: RepoId, branch: &str) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM branch_pushes WHERE repository_id = $1 AND branch = $2")
        .bind(repo)
        .bind(branch)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes the records of the repository that are older than `before`.
pub async fn prune_branch_pushes(
    tx: &mut WriteTx,
    repo: RepoId,
    before: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM branch_pushes WHERE repository_id = $1 AND pushed_at < $2")
        .bind(repo)
        .bind(before)
        .execute(tx)
        .await?;
    Ok(())
}

/// The pushes of `user` to `repo` since `since`, newest first (at most `limit`).
pub async fn recent_branch_pushes<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    user: UserId,
    since: Timestamp,
    limit: u32,
) -> Result<Vec<BranchPushRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT branch, commit_id, pushed_at FROM branch_pushes \
         WHERE repository_id = $1 AND user_id = $2 AND pushed_at >= $3 \
         ORDER BY pushed_at DESC, branch LIMIT $4",
    )
    .bind(repo)
    .bind(user)
    .bind(since)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}
