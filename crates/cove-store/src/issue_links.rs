//! What links an issue to people and to timeline entries that point at rows (migration
//! `0018_labels_milestones_assignees.sql`): assignees (`issue_assignees`), mentions (`issue_mentions`),
//! and the timeline entries of labels, milestones and assignees.
//!
//! Rules (who may be assigned, what counts as a mention, who may do what) live in `cove-core`; this
//! module only stores and finds rows.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{CommentId, IssueId, LabelId, MilestoneId, TimelineId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A new timeline entry that points at a label, a milestone or a user, for [`insert_ref_entry`].
#[derive(Clone, Copy, Debug)]
pub struct NewRefEntry<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// The kind (`label_added`, `milestoned`, `assigned`, ...).
    pub kind: &'a str,
    /// Who did it.
    pub actor_id: Option<UserId>,
    /// The label.
    pub label_id: Option<LabelId>,
    /// The milestone.
    pub milestone_id: Option<MilestoneId>,
    /// The user (assigned or unassigned).
    pub subject_user_id: Option<UserId>,
    /// The name of the label or milestone, kept in the entry.
    pub name: Option<&'a str>,
    /// Creation time.
    pub now: Timestamp,
}

/// Appends an entry that points at something to an issue's timeline.
pub async fn insert_ref_entry(tx: &mut WriteTx, entry: &NewRefEntry<'_>) -> Result<TimelineId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, new_value, label_id, milestone_id, \
         subject_user_id, created_at, updated_at) VALUES ($1, $2, $3, '', $4, $5, $6, $7, $8, $8) \
         RETURNING id",
    )
    .bind(entry.issue_id)
    .bind(entry.kind)
    .bind(entry.actor_id)
    .bind(entry.name)
    .bind(entry.label_id)
    .bind(entry.milestone_id)
    .bind(entry.subject_user_id)
    .bind(entry.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// A user as shown next to an issue.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PersonRow {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
}

/// The assignees of an issue ordered by lowercase name.
pub async fn assignees<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
) -> Result<Vec<PersonRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT u.id, u.name, u.display_name FROM issue_assignees a JOIN users u ON u.id = a.user_id \
         WHERE a.issue_id = $1 ORDER BY u.lower_name",
    )
    .bind(issue)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Assigns a user; `false` when they were assigned already.
pub async fn assign(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO issue_assignees (issue_id, user_id, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (issue_id, user_id) DO NOTHING",
    )
    .bind(issue)
    .bind(user)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Removes an assignee; `false` when they were not assigned.
pub async fn unassign(tx: &mut WriteTx, issue: IssueId, user: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM issue_assignees WHERE issue_id = $1 AND user_id = $2")
        .bind(issue)
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The users mentioned in one text of an issue: its body (`comment` `None`) or a comment.
pub async fn mentioned_in<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    comment: Option<CommentId>,
) -> Result<Vec<UserId>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("SELECT user_id FROM issue_mentions WHERE issue_id = ");
    query.push_bind(issue);
    match comment {
        Some(comment) => {
            query.push(" AND comment_id = ").push_bind(comment);
        }
        None => {
            query.push(" AND comment_id IS NULL");
        }
    }
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// Forgets the mentions of one text of an issue (before it is stored again).
pub async fn clear_mentions(
    tx: &mut WriteTx,
    issue: IssueId,
    comment: Option<CommentId>,
) -> Result<(), StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("DELETE FROM issue_mentions WHERE issue_id = ");
    query.push_bind(issue);
    match comment {
        Some(comment) => {
            query.push(" AND comment_id = ").push_bind(comment);
        }
        None => {
            query.push(" AND comment_id IS NULL");
        }
    }
    query.build().execute(tx).await?;
    Ok(())
}

/// Stores that `user` is mentioned in one text of an issue.
pub async fn add_mention(
    tx: &mut WriteTx,
    issue: IssueId,
    comment: Option<CommentId>,
    user: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO issue_mentions (issue_id, comment_id, user_id, created_at) VALUES ($1, $2, $3, $4)",
    )
    .bind(issue)
    .bind(comment)
    .bind(user)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Pushes the condition "`user` is assigned" for a query over `issues i` (list filters of E10.2); `None`:
/// "nobody is assigned".
pub fn push_assigned_to(query: &mut QueryBuilder<Sqlite>, user: Option<UserId>) {
    match user {
        Some(user) => {
            query
                .push(" AND EXISTS (SELECT 1 FROM issue_assignees fa WHERE fa.issue_id = i.id AND fa.user_id = ")
                .push_bind(user)
                .push(")");
        }
        None => {
            query.push(" AND NOT EXISTS (SELECT 1 FROM issue_assignees fa WHERE fa.issue_id = i.id)");
        }
    }
}

/// Pushes the condition "`user` is mentioned in the body or a comment" for a query over `issues i` (list
/// filters of E10.2).
pub fn push_mentioning(query: &mut QueryBuilder<Sqlite>, user: UserId) {
    query
        .push(" AND EXISTS (SELECT 1 FROM issue_mentions fm WHERE fm.issue_id = i.id AND fm.user_id = ")
        .push_bind(user)
        .push(")");
}

/// The ids of the issues of `repo` assigned to `user` (`None`: to nobody), in order (the filter
/// [`push_assigned_to`] on its own).
pub async fn issue_ids_assigned_to<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: crate::ids::RepoId,
    user: Option<UserId>,
) -> Result<Vec<IssueId>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("SELECT i.id FROM issues i WHERE i.repository_id = ");
    query.push_bind(repo);
    push_assigned_to(&mut query, user);
    query.push(" ORDER BY i.id");
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// The ids of the issues of `repo` that mention `user`, in order (the filter [`push_mentioning`] on its
/// own).
pub async fn issue_ids_mentioning<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: crate::ids::RepoId,
    user: UserId,
) -> Result<Vec<IssueId>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("SELECT i.id FROM issues i WHERE i.repository_id = ");
    query.push_bind(repo);
    push_mentioning(&mut query, user);
    query.push(" ORDER BY i.id");
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// An assignee of an issue of a list.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct AssigneeRow {
    /// The issue.
    pub issue_id: IssueId,
    /// The assignee.
    #[sqlx(flatten)]
    pub person: PersonRow,
}

/// The assignees of each of `issues` (one query), ordered by issue and lowercase name.
pub async fn assignees_of_issues<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issues: &[IssueId],
) -> Result<Vec<AssigneeRow>, StoreError> {
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT a.issue_id, u.id, u.name, u.display_name FROM issue_assignees a \
         JOIN users u ON u.id = a.user_id WHERE a.issue_id IN (",
    );
    let mut separated = query.separated(", ");
    for issue in issues {
        separated.push_bind(*issue);
    }
    query.push(") ORDER BY a.issue_id, u.lower_name");
    Ok(query.build_query_as().fetch_all(executor).await?)
}
