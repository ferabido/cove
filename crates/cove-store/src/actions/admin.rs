//! Actions administration (migration `0168_action_admin.sql`): the switch of a repository, the workflows
//! switched off, old runs and the usage numbers.

use crate::db::Db;
use crate::flag::flag;
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// Switches Actions on or off for a repository.
pub async fn set_enabled(
    tx: &mut WriteTx,
    repository: RepoId,
    enabled: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE repositories SET actions_enabled = $2, updated_at = $3 WHERE id = $1")
        .bind(repository)
        .bind(flag(enabled))
        .bind(now)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The workflow files switched off in a repository.
pub async fn disabled_workflows<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<Vec<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT workflow_file FROM action_disabled_workflows WHERE repository_id = $1 ORDER BY workflow_file",
    )
    .bind(repository)
    .fetch_all(executor)
    .await?)
}

/// Switches a workflow file off or on again.
pub async fn set_workflow_disabled(
    tx: &mut WriteTx,
    repository: RepoId,
    file: &str,
    disabled: bool,
) -> Result<(), StoreError> {
    let sql = if disabled {
        "INSERT OR IGNORE INTO action_disabled_workflows (repository_id, workflow_file) VALUES ($1, $2)"
    } else {
        "DELETE FROM action_disabled_workflows WHERE repository_id = $1 AND workflow_file = $2"
    };
    sqlx::query(sql).bind(repository).bind(file).execute(tx).await?;
    Ok(())
}

/// Deletes finished runs created before `cutoff` (their jobs, logs and artifacts go with them); at most
/// `limit` per call. Returns how many.
pub async fn delete_old_runs(tx: &mut WriteTx, cutoff: Timestamp, limit: i64) -> Result<u64, StoreError> {
    let done = sqlx::query(
        "DELETE FROM action_runs WHERE id IN (SELECT id FROM action_runs \
         WHERE COALESCE(stopped_at, created_at) < $1 AND status IN ('success', 'failure', 'cancelled', 'skipped') \
         AND NOT EXISTS (SELECT 1 FROM action_artifacts a WHERE a.run_id = action_runs.id AND a.status = 'uploading') \
         ORDER BY id LIMIT $2)",
    )
    .bind(cutoff)
    .bind(limit)
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}

/// Run counts of a repository (or of the instance): all, not yet finished.
pub async fn run_counts<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: Option<RepoId>,
) -> Result<(i64, i64), StoreError> {
    let mut query = sqlx::QueryBuilder::<Db>::new(
        "SELECT count(*), COALESCE(sum(CASE WHEN status IN ('blocked', 'waiting', 'running') THEN 1 ELSE 0 END), 0) FROM action_runs WHERE 1 = 1",
    );
    if let Some(repository) = repository {
        query.push(" AND repository_id = ").push_bind(repository);
    }
    Ok(query.build_query_as().fetch_one(executor).await?)
}

/// The repositories with the most artifact and cache bytes, for the usage overview: (repository id,
/// artifact bytes, cache bytes).
pub async fn top_usage<'e>(
    executor: impl Executor<'e, Database = Db>,
    limit: i64,
) -> Result<Vec<(RepoId, i64, i64)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT r.id, \
           COALESCE((SELECT sum(size) FROM action_artifacts a WHERE a.repository_id = r.id AND a.status = 'available'), 0), \
           COALESCE((SELECT sum(size) FROM action_caches c WHERE c.repository_id = r.id AND c.complete = 1), 0) \
         FROM repositories r ORDER BY 2 + 3 DESC, r.id LIMIT $1",
    )
    .bind(limit)
    .fetch_all(executor)
    .await?)
}
