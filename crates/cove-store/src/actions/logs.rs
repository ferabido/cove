//! The table `action_task_logs` (migration `0143`): the lines of a task's log.

use crate::db::Db;
use crate::flag::flag;
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::ActionTaskId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// One line of a log.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LogLine {
    /// The index, from 0.
    pub line: i64,
    /// When the runner logged it.
    pub logged_at: Timestamp,
    /// The text.
    pub content: String,
}

/// Appends lines starting at index `first`; a line that exists is left as it is (a runner may send a
/// range twice). Moves `log_length` of the task up to the highest index plus one.
pub async fn append(
    tx: &mut WriteTx,
    task: ActionTaskId,
    first: i64,
    rows: &[(Timestamp, String)],
) -> Result<(), StoreError> {
    for (offset, (at, content)) in rows.iter().enumerate() {
        sqlx::query(
            "INSERT OR IGNORE INTO action_task_logs (task_id, line, logged_at, content) VALUES ($1, $2, $3, $4)",
        )
        .bind(task)
        .bind(first + offset as i64)
        .bind(*at)
        .bind(content)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Sets how many lines the task has and, when `complete`, that the runner sent the last one.
pub async fn set_length(
    tx: &mut WriteTx,
    task: ActionTaskId,
    length: i64,
    complete: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE action_tasks SET log_length = $2, log_complete = CASE WHEN $3 = 1 THEN 1 ELSE log_complete END, last_seen_at = $4, \
         updated_at = $4 WHERE id = $1",
    )
    .bind(task)
    .bind(length)
    .bind(flag(complete))
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Up to `limit` lines from index `from` on.
pub async fn range<'e>(
    executor: impl Executor<'e, Database = Db>,
    task: ActionTaskId,
    from: i64,
    limit: u32,
) -> Result<Vec<LogLine>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT line, logged_at, content FROM action_task_logs WHERE task_id = $1 AND line >= $2 \
         ORDER BY line LIMIT $3",
    )
    .bind(task)
    .bind(from)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// The last `limit` lines, in order.
pub async fn tail<'e>(
    executor: impl Executor<'e, Database = Db>,
    task: ActionTaskId,
    limit: u32,
) -> Result<Vec<LogLine>, StoreError> {
    let mut lines: Vec<LogLine> = sqlx::query_as(
        "SELECT line, logged_at, content FROM action_task_logs WHERE task_id = $1 ORDER BY line DESC LIMIT $2",
    )
    .bind(task)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    lines.reverse();
    Ok(lines)
}

/// Lines that contain `needle` (case-insensitive for ASCII), from index `from` on, in order.
pub async fn search<'e>(
    executor: impl Executor<'e, Database = Db>,
    task: ActionTaskId,
    needle: &str,
    from: i64,
    limit: u32,
) -> Result<Vec<LogLine>, StoreError> {
    let mut pattern = String::with_capacity(needle.len() + 2);
    pattern.push('%');
    for c in needle.chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    Ok(sqlx::query_as(
        "SELECT line, logged_at, content FROM action_task_logs WHERE task_id = $1 AND line >= $2 \
         AND content LIKE $3 ESCAPE '\\' ORDER BY line LIMIT $4",
    )
    .bind(task)
    .bind(from)
    .bind(pattern)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}
