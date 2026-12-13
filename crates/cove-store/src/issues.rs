//! Issues (migration `0015_issues.sql`): the per-repository number index shared with pull requests
//! (`issue_indexes`), the issues, their timeline (`issue_timeline`, comments included) and the earlier
//! versions of edited content (`issue_content_versions`).
//!
//! Rules (who may do what, validation, which timeline kinds exist, when a version is kept) live in
//! `cove-core`; this module only stores and finds rows. Rows are read together with the names of the
//! users they point at (`None` when the account is gone).

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{CommentId, IssueId, RepoId, TimelineId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The columns of [`IssueRow`], for `FROM issues i LEFT JOIN users a ON a.id = i.author_id LEFT JOIN
/// users c ON c.id = i.closed_by_id`.
macro_rules! issue_columns {
    () => {
        "i.id, i.repository_id, i.number, i.kind, i.title, i.body, i.author_id, a.name AS author_name, \
         a.display_name AS author_display_name, i.is_closed, i.closed_at, i.closed_by_id, \
         c.name AS closed_by_name, c.display_name AS closed_by_display_name, i.state_reason, \
         i.comment_count, i.created_at, i.updated_at, i.edited_at \
         FROM issues i LEFT JOIN users a ON a.id = i.author_id LEFT JOIN users c ON c.id = i.closed_by_id"
    };
}

/// The columns of [`TimelineRow`], for `FROM issue_timeline t LEFT JOIN users a ON a.id = t.actor_id`.
macro_rules! timeline_columns {
    () => {
        "t.id, t.issue_id, t.kind, t.actor_id, a.name AS actor_name, a.display_name AS actor_display_name, \
         t.body, t.old_value, t.new_value, t.created_at, t.updated_at, t.edited_at \
         FROM issue_timeline t LEFT JOIN users a ON a.id = t.actor_id"
    };
}

/// An issue as stored, with the names of its author and of who closed it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct IssueRow {
    /// The id.
    pub id: IssueId,
    /// The repository.
    pub repository_id: RepoId,
    /// The number in the repository.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: String,
    /// The title.
    pub title: String,
    /// The latest version of the body.
    pub body: String,
    /// The author; `None` when the account is gone.
    pub author_id: Option<UserId>,
    /// The author's name.
    pub author_name: Option<String>,
    /// The author's display name.
    pub author_display_name: Option<String>,
    /// Closed.
    pub is_closed: bool,
    /// When it was closed; `None` while open.
    pub closed_at: Option<Timestamp>,
    /// Who closed it; `None` while open, or when the server did or the account is gone.
    pub closed_by_id: Option<UserId>,
    /// The name of who closed it.
    pub closed_by_name: Option<String>,
    /// The display name of who closed it.
    pub closed_by_display_name: Option<String>,
    /// Why it was closed; `None` while open.
    pub state_reason: Option<String>,
    /// The number of comments.
    pub comment_count: i64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change of the issue or its timeline.
    pub updated_at: Timestamp,
    /// Time of the last edit of the title or body.
    pub edited_at: Option<Timestamp>,
}

/// A new issue for [`insert`].
#[derive(Clone, Copy, Debug)]
pub struct NewIssue<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// The number, from [`next_number`].
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: &'a str,
    /// The title.
    pub title: &'a str,
    /// The body.
    pub body: &'a str,
    /// The author.
    pub author_id: Option<UserId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Gives out the next number of `repo` (1 for the first): one upsert on `issue_indexes`, inside the
/// creating transaction, so a number is never given out twice. Ported from Gitea (MIT),
/// models/db/index.go (`GetNextResourceIndex`), see THIRD-PARTY-NOTICES.md.
pub async fn next_number(tx: &mut WriteTx, repo: RepoId) -> Result<i64, StoreError> {
    let number = sqlx::query_scalar(
        "INSERT INTO issue_indexes (repository_id, max_index) VALUES ($1, 1) \
         ON CONFLICT (repository_id) DO UPDATE SET max_index = issue_indexes.max_index + 1 \
         RETURNING max_index",
    )
    .bind(repo)
    .fetch_one(tx)
    .await?;
    Ok(number)
}

/// Inserts an issue (open, no comments). A number given twice is [`StoreError::Conflict`].
pub async fn insert(tx: &mut WriteTx, issue: &NewIssue<'_>) -> Result<IssueId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issues (repository_id, number, kind, title, body, author_id, is_closed, comment_count, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, 0, 0, $7, $7) RETURNING id",
    )
    .bind(issue.repository_id)
    .bind(issue.number)
    .bind(issue.kind)
    .bind(issue.title)
    .bind(issue.body)
    .bind(issue.author_id)
    .bind(issue.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The issue (or pull request) `number` of `repo`.
pub async fn get_by_number<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    number: i64,
) -> Result<Option<IssueRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        issue_columns!(),
        " WHERE i.repository_id = $1 AND i.number = $2"
    ))
    .bind(repo)
    .bind(number)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Replaces the title and body of an issue, as an edit at `now`.
pub async fn update_content(
    tx: &mut WriteTx,
    id: IssueId,
    title: &str,
    body: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done =
        sqlx::query("UPDATE issues SET title = $2, body = $3, edited_at = $4, updated_at = $4 WHERE id = $1")
            .bind(id)
            .bind(title)
            .bind(body)
            .bind(now)
            .execute(tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// How [`set_state`] leaves an issue.
#[derive(Clone, Copy, Debug)]
pub enum IssueState<'a> {
    /// Open.
    Open,
    /// Closed by `by` (`None`: the server) for `reason`.
    Closed {
        /// Who closed it.
        by: Option<UserId>,
        /// Why.
        reason: &'a str,
    },
}

/// Opens or closes an issue, as a change at `now`.
pub async fn set_state(
    tx: &mut WriteTx,
    id: IssueId,
    state: IssueState<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let (closed, by, reason) = match state {
        IssueState::Open => (false, None, None),
        IssueState::Closed { by, reason } => (true, by, Some(reason)),
    };
    let done = sqlx::query(
        "UPDATE issues SET is_closed = $2, closed_at = $3, closed_by_id = $4, state_reason = $5, \
         updated_at = $6 WHERE id = $1",
    )
    .bind(id)
    .bind(closed)
    .bind(closed.then_some(now))
    .bind(by)
    .bind(reason)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Changes the comment count of an issue by `delta` and marks it changed at `now` (`delta` 0: only
/// marks it changed).
pub async fn touch(
    tx: &mut WriteTx,
    id: IssueId,
    comment_delta: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done =
        sqlx::query("UPDATE issues SET comment_count = comment_count + $2, updated_at = $3 WHERE id = $1")
            .bind(id)
            .bind(comment_delta)
            .bind(now)
            .execute(tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// An entry of an issue's timeline as stored, with the actor's names.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TimelineRow {
    /// The id.
    pub id: TimelineId,
    /// The issue.
    pub issue_id: IssueId,
    /// The kind (`comment`, `closed`, ...).
    pub kind: String,
    /// Who did it; `None`: the server, or an account that is gone.
    pub actor_id: Option<UserId>,
    /// Their name.
    pub actor_name: Option<String>,
    /// Their display name.
    pub actor_display_name: Option<String>,
    /// A comment's text; empty for other kinds.
    pub body: String,
    /// The value before (`title_changed`).
    pub old_value: Option<String>,
    /// The value after (`title_changed`; `closed`: the state reason).
    pub new_value: Option<String>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// A comment's last edit.
    pub edited_at: Option<Timestamp>,
}

/// A new timeline entry for [`insert_entry`].
#[derive(Clone, Copy, Debug)]
pub struct NewEntry<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// The kind.
    pub kind: &'a str,
    /// Who did it.
    pub actor_id: Option<UserId>,
    /// A comment's text; empty for other kinds.
    pub body: &'a str,
    /// The value before.
    pub old_value: Option<&'a str>,
    /// The value after.
    pub new_value: Option<&'a str>,
    /// Creation time.
    pub now: Timestamp,
}

/// Appends an entry to an issue's timeline.
pub async fn insert_entry(tx: &mut WriteTx, entry: &NewEntry<'_>) -> Result<TimelineId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, old_value, new_value, created_at, \
         updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7) RETURNING id",
    )
    .bind(entry.issue_id)
    .bind(entry.kind)
    .bind(entry.actor_id)
    .bind(entry.body)
    .bind(entry.old_value)
    .bind(entry.new_value)
    .bind(entry.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The entry `id` of the timeline of `issue`.
pub async fn get_entry<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    id: TimelineId,
) -> Result<Option<TimelineRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        timeline_columns!(),
        " WHERE t.issue_id = $1 AND t.id = $2"
    ))
    .bind(issue)
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Replaces the text of a comment, as an edit at `now`.
pub async fn update_comment(
    tx: &mut WriteTx,
    id: CommentId,
    body: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE issue_timeline SET body = $2, edited_at = $3, updated_at = $3 WHERE id = $1 AND kind = 'comment'",
    )
    .bind(id)
    .bind(body)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes a timeline entry (and, by the foreign keys, the versions of a comment).
pub async fn delete_entry(tx: &mut WriteTx, id: TimelineId) -> Result<(), StoreError> {
    let done = sqlx::query("DELETE FROM issue_timeline WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The position of [`list_timeline`].
#[derive(Clone, Copy, Debug)]
pub struct ListTimeline {
    /// The issue.
    pub issue_id: IssueId,
    /// Only entries after this `(created_at, id)` (the cursor).
    pub after: Option<(Timestamp, TimelineId)>,
    /// At most this many rows.
    pub limit: u32,
}

/// The timeline of an issue, oldest first, ordered by `(created_at, id)`.
pub async fn list_timeline<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListTimeline,
) -> Result<Vec<TimelineRow>, StoreError> {
    let mut query =
        QueryBuilder::<Sqlite>::new(concat!("SELECT ", timeline_columns!(), " WHERE t.issue_id = "));
    query.push_bind(filter.issue_id);
    if let Some((at, id)) = filter.after {
        query
            .push(" AND (t.created_at, t.id) > (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY t.created_at, t.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// An earlier (or the latest) version of a body, with the editor's names.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct VersionRow {
    /// The id.
    pub id: i64,
    /// Who wrote it; `None`: the server, or an account that is gone.
    pub editor_id: Option<UserId>,
    /// Their name.
    pub editor_name: Option<String>,
    /// Their display name.
    pub editor_display_name: Option<String>,
    /// The text.
    pub body: String,
    /// When it was written.
    pub created_at: Timestamp,
}

/// A new version for [`insert_version`].
#[derive(Clone, Copy, Debug)]
pub struct NewVersion<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// The comment; `None`: the issue's body.
    pub comment_id: Option<CommentId>,
    /// Who wrote it.
    pub editor_id: Option<UserId>,
    /// The text.
    pub body: &'a str,
    /// When it was written.
    pub created_at: Timestamp,
}

/// Pushes the condition "the versions of `comment` of `issue`" (`None`: the issue's body).
fn push_content(query: &mut QueryBuilder<Sqlite>, issue: IssueId, comment: Option<CommentId>) {
    query.push(" WHERE v.issue_id = ").push_bind(issue);
    match comment {
        Some(comment) => {
            query.push(" AND v.comment_id = ").push_bind(comment);
        }
        None => {
            query.push(" AND v.comment_id IS NULL");
        }
    }
}

/// Whether the content has any stored version (it was edited before).
pub async fn has_versions<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    comment: Option<CommentId>,
) -> Result<bool, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("SELECT v.id FROM issue_content_versions v");
    push_content(&mut query, issue, comment);
    query.push(" LIMIT 1");
    let found: Option<i64> = query.build_query_scalar().fetch_optional(executor).await?;
    Ok(found.is_some())
}

/// Stores a version of a content.
pub async fn insert_version(tx: &mut WriteTx, version: &NewVersion<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO issue_content_versions (issue_id, comment_id, editor_id, body, created_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(version.issue_id)
    .bind(version.comment_id)
    .bind(version.editor_id)
    .bind(version.body)
    .bind(version.created_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// The position of [`list_versions`].
#[derive(Clone, Copy, Debug)]
pub struct ListVersions {
    /// The issue.
    pub issue_id: IssueId,
    /// The comment; `None`: the issue's body.
    pub comment_id: Option<CommentId>,
    /// Only versions before this `(created_at, id)` (the cursor).
    pub before: Option<(Timestamp, i64)>,
    /// At most this many rows.
    pub limit: u32,
}

/// The stored versions of a content, newest first, ordered by `(created_at, id)` descending.
pub async fn list_versions<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListVersions,
) -> Result<Vec<VersionRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT v.id, v.editor_id, e.name AS editor_name, e.display_name AS editor_display_name, v.body, \
         v.created_at FROM issue_content_versions v LEFT JOIN users e ON e.id = v.editor_id",
    );
    push_content(&mut query, filter.issue_id, filter.comment_id);
    if let Some((at, id)) = filter.before {
        query
            .push(" AND (v.created_at, v.id) < (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY v.created_at DESC, v.id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
