//! Organization-level labels (migration `0041_org_labels.sql`): the labels of an organization
//! (`org_labels`) and the ones on an issue (`issue_org_labels`).
//!
//! Rules (names, colours, who may manage them, name clashes with repository labels) live in `cove-core`;
//! this module stores and finds rows. An organization label is on an issue only for as long as the
//! issue's repository is owned by the label's organization: every query that reads `issue_org_labels`
//! joins `issues` and `repositories` and checks it.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::TimelineId;
use crate::ids::{IssueId, LabelId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// An organization label as stored, with the number of issues that carry it (in all repositories of the
/// organization).
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct OrgLabelRow {
    /// The id (in the table of organization labels).
    pub id: LabelId,
    /// The organization.
    pub organization_id: UserId,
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

/// `SELECT` columns of [`OrgLabelRow`] for `FROM org_labels l`, with counts over all repositories the
/// organization owns.
macro_rules! org_label_columns {
    () => {
        "l.id, l.organization_id, l.name, l.color, l.description, l.is_exclusive, l.created_at, l.updated_at, \
         (SELECT count(*) FROM issue_org_labels il JOIN issues i ON i.id = il.issue_id \
            JOIN repositories r ON r.id = i.repository_id \
          WHERE il.org_label_id = l.id AND r.owner_id = l.organization_id AND i.is_closed = 0) AS open_issues, \
         (SELECT count(*) FROM issue_org_labels il JOIN issues i ON i.id = il.issue_id \
            JOIN repositories r ON r.id = i.repository_id \
          WHERE il.org_label_id = l.id AND r.owner_id = l.organization_id AND i.is_closed = 1) AS closed_issues \
         FROM org_labels l"
    };
}

/// A new organization label for [`insert`].
#[derive(Clone, Copy, Debug)]
pub struct NewOrgLabel<'a> {
    /// The organization.
    pub organization_id: UserId,
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase (unique per organization).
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

/// Inserts a label. A name taken in the organization (compared in lowercase) is
/// [`StoreError::Conflict`].
pub async fn insert(tx: &mut WriteTx, label: &NewOrgLabel<'_>) -> Result<LabelId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO org_labels (organization_id, name, lower_name, color, description, is_exclusive, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7) RETURNING id",
    )
    .bind(label.organization_id)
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

/// The label `id` of `organization`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    organization: UserId,
    id: LabelId,
) -> Result<Option<OrgLabelRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        org_label_columns!(),
        " WHERE l.organization_id = $1 AND l.id = $2"
    ))
    .bind(organization)
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The label of `organization` with this lowercase name.
pub async fn get_by_lower_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    organization: UserId,
    lower_name: &str,
) -> Result<Option<OrgLabelRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        org_label_columns!(),
        " WHERE l.organization_id = $1 AND l.lower_name = $2"
    ))
    .bind(organization)
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// What [`update`] stores.
#[derive(Clone, Copy, Debug)]
pub struct OrgLabelUpdate<'a> {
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
pub async fn update(tx: &mut WriteTx, id: LabelId, label: &OrgLabelUpdate<'_>) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE org_labels SET name = $2, lower_name = $3, color = $4, description = $5, is_exclusive = $6, \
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

/// Deletes a label; its rows in `issue_org_labels` go with it, timeline entries keep their text and lose
/// the link.
pub async fn delete(tx: &mut WriteTx, id: LabelId) -> Result<(), StoreError> {
    let done = sqlx::query("DELETE FROM org_labels WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The labels of an organization ordered by lowercase name, after `after` (a lowercase name).
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    organization: UserId,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<OrgLabelRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT ",
        org_label_columns!(),
        " WHERE l.organization_id = "
    ));
    query.push_bind(organization);
    if let Some(after) = after {
        query.push(" AND l.lower_name > ").push_bind(after.to_owned());
    }
    query
        .push(" ORDER BY l.lower_name LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// An entry of the combined list of a repository: its own labels and those of the organization that owns
/// it, with counts over the issues of that repository.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CombinedRow {
    /// `0`: a label of the repository, `1`: of the organization.
    pub origin: i64,
    /// The id in the table of its origin.
    pub id: LabelId,
    /// The name as given.
    pub name: String,
    /// The name in lowercase.
    pub lower_name: String,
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
    /// Open issues (and pull requests) of the repository with the label.
    pub open_issues: i64,
    /// Closed issues (and pull requests) of the repository with the label.
    pub closed_issues: i64,
}

/// The labels of a repository and, when its owner is an organization (`organization`), the labels of that
/// organization, ordered by `(lowercase name, origin)` (a name in both comes twice, the repository's
/// first), after `after`, at most `limit` rows. The counts are those of the repository's issues.
pub async fn list_combined<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    organization: Option<UserId>,
    after: Option<(&str, i64)>,
    limit: u32,
) -> Result<Vec<CombinedRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(
        "SELECT * FROM ( \
           SELECT 0 AS origin, l.id, l.name, l.lower_name, l.color, l.description, l.is_exclusive, \
                  l.created_at, l.updated_at, \
             (SELECT count(*) FROM issue_labels il JOIN issues i ON i.id = il.issue_id \
              WHERE il.label_id = l.id AND i.is_closed = 0) AS open_issues, \
             (SELECT count(*) FROM issue_labels il JOIN issues i ON i.id = il.issue_id \
              WHERE il.label_id = l.id AND i.is_closed = 1) AS closed_issues \
           FROM labels l WHERE l.repository_id = ",
    );
    query.push_bind(repo);
    if let Some(organization) = organization {
        query
            .push(
                " UNION ALL \
                 SELECT 1 AS origin, l.id, l.name, l.lower_name, l.color, l.description, l.is_exclusive, \
                        l.created_at, l.updated_at, \
                   (SELECT count(*) FROM issue_org_labels il JOIN issues i ON i.id = il.issue_id \
                    WHERE il.org_label_id = l.id AND i.repository_id = ",
            )
            .push_bind(repo)
            .push(
                " AND i.is_closed = 0) AS open_issues, \
                   (SELECT count(*) FROM issue_org_labels il JOIN issues i ON i.id = il.issue_id \
                    WHERE il.org_label_id = l.id AND i.repository_id = ",
            )
            .push_bind(repo)
            .push(" AND i.is_closed = 1) AS closed_issues FROM org_labels l WHERE l.organization_id = ")
            .push_bind(organization);
    }
    query.push(") c");
    if let Some((name, origin)) = after {
        query
            .push(" WHERE (c.lower_name > ")
            .push_bind(name.to_owned())
            .push(" OR (c.lower_name = ")
            .push_bind(name.to_owned())
            .push(" AND c.origin > ")
            .push_bind(origin)
            .push("))");
    }
    query
        .push(" ORDER BY c.lower_name, c.origin LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The organization labels on an issue ordered by lowercase name (those whose organization still owns the
/// issue's repository), with the counts of the whole organization.
pub async fn of_issue<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Vec<OrgLabelRow>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        org_label_columns!(),
        " WHERE l.id IN (SELECT il.org_label_id FROM issue_org_labels il JOIN issues i ON i.id = il.issue_id \
           JOIN repositories r ON r.id = i.repository_id \
           WHERE il.issue_id = $1 AND r.owner_id = l.organization_id) ORDER BY l.lower_name"
    ))
    .bind(issue)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Puts an organization label on an issue; `false` when it was on it already. The caller has checked that
/// the issue's repository belongs to the label's organization.
pub async fn attach(
    tx: &mut WriteTx,
    issue: IssueId,
    label: LabelId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO issue_org_labels (issue_id, org_label_id, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (issue_id, org_label_id) DO NOTHING",
    )
    .bind(issue)
    .bind(label)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Takes an organization label off an issue; `false` when it was not on it.
pub async fn detach(tx: &mut WriteTx, issue: IssueId, label: LabelId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM issue_org_labels WHERE issue_id = $1 AND org_label_id = $2")
        .bind(issue)
        .bind(label)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// A timeline entry about an organization label, for [`insert_entry`].
#[derive(Clone, Copy, Debug)]
pub struct NewOrgLabelEntry<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// `label_added` or `label_removed`.
    pub kind: &'a str,
    /// Who did it.
    pub actor_id: Option<UserId>,
    /// The label.
    pub org_label_id: LabelId,
    /// The name of the label, kept in the entry.
    pub name: &'a str,
    /// Creation time.
    pub now: Timestamp,
}

/// Appends the entry to the issue's timeline.
pub async fn insert_entry(tx: &mut WriteTx, entry: &NewOrgLabelEntry<'_>) -> Result<TimelineId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, new_value, org_label_id, created_at, \
         updated_at) VALUES ($1, $2, $3, '', $4, $5, $6, $6) RETURNING id",
    )
    .bind(entry.issue_id)
    .bind(entry.kind)
    .bind(entry.actor_id)
    .bind(entry.name)
    .bind(entry.org_label_id)
    .bind(entry.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}
