//! Labels (migration `0018_labels_milestones_assignees.sql`): the labels of a repository (`labels`) and
//! the labels on an issue (`issue_labels`).
//!
//! Rules (names, colours, exclusive scopes, who may do what) live in `cove-core`; this module only
//! stores and finds rows. Rows of a label come with the number of open and closed issues that carry it.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, LabelId, RepoId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The columns of [`LabelRow`], for `FROM labels l`.
macro_rules! label_columns {
    () => {
        "l.id, l.repository_id, l.name, l.color, l.description, l.is_exclusive, l.created_at, l.updated_at, \
         (SELECT count(*) FROM issue_labels il JOIN issues i ON i.id = il.issue_id \
          WHERE il.label_id = l.id AND i.is_closed = 0) AS open_issues, \
         (SELECT count(*) FROM issue_labels il JOIN issues i ON i.id = il.issue_id \
          WHERE il.label_id = l.id AND i.is_closed = 1) AS closed_issues \
         FROM labels l"
    };
}

/// A label as stored, with the number of issues that carry it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LabelRow {
    /// The id.
    pub id: LabelId,
    /// The repository.
    pub repository_id: RepoId,
    /// The name as given.
    pub name: String,
    /// The colour, `#rrggbb`.
    pub color: String,
    /// The description; empty when not given.
    pub description: String,
    /// Exclusive within its scope.
    #[sqlx(try_from = "Flag")]
    pub is_exclusive: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// Open issues (and pull requests) with the label.
    pub open_issues: i64,
    /// Closed issues (and pull requests) with the label.
    pub closed_issues: i64,
}

/// A new label for [`insert`].
#[derive(Clone, Copy, Debug)]
pub struct NewLabel<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase (unique per repository).
    pub lower_name: &'a str,
    /// The colour, `#rrggbb`.
    pub color: &'a str,
    /// The description.
    pub description: &'a str,
    /// Exclusive within its scope.
    pub is_exclusive: bool,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a label. A name taken in the repository (compared in lowercase) is [`StoreError::Conflict`].
pub async fn insert(tx: &mut WriteTx, label: &NewLabel<'_>) -> Result<LabelId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO labels (repository_id, name, lower_name, color, description, is_exclusive, created_at, \
         updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7) RETURNING id",
    )
    .bind(label.repository_id)
    .bind(label.name)
    .bind(label.lower_name)
    .bind(label.color)
    .bind(label.description)
    .bind(flag(label.is_exclusive))
    .bind(label.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The label `id` of `repo`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    id: LabelId,
) -> Result<Option<LabelRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        label_columns!(),
        " WHERE l.repository_id = $1 AND l.id = $2"
    ))
    .bind(repo)
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The label of `repo` with this lowercase name.
pub async fn get_by_lower_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    lower_name: &str,
) -> Result<Option<LabelRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        label_columns!(),
        " WHERE l.repository_id = $1 AND l.lower_name = $2"
    ))
    .bind(repo)
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// What [`update`] stores.
#[derive(Clone, Copy, Debug)]
pub struct LabelUpdate<'a> {
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The colour, `#rrggbb`.
    pub color: &'a str,
    /// The description.
    pub description: &'a str,
    /// Exclusive within its scope.
    pub is_exclusive: bool,
    /// The time of the change.
    pub now: Timestamp,
}

/// Replaces the fields of a label. A name taken by another label is [`StoreError::Conflict`].
pub async fn update(tx: &mut WriteTx, id: LabelId, label: &LabelUpdate<'_>) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE labels SET name = $2, lower_name = $3, color = $4, description = $5, is_exclusive = $6, \
         updated_at = $7 WHERE id = $1",
    )
    .bind(id)
    .bind(label.name)
    .bind(label.lower_name)
    .bind(label.color)
    .bind(label.description)
    .bind(flag(label.is_exclusive))
    .bind(label.now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes a label; the rows of `issue_labels` go with it (the foreign keys), timeline entries keep their
/// text and lose the link.
pub async fn delete(tx: &mut WriteTx, id: LabelId) -> Result<(), StoreError> {
    let done = sqlx::query("DELETE FROM labels WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The position of [`list`].
#[derive(Clone, Debug)]
pub struct ListLabels {
    /// The repository.
    pub repository_id: RepoId,
    /// Only labels after this lowercase name (the cursor).
    pub after: Option<String>,
    /// At most this many rows.
    pub limit: u32,
}

/// The labels of a repository ordered by lowercase name.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListLabels,
) -> Result<Vec<LabelRow>, StoreError> {
    let mut query =
        QueryBuilder::<Db>::new(concat!("SELECT ", label_columns!(), " WHERE l.repository_id = "));
    query.push_bind(filter.repository_id);
    if let Some(after) = &filter.after {
        query.push(" AND l.lower_name > ").push_bind(after.clone());
    }
    query
        .push(" ORDER BY l.lower_name LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The labels on an issue ordered by lowercase name.
pub async fn of_issue<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Vec<LabelRow>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        label_columns!(),
        " WHERE l.id IN (SELECT label_id FROM issue_labels WHERE issue_id = $1) ORDER BY l.lower_name"
    ))
    .bind(issue)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Puts a label on an issue; `false` when it was on it already.
pub async fn attach(
    tx: &mut WriteTx,
    issue: IssueId,
    label: LabelId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO issue_labels (issue_id, label_id, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (issue_id, label_id) DO NOTHING",
    )
    .bind(issue)
    .bind(label)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Takes a label off an issue; `false` when it was not on it.
pub async fn detach(tx: &mut WriteTx, issue: IssueId, label: LabelId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM issue_labels WHERE issue_id = $1 AND label_id = $2")
        .bind(issue)
        .bind(label)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Pushes the condition "the issue carries `label`" for a query over `issues i` (list filters of E10.2):
/// ` AND EXISTS (...)`. Call it once per label for "all of these labels".
pub fn push_has_label(query: &mut QueryBuilder<Db>, label: LabelId) {
    query
        .push(" AND EXISTS (SELECT 1 FROM issue_labels fl WHERE fl.issue_id = i.id AND fl.label_id = ")
        .push_bind(label)
        .push(")");
}

/// Pushes the condition "the issue carries none of the labels" for a query over `issues i`.
pub fn push_has_no_label(query: &mut QueryBuilder<Db>) {
    query.push(" AND NOT EXISTS (SELECT 1 FROM issue_labels fl WHERE fl.issue_id = i.id)");
}

/// The ids of the issues of `repo` that carry `label`, in order (the filter [`push_has_label`] on its own).
pub async fn issue_ids_with_label<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    label: LabelId,
) -> Result<Vec<IssueId>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT i.id FROM issues i WHERE i.repository_id = ");
    query.push_bind(repo);
    push_has_label(&mut query, label);
    query.push(" ORDER BY i.id");
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// A label on an issue of a list: the issue and what a chip needs.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ChipRow {
    /// The issue.
    pub issue_id: IssueId,
    /// The name as given.
    pub name: String,
    /// The colour, `#rrggbb`.
    pub color: String,
}

/// The labels on each of `issues` (one query), ordered by issue and lowercase name: the repository's and
/// the organization's (E10.21; those whose organization still owns the issue's repository).
pub async fn chips_of_issues<'e>(
    executor: impl Executor<'e, Database = Db>,
    issues: &[IssueId],
) -> Result<Vec<ChipRow>, StoreError> {
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT issue_id, name, color FROM ( \
           SELECT il.issue_id, l.name, l.color, l.lower_name, 0 AS origin FROM issue_labels il \
             JOIN labels l ON l.id = il.label_id WHERE il.issue_id IN (",
    );
    let mut separated = query.separated(", ");
    for issue in issues {
        separated.push_bind(*issue);
    }
    query.push(
        ") UNION ALL \
           SELECT il.issue_id, l.name, l.color, l.lower_name, 1 AS origin FROM issue_org_labels il \
             JOIN org_labels l ON l.id = il.org_label_id JOIN issues i ON i.id = il.issue_id \
             JOIN repositories r ON r.id = i.repository_id \
             WHERE r.owner_id = l.organization_id AND il.issue_id IN (",
    );
    let mut separated = query.separated(", ");
    for issue in issues {
        separated.push_bind(*issue);
    }
    query.push(")) ORDER BY issue_id, lower_name, origin");
    Ok(query.build_query_as().fetch_all(executor).await?)
}
