//! Milestones (migration `0018_labels_milestones_assignees.sql`): the milestones of a repository and the
//! milestone of an issue (`issues.milestone_id`).
//!
//! Rules (titles, who may do what, progress, the overdue state) live in `cove-core`; this module only
//! stores and finds rows. Rows come with the number of open and closed issues in the milestone.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, MilestoneId, RepoId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The columns of [`MilestoneRow`], for `FROM milestones m`.
macro_rules! milestone_columns {
    () => {
        "m.id, m.repository_id, m.title, m.description, m.due_at, m.is_closed, m.closed_at, m.created_at, \
         m.updated_at, \
         (SELECT count(*) FROM issues i WHERE i.milestone_id = m.id AND i.is_closed = 0) AS open_issues, \
         (SELECT count(*) FROM issues i WHERE i.milestone_id = m.id AND i.is_closed = 1) AS closed_issues \
         FROM milestones m"
    };
}

/// A milestone as stored, with the number of issues in it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct MilestoneRow {
    /// The id.
    pub id: MilestoneId,
    /// The repository.
    pub repository_id: RepoId,
    /// The title as given.
    pub title: String,
    /// The description; empty when not given.
    pub description: String,
    /// The due date; `None` when there is none.
    pub due_at: Option<Timestamp>,
    /// Closed.
    #[sqlx(try_from = "Flag")]
    pub is_closed: bool,
    /// When it was closed; `None` while open.
    pub closed_at: Option<Timestamp>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// Open issues (and pull requests) in the milestone.
    pub open_issues: i64,
    /// Closed issues (and pull requests) in the milestone.
    pub closed_issues: i64,
}

/// A new milestone for [`insert`].
#[derive(Clone, Copy, Debug)]
pub struct NewMilestone<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// The title as given.
    pub title: &'a str,
    /// The title in lowercase (unique per repository).
    pub lower_title: &'a str,
    /// The description.
    pub description: &'a str,
    /// The due date.
    pub due_at: Option<Timestamp>,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts an open milestone. A title taken in the repository (compared in lowercase) is
/// [`StoreError::Conflict`].
pub async fn insert(tx: &mut WriteTx, milestone: &NewMilestone<'_>) -> Result<MilestoneId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO milestones (repository_id, title, lower_title, description, due_at, is_closed, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, 0, $6, $6) RETURNING id",
    )
    .bind(milestone.repository_id)
    .bind(milestone.title)
    .bind(milestone.lower_title)
    .bind(milestone.description)
    .bind(milestone.due_at)
    .bind(milestone.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The milestone `id` of `repo`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    id: MilestoneId,
) -> Result<Option<MilestoneRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        milestone_columns!(),
        " WHERE m.repository_id = $1 AND m.id = $2"
    ))
    .bind(repo)
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The milestone of `repo` with this lowercase title.
pub async fn get_by_lower_title<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    lower_title: &str,
) -> Result<Option<MilestoneRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        milestone_columns!(),
        " WHERE m.repository_id = $1 AND m.lower_title = $2"
    ))
    .bind(repo)
    .bind(lower_title)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// What [`update`] stores.
#[derive(Clone, Copy, Debug)]
pub struct MilestoneUpdate<'a> {
    /// The title as given.
    pub title: &'a str,
    /// The title in lowercase.
    pub lower_title: &'a str,
    /// The description.
    pub description: &'a str,
    /// The due date.
    pub due_at: Option<Timestamp>,
    /// The time of the change.
    pub now: Timestamp,
}

/// Replaces the title, description and due date. A title taken by another milestone is
/// [`StoreError::Conflict`].
pub async fn update(
    tx: &mut WriteTx,
    id: MilestoneId,
    milestone: &MilestoneUpdate<'_>,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE milestones SET title = $2, lower_title = $3, description = $4, due_at = $5, updated_at = $6 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(milestone.title)
    .bind(milestone.lower_title)
    .bind(milestone.description)
    .bind(milestone.due_at)
    .bind(milestone.now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Opens or closes a milestone, as a change at `now`.
pub async fn set_closed(
    tx: &mut WriteTx,
    id: MilestoneId,
    closed: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done =
        sqlx::query("UPDATE milestones SET is_closed = $2, closed_at = $3, updated_at = $4 WHERE id = $1")
            .bind(id)
            .bind(flag(closed))
            .bind(closed.then_some(now))
            .bind(now)
            .execute(tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes a milestone; the issues in it lose it (the foreign key), timeline entries keep their text and
/// lose the link.
pub async fn delete(tx: &mut WriteTx, id: MilestoneId) -> Result<(), StoreError> {
    let done = sqlx::query("DELETE FROM milestones WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListMilestones {
    /// The repository.
    pub repository_id: RepoId,
    /// Only open (`Some(false)`) or closed (`Some(true)`) milestones.
    pub closed: Option<bool>,
    /// Only milestones after this id (the cursor).
    pub after: Option<MilestoneId>,
    /// At most this many rows.
    pub limit: u32,
}

/// The milestones of a repository ordered by id.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListMilestones,
) -> Result<Vec<MilestoneRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT ",
        milestone_columns!(),
        " WHERE m.repository_id = "
    ));
    query.push_bind(filter.repository_id);
    if let Some(closed) = filter.closed {
        query.push(" AND m.is_closed = ").push_bind(flag(closed));
    }
    if let Some(after) = filter.after {
        query.push(" AND m.id > ").push_bind(after);
    }
    query
        .push(" ORDER BY m.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The milestone of an issue, `None` when it has none.
pub async fn of_issue<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Option<MilestoneRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        milestone_columns!(),
        " WHERE m.id = (SELECT milestone_id FROM issues WHERE id = $1)"
    ))
    .bind(issue)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Sets or clears the milestone of an issue. This is not a change of the issue's timestamps: the caller
/// records the timeline entry and touches the issue.
pub async fn set_of_issue(
    tx: &mut WriteTx,
    issue: IssueId,
    milestone: Option<MilestoneId>,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE issues SET milestone_id = $2 WHERE id = $1")
        .bind(issue)
        .bind(milestone)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The milestone id of an issue (`None`: none), read from the issue itself.
pub async fn id_of_issue<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Option<MilestoneId>, StoreError> {
    let id: Option<Option<MilestoneId>> = sqlx::query_scalar("SELECT milestone_id FROM issues WHERE id = $1")
        .bind(issue)
        .fetch_optional(executor)
        .await?;
    Ok(id.flatten())
}

/// Pushes the condition "the issue is in `milestone`" for a query over `issues i` (list filters of E10.2);
/// `None`: "the issue has no milestone".
pub fn push_in_milestone(query: &mut QueryBuilder<Db>, milestone: Option<MilestoneId>) {
    match milestone {
        Some(milestone) => {
            query.push(" AND i.milestone_id = ").push_bind(milestone);
        }
        None => {
            query.push(" AND i.milestone_id IS NULL");
        }
    }
}

/// The ids of the issues of `repo` in `milestone` (`None`: in none), in order (the filter
/// [`push_in_milestone`] on its own).
pub async fn issue_ids_in_milestone<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    milestone: Option<MilestoneId>,
) -> Result<Vec<IssueId>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT i.id FROM issues i WHERE i.repository_id = ");
    query.push_bind(repo);
    push_in_milestone(&mut query, milestone);
    query.push(" ORDER BY i.id");
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// The title of the milestone of each of `issues` that has one (one query): `(issue, title)`.
pub async fn titles_of_issues<'e>(
    executor: impl Executor<'e, Database = Db>,
    issues: &[IssueId],
) -> Result<Vec<(IssueId, String)>, StoreError> {
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT i.id, m.title FROM issues i JOIN milestones m ON m.id = i.milestone_id WHERE i.id IN (",
    );
    let mut separated = query.separated(", ");
    for issue in issues {
        separated.push_bind(*issue);
    }
    query.push(")");
    Ok(query.build_query_as().fetch_all(executor).await?)
}
