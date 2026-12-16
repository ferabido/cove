//! Fork networks and the fork relation (migration `0079_forks.sql`, E05.15, E05.16).
//!
//! The rules (who may fork, where the objects live, what happens when a member is deleted) are in
//! `cove_core::forks`; this module stores and finds rows.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Creates a fork network and returns its id (it names the pool on disk).
pub async fn create_network(tx: &mut WriteTx, now: Timestamp) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("INSERT INTO fork_networks (created_at) VALUES ($1) RETURNING id")
            .bind(now)
            .fetch_one(tx)
            .await?,
    )
}

/// Makes `repo` a member of `network` as a plain repository (the one that was forked first).
pub async fn join_network(tx: &mut WriteTx, repo: RepoId, network: i64) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE repositories SET fork_network_id = $2 WHERE id = $1")
        .bind(repo)
        .bind(network)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Marks the new repository `fork` as a fork of `parent` in `network`.
pub async fn mark_fork(
    tx: &mut WriteTx,
    fork: RepoId,
    parent: RepoId,
    network: i64,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET is_fork = 1, fork_parent_id = $2, fork_network_id = $3 WHERE id = $1",
    )
    .bind(fork)
    .bind(parent)
    .bind(network)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// How many repositories belong to `network`.
pub async fn member_count<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    network: i64,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM repositories WHERE fork_network_id = $1")
            .bind(network)
            .fetch_one(executor)
            .await?,
    )
}

/// How many forks `parent` has (direct ones).
pub async fn fork_count<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    parent: RepoId,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM repositories WHERE fork_parent_id = $1")
            .bind(parent)
            .fetch_one(executor)
            .await?,
    )
}

/// The fork of `parent` that `owner` has, if any.
pub async fn fork_of_owner<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    parent: RepoId,
    owner: UserId,
) -> Result<Option<RepoId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM repositories WHERE fork_parent_id = $1 AND owner_id = $2 ORDER BY id LIMIT 1",
    )
    .bind(parent)
    .bind(owner)
    .fetch_optional(executor)
    .await?)
}

/// Deletes a network that has no member left; `false` when members remain or there is no such network.
pub async fn delete_network_if_empty(tx: &mut WriteTx, network: i64) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "DELETE FROM fork_networks WHERE id = $1 \
         AND NOT EXISTS (SELECT 1 FROM repositories WHERE fork_network_id = $1)",
    )
    .bind(network)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Cross-repository pull requests whose head repository is `repo` and are open: they stay as they
/// are when it is deleted, this counts them for the event of the deletion.
pub async fn open_pulls_from<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM pull_requests p JOIN issues i ON i.id = p.issue_id \
         WHERE p.head_repository_id = $1 AND i.is_closed = 0",
    )
    .bind(repo)
    .fetch_one(executor)
    .await?)
}
