//! Pins, locks and due dates of issues (migration `0040_issue_pin_lock_due.sql`): the columns
//! `issues.pin_position`, `is_locked`, `lock_reason` and `due_at`. Rules (the limit of three pins, who may,
//! the reasons) live in `cove-core`.

use crate::db::Db;
use crate::flag::flag;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The pinned issues of a repository with their positions, in order of position.
pub async fn pinned<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<Vec<(IssueId, i64)>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT id, pin_position FROM issues WHERE repository_id = $1 AND pin_position IS NOT NULL \
         ORDER BY pin_position, id",
    )
    .bind(repo)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Sets the pin position of an issue (`None`: not pinned).
pub async fn set_pin(tx: &mut WriteTx, issue: IssueId, position: Option<i64>) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE issues SET pin_position = $2 WHERE id = $1")
        .bind(issue)
        .bind(position)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Locks or unlocks an issue; the reason is kept only while locked.
pub async fn set_lock(
    tx: &mut WriteTx,
    issue: IssueId,
    locked: bool,
    reason: Option<&str>,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE issues SET is_locked = $2, lock_reason = $3 WHERE id = $1")
        .bind(issue)
        .bind(flag(locked))
        .bind(reason.filter(|_| locked))
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Sets or clears the due date of an issue.
pub async fn set_due(tx: &mut WriteTx, issue: IssueId, due: Option<Timestamp>) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE issues SET due_at = $2 WHERE id = $1")
        .bind(issue)
        .bind(due)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// What the list filters of E10.16 select, for [`push_due_filter`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DueFilter {
    /// Due before this time.
    pub before: Option<Timestamp>,
    /// Due at or after this time.
    pub after: Option<Timestamp>,
    /// Open and due before this time (the caller passes now): the overdue ones.
    pub overdue_at: Option<Timestamp>,
    /// Without a due date.
    pub none: bool,
}

/// Pushes the conditions of `filter` for a query over `issues i`.
pub fn push_due_filter(query: &mut QueryBuilder<Db>, filter: &DueFilter) {
    if filter.none {
        query.push(" AND i.due_at IS NULL");
    }
    if let Some(before) = filter.before {
        query.push(" AND i.due_at < ").push_bind(before);
    }
    if let Some(after) = filter.after {
        query.push(" AND i.due_at >= ").push_bind(after);
    }
    if let Some(now) = filter.overdue_at {
        query.push(" AND i.is_closed = 0 AND i.due_at < ").push_bind(now);
    }
}
