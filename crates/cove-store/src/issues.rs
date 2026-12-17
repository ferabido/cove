//! Issues (migration `0015_issues.sql`): the per-repository number index shared with pull requests
//! (`issue_indexes`), the issues, their timeline (`issue_timeline`, comments included) and the earlier
//! versions of edited content (`issue_content_versions`).
//!
//! Rules (who may do what, validation, which timeline kinds exist, when a version is kept) live in
//! `cove-core`; this module only stores and finds rows. Rows are read together with the names of the
//! users they point at (`None` when the account is gone).

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::grants::TeamUnit;
use crate::ids::{CommentId, IssueId, RepoId, TimelineId, UserId};
use crate::repos::{Visible, push_visibility_for};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The fields of [`IssueRow`], for a query over `issues i LEFT JOIN users a ON a.id = i.author_id LEFT JOIN
/// users c ON c.id = i.closed_by_id`.
macro_rules! issue_fields {
    () => {
        "i.id, i.repository_id, i.number, i.kind, i.title, i.body, i.author_id, a.name AS author_name, \
         a.display_name AS author_display_name, i.is_closed, i.closed_at, i.closed_by_id, \
         c.name AS closed_by_name, c.display_name AS closed_by_display_name, i.state_reason, \
         i.comment_count, i.created_at, i.updated_at, i.edited_at, i.pin_position, i.is_locked, i.lock_reason, \
         i.due_at"
    };
}

/// [`issue_fields!`] and the `FROM` clause that provides them.
macro_rules! issue_columns {
    () => {
        concat!(
            issue_fields!(),
            " FROM issues i LEFT JOIN users a ON a.id = i.author_id LEFT JOIN users c ON c.id = i.closed_by_id"
        )
    };
}

/// The columns of [`TimelineRow`], for `FROM issue_timeline t LEFT JOIN users a ON a.id = t.actor_id LEFT
/// JOIN users s ON s.id = t.subject_user_id`.
macro_rules! timeline_columns {
    () => {
        "t.id, t.issue_id, t.kind, t.actor_id, a.name AS actor_name, a.display_name AS actor_display_name, \
         t.body, t.old_value, t.new_value, t.created_at, t.updated_at, t.edited_at, t.label_id, t.org_label_id, \
         t.milestone_id, t.subject_user_id, t.ref_issue_id, t.ref_comment_id, t.ref_repo_id, t.project_id, t.project_title, t.commit_count, t.review_id, t.thread_id, t.team_id, s.name AS subject_name, s.display_name AS subject_display_name \
         FROM issue_timeline t LEFT JOIN users a ON a.id = t.actor_id \
         LEFT JOIN users s ON s.id = t.subject_user_id"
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
    #[sqlx(try_from = "Flag")]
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
    /// The position among the pinned issues of the repository; `None`: not pinned.
    pub pin_position: Option<i64>,
    /// Locked: only collaborators may comment or react.
    #[sqlx(try_from = "Flag")]
    pub is_locked: bool,
    /// Why it is locked (`off_topic`, `too_heated`, `resolved`, `spam`); `None`: no reason or not locked.
    pub lock_reason: Option<String>,
    /// The due date; `None`: none.
    pub due_at: Option<Timestamp>,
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
    executor: impl Executor<'e, Database = Db>,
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

/// The issue (or pull request) with this id.
pub async fn get_by_id<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: IssueId,
) -> Result<Option<IssueRow>, StoreError> {
    let row = sqlx::query_as(concat!("SELECT ", issue_columns!(), " WHERE i.id = $1"))
        .bind(id)
        .fetch_optional(executor)
        .await?;
    Ok(row)
}

/// The pinned issues of `repo` in the order of their positions (E10.16).
pub async fn pinned_issues<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<Vec<IssueRow>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        issue_columns!(),
        " WHERE i.repository_id = $1 AND i.pin_position IS NOT NULL ORDER BY i.pin_position, i.id"
    ))
    .bind(repo)
    .fetch_all(executor)
    .await?;
    Ok(rows)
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
    .bind(flag(closed))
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
    /// The label of `label_added` and `label_removed` entries (`None` once it is deleted).
    pub label_id: Option<crate::ids::LabelId>,
    /// The organization label of `label_added` and `label_removed` entries (`None` once it is deleted, or
    /// when the entry is about a repository label; E10.21).
    pub org_label_id: Option<crate::ids::LabelId>,
    /// The milestone of `milestoned` and `demilestoned` entries (`None` once it is deleted).
    pub milestone_id: Option<crate::ids::MilestoneId>,
    /// The user of `assigned` and `unassigned` entries (`None` once the account is gone).
    pub subject_user_id: Option<UserId>,
    /// Their name.
    pub subject_name: Option<String>,
    /// Their display name.
    pub subject_display_name: Option<String>,
    /// `referenced`: the issue whose text mentions this one.
    pub ref_issue_id: Option<IssueId>,
    /// `referenced`: the comment that mentions this issue (`None`: the body of `ref_issue_id`).
    pub ref_comment_id: Option<TimelineId>,
    /// `commit_referenced`: the repository the commit lives in.
    pub ref_repo_id: Option<RepoId>,
    /// The project of `project_added`, `project_moved` and `project_removed` entries (`None` once it is
    /// deleted; E21.4).
    pub project_id: Option<crate::ids::ProjectId>,
    /// The title of that project when the entry was written.
    pub project_title: Option<String>,
    /// The number of commits of a push to a pull request's head branch (`pull_pushed`; E11.1).
    pub commit_count: Option<i64>,
    /// The review of `review_submitted` and `review_dismissed` entries (`None` once it is deleted; E11.9).
    pub review_id: Option<crate::ids::ReviewId>,
    /// The thread of `review_reply` entries (`None` once it is deleted; E11.8).
    pub thread_id: Option<crate::ids::ReviewThreadId>,
    /// The team of `review_requested` and `review_request_removed` entries (`None` once it is deleted).
    pub team_id: Option<crate::ids::TeamId>,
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
    executor: impl Executor<'e, Database = Db>,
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
    executor: impl Executor<'e, Database = Db>,
    filter: &ListTimeline,
) -> Result<Vec<TimelineRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!("SELECT ", timeline_columns!(), " WHERE t.issue_id = "));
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
fn push_content(query: &mut QueryBuilder<Db>, issue: IssueId, comment: Option<CommentId>) {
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
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    comment: Option<CommentId>,
) -> Result<bool, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT v.id FROM issue_content_versions v");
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

/// The newest version of a content (the one that is its current text): its id, or `None` without versions.
pub async fn newest_version<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    comment: Option<CommentId>,
) -> Result<Option<i64>, StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT v.id FROM issue_content_versions v");
    push_content(&mut query, issue, comment);
    query.push(" ORDER BY v.created_at DESC, v.id DESC LIMIT 1");
    Ok(query.build_query_scalar().fetch_optional(executor).await?)
}

/// Deletes one version of a content (E10.20). `false` when the content has no such version.
pub async fn delete_version(
    tx: &mut WriteTx,
    issue: IssueId,
    comment: Option<CommentId>,
    id: i64,
) -> Result<bool, StoreError> {
    let mut query = QueryBuilder::<Db>::new("DELETE FROM issue_content_versions WHERE id = ");
    query
        .push_bind(id)
        .push(" AND issue_id = ")
        .push_bind(issue)
        .push(" AND comment_id IS ");
    match comment {
        Some(comment) => {
            query.push("(SELECT ").push_bind(comment).push(")");
        }
        None => {
            query.push("NULL");
        }
    }
    let done = query.build().execute(tx).await?;
    Ok(done.rows_affected() > 0)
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
    executor: impl Executor<'e, Database = Db>,
    filter: &ListVersions,
) -> Result<Vec<VersionRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(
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

// ---------------------------------------------------------------------------------------------------
// Lists (E10.2)

/// Where [`list`] and [`count_by_state`] look.
#[derive(Clone, Copy, Debug)]
pub enum Where<'a> {
    /// One repository; the caller has checked that it may be read.
    Repository(RepoId),
    /// Every repository the filter shows (the SQL twin of the access decision, `push_visibility_for`) whose
    /// issues unit is on.
    Visible {
        /// The repositories the actor may see.
        visible: Visible,
        /// Only these repositories (a token's restriction).
        only: Option<&'a [RepoId]>,
    },
}

/// What a list selects. Every field narrows the result; the default selects all issues of `kind`.
#[derive(Clone, Copy, Debug)]
pub struct IssueFilter<'a> {
    /// Where to look.
    pub scope: Where<'a>,
    /// `issue` or `pull_request`.
    pub kind: &'a str,
    /// `Some(false)`: open, `Some(true)`: closed, `None`: both ([`count_by_state`] ignores it).
    pub closed: Option<bool>,
    /// Only issues of the user with this lowercase name.
    pub author_lower_name: Option<&'a str>,
    /// Only issues whose title, body or a comment has every word of this text (as a prefix; see
    /// [`search_expression`]).
    pub text: Option<&'a str>,
    /// Created at or after this time.
    pub created_from: Option<Timestamp>,
    /// Created before this time.
    pub created_until: Option<Timestamp>,
    /// Last changed at or after this time.
    pub updated_from: Option<Timestamp>,
    /// Last changed before this time.
    pub updated_until: Option<Timestamp>,
    /// Only issues that carry every one of these labels (lowercase names; a label is found by its name in
    /// the repository of the issue).
    pub labels: &'a [String],
    /// Only issues in the milestone with this lowercase title (of the issue's repository).
    pub milestone_lower_title: Option<&'a str>,
    /// Only issues without a milestone.
    pub no_milestone: bool,
    /// Only issues assigned to the user with this lowercase name.
    pub assignee_lower_name: Option<&'a str>,
    /// Only issues with no assignee.
    pub no_assignee: bool,
    /// Only issues that mention the user with this lowercase name (body or a comment).
    pub mentioned_lower_name: Option<&'a str>,
    /// Conditions on the due date (E10.16).
    pub due: crate::issue_flags::DueFilter,
    /// Only issues on the board of this project (E21.4).
    pub project: Option<crate::ids::ProjectId>,
    /// Only issues on no project board.
    pub no_project: bool,
    /// Conditions on pull requests (E11.6); ignored unless `kind` is `pull_request`.
    pub pull: crate::pulls::PullFilter<'a>,
}

impl<'a> IssueFilter<'a> {
    /// All issues of `kind` in `scope`.
    pub fn new(scope: Where<'a>, kind: &'a str) -> Self {
        Self {
            scope,
            kind,
            closed: None,
            author_lower_name: None,
            text: None,
            created_from: None,
            created_until: None,
            updated_from: None,
            updated_until: None,
            labels: &[],
            milestone_lower_title: None,
            no_milestone: false,
            assignee_lower_name: None,
            no_assignee: false,
            mentioned_lower_name: None,
            due: crate::issue_flags::DueFilter::default(),
            project: None,
            no_project: false,
            pull: crate::pulls::PullFilter::default(),
        }
    }
}

/// The FTS5 match expression for the user's search text: its words (runs of letters and digits, as the
/// tokenizer of the index splits them), each as a quoted prefix term, all of which must match. Nothing of
/// the text reaches the expression but those words, so the syntax of FTS5 (`AND`, `NEAR`, `-`, `:`, `"`,
/// `*`, ...) cannot be injected. `None`: the text has no word.
pub fn search_expression(text: &str) -> Option<String> {
    let terms: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            if cfg!(feature = "pg-store") {
                // tsquery: a quoted word as a prefix; the words are alphanumeric, so nothing can be injected.
                format!("'{word}':*")
            } else {
                format!("\"{word}\"*")
            }
        })
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(if cfg!(feature = "pg-store") { " & " } else { " " }))
    }
}

/// The sort key of a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    /// The creation time.
    Created,
    /// The time of the last change of the issue or its timeline.
    Updated,
    /// The number of comments.
    Comments,
}

/// The order and position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListIssues<'a> {
    /// What to select.
    pub filter: IssueFilter<'a>,
    /// The sort key; the id breaks ties.
    pub sort: Sort,
    /// Largest key first.
    pub descending: bool,
    /// Only rows after this `(key, id)` in the order.
    pub after: Option<(i64, IssueId)>,
    /// At most this many rows.
    pub limit: u32,
}

/// An issue of a list, with the repository it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ListedIssue {
    /// The issue.
    #[sqlx(flatten)]
    pub issue: IssueRow,
    /// The name of the repository's owner.
    pub owner_name: String,
    /// The name of the repository.
    pub repository_name: String,
}

const LIST_FROM: &str = " FROM issues i JOIN repositories r ON r.id = i.repository_id \
    JOIN users u ON u.id = r.owner_id LEFT JOIN users a ON a.id = i.author_id \
    LEFT JOIN users c ON c.id = i.closed_by_id WHERE i.kind = ";

fn push_filter(query: &mut QueryBuilder<Db>, filter: &IssueFilter<'_>, with_state: bool) {
    query.push_bind(filter.kind.to_owned());
    match filter.scope {
        Where::Repository(repo) => {
            query.push(" AND i.repository_id = ").push_bind(repo);
        }
        Where::Visible { visible, only } => {
            let unit = if filter.kind == "pull_request" {
                TeamUnit::PullRequests
            } else {
                TeamUnit::Issues
            };
            push_visibility_for(query, visible, only, unit);
            // The unit of the kind can be switched off per repository.
            query.push(if filter.kind == "pull_request" {
                " AND r.pull_requests_enabled = 1"
            } else {
                " AND r.issues_enabled = 1"
            });
        }
    }
    if let (true, Some(closed)) = (with_state, filter.closed) {
        query.push(" AND i.is_closed = ").push_bind(flag(closed));
    }
    if let Some(author) = filter.author_lower_name {
        query
            .push(" AND i.author_id = (SELECT id FROM users WHERE lower_name = ")
            .push_bind(author.to_owned())
            .push(")");
    }
    if let Some(text) = filter.text {
        match search_expression(text) {
            Some(expression) => {
                #[cfg(not(feature = "pg-store"))]
                query
                    .push(" AND i.id IN (SELECT rowid FROM issue_search WHERE issue_search MATCH ")
                    .push_bind(expression.clone())
                    .push(
                        " UNION SELECT t.issue_id FROM issue_comment_search s \
                         JOIN issue_timeline t ON t.id = s.rowid WHERE issue_comment_search MATCH ",
                    )
                    .push_bind(expression)
                    .push(")");
                // The generated `search` columns of migration 19 (pg/dialect.rs).
                #[cfg(feature = "pg-store")]
                query
                    .push(" AND i.id IN (SELECT id FROM issues WHERE search @@ to_tsquery('simple', ")
                    .push_bind(expression.clone())
                    .push(
                        ") UNION SELECT t.issue_id FROM issue_timeline t \
                         WHERE t.kind = 'comment' AND t.search @@ to_tsquery('simple', ",
                    )
                    .push_bind(expression)
                    .push("))");
            }
            // Nothing a search could look for (only punctuation): nothing matches.
            None => {
                query.push(" AND 0 = 1");
            }
        }
    }
    for label in filter.labels {
        // A label of the repository or of the organization that owns it (E10.21), by name.
        query
            .push(
                " AND (EXISTS (SELECT 1 FROM issue_labels fl JOIN labels fk ON fk.id = fl.label_id \
                 WHERE fl.issue_id = i.id AND fk.lower_name = ",
            )
            .push_bind(label.clone())
            .push(
                ") OR EXISTS (SELECT 1 FROM issue_org_labels fo JOIN org_labels fq ON fq.id = fo.org_label_id \
                 WHERE fo.issue_id = i.id AND fq.organization_id = r.owner_id AND fq.lower_name = ",
            )
            .push_bind(label.clone())
            .push("))");
    }
    if let Some(title) = filter.milestone_lower_title {
        query
            .push(
                " AND i.milestone_id IN (SELECT fm.id FROM milestones fm \
                 WHERE fm.repository_id = i.repository_id AND fm.lower_title = ",
            )
            .push_bind(title.to_owned())
            .push(")");
    }
    if filter.no_milestone {
        query.push(" AND i.milestone_id IS NULL");
    }
    if let Some(user) = filter.assignee_lower_name {
        query
            .push(
                " AND EXISTS (SELECT 1 FROM issue_assignees fa WHERE fa.issue_id = i.id AND fa.user_id = \
                 (SELECT id FROM users WHERE lower_name = ",
            )
            .push_bind(user.to_owned())
            .push("))");
    }
    if filter.no_assignee {
        query.push(" AND NOT EXISTS (SELECT 1 FROM issue_assignees fa WHERE fa.issue_id = i.id)");
    }
    if let Some(user) = filter.mentioned_lower_name {
        query
            .push(
                " AND EXISTS (SELECT 1 FROM issue_mentions fm WHERE fm.issue_id = i.id AND fm.user_id = \
                 (SELECT id FROM users WHERE lower_name = ",
            )
            .push_bind(user.to_owned())
            .push("))");
    }
    if let Some(project) = filter.project {
        query
            .push(" AND EXISTS (SELECT 1 FROM project_cards fc WHERE fc.issue_id = i.id AND fc.project_id = ")
            .push_bind(project)
            .push(")");
    }
    if filter.no_project {
        query.push(" AND NOT EXISTS (SELECT 1 FROM project_cards fc WHERE fc.issue_id = i.id)");
    }
    crate::issue_flags::push_due_filter(query, &filter.due);
    if filter.kind == "pull_request" {
        crate::pulls::push_pull_filter(query, &filter.pull);
    }
    for (column, op, bound) in [
        ("i.created_at", ">=", filter.created_from),
        ("i.created_at", "<", filter.created_until),
        ("i.updated_at", ">=", filter.updated_from),
        ("i.updated_at", "<", filter.updated_until),
    ] {
        if let Some(bound) = bound {
            query.push(format!(" AND {column} {op} ")).push_bind(bound);
        }
    }
}

/// One page of issues in the asked order, with their repositories: one query, served by the indexes of
/// `0017_issue_queries.sql`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    list: &ListIssues<'_>,
) -> Result<Vec<ListedIssue>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT ",
        issue_fields!(),
        ", u.name AS owner_name, r.name AS repository_name"
    ));
    query.push(LIST_FROM);
    push_filter(&mut query, &list.filter, true);
    let key = match list.sort {
        Sort::Created => "i.created_at",
        Sort::Updated => "i.updated_at",
        Sort::Comments => "i.comment_count",
    };
    let direction = if list.descending { "DESC" } else { "ASC" };
    if let Some((value, id)) = list.after {
        query.push(format!(
            " AND ({key}, i.id) {} (",
            if list.descending { "<" } else { ">" }
        ));
        query.push_bind(value).push(", ").push_bind(id).push(")");
    }
    query
        .push(format!(" ORDER BY {key} {direction}, i.id {direction} LIMIT "))
        .push_bind(i64::from(list.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The numbers of open and closed issues that match the filter (its `closed` is ignored): one query.
pub async fn count_by_state<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &IssueFilter<'_>,
) -> Result<(u64, u64), StoreError> {
    let mut query = QueryBuilder::<Db>::new("SELECT i.is_closed, COUNT(*)");
    query.push(LIST_FROM);
    push_filter(&mut query, filter, false);
    query.push(" GROUP BY i.is_closed");
    let rows: Vec<(Flag, i64)> = query.build_query_as().fetch_all(executor).await?;
    let mut counts = (0, 0);
    for (closed, count) in rows {
        let count = u64::try_from(count).unwrap_or(0);
        if closed.0 {
            counts.1 = count;
        } else {
            counts.0 = count;
        }
    }
    Ok(counts)
}

/// A user who took part in an issue.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ParticipantRow {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name.
    pub display_name: String,
}

/// The users who took part in an issue: its author and everyone who wrote a comment, in the order of
/// their first contribution (the author first), at most `limit`. One query; accounts that are gone have
/// no row.
pub async fn list_participants<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<ParticipantRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT u.id, u.name, u.display_name FROM users u JOIN ( \
           SELECT user_id, MIN(at) AS at, MIN(ord) AS ord FROM ( \
             SELECT author_id AS user_id, created_at AS at, 0 AS ord FROM issues \
               WHERE id = $1 AND author_id IS NOT NULL \
             UNION ALL \
             SELECT actor_id, created_at, id FROM issue_timeline \
               WHERE issue_id = $1 AND kind = 'comment' AND actor_id IS NOT NULL) \
           GROUP BY user_id) p ON p.user_id = u.id \
         ORDER BY p.at, p.ord, u.id LIMIT $2",
    )
    .bind(issue)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

// ---------------------------------------------------------------------------------------------------
// References (E10.7)

/// A new `referenced` entry for [`insert_reference`].
#[derive(Clone, Copy, Debug)]
pub struct NewReference {
    /// The issue that is referenced (whose timeline gets the entry).
    pub target: IssueId,
    /// The issue whose text mentions it.
    pub source: IssueId,
    /// The comment that mentions it; `None`: the body of `source`.
    pub comment: Option<CommentId>,
    /// Who wrote the text.
    pub actor_id: Option<UserId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Appends a `referenced` entry to the timeline of `target`. Does not touch the issue.
pub async fn insert_reference(tx: &mut WriteTx, reference: &NewReference) -> Result<TimelineId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, created_at, updated_at, ref_issue_id, \
         ref_comment_id) VALUES ($1, 'referenced', $2, '', $3, $3, $4, $5) RETURNING id",
    )
    .bind(reference.target)
    .bind(reference.actor_id)
    .bind(reference.now)
    .bind(reference.source)
    .bind(reference.comment)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The entries `(id, target issue)` that record the references of the body of `source` (`comment`
/// `None`) or of one of its comments.
pub async fn list_references_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    source: IssueId,
    comment: Option<CommentId>,
) -> Result<Vec<(TimelineId, IssueId)>, StoreError> {
    let rows = match comment {
        Some(comment) => {
            sqlx::query_as(
                "SELECT id, issue_id FROM issue_timeline WHERE kind = 'referenced' AND ref_issue_id = $1 \
                 AND ref_comment_id = $2",
            )
            .bind(source)
            .bind(comment)
            .fetch_all(executor)
            .await?
        }
        None => {
            sqlx::query_as(
                "SELECT id, issue_id FROM issue_timeline WHERE kind = 'referenced' AND ref_issue_id = $1 \
                 AND ref_comment_id IS NULL",
            )
            .bind(source)
            .fetch_all(executor)
            .await?
        }
    };
    Ok(rows)
}

/// An issue as the source of a reference shows: where it is and what it is called.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SourceRow {
    /// The issue.
    pub id: IssueId,
    /// Its repository.
    pub repository_id: RepoId,
    /// The owner of the repository.
    pub owner_name: String,
    /// The repository.
    pub repository_name: String,
    /// The number.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: String,
    /// The title.
    pub title: String,
}

/// The issues `ids` with their repositories (the sources of the references of one page).
pub async fn sources<'e>(
    executor: impl Executor<'e, Database = Db>,
    ids: &[IssueId],
) -> Result<Vec<SourceRow>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT i.id, i.repository_id, u.name AS owner_name, r.name AS repository_name, i.number, i.kind, \
         i.title FROM issues i JOIN repositories r ON r.id = i.repository_id \
         JOIN users u ON u.id = r.owner_id WHERE i.id IN (",
    );
    let mut separated = query.separated(", ");
    for id in ids {
        separated.push_bind(*id);
    }
    query.push(")");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Commit references (E10.8)

/// A new `commit_referenced` entry for [`insert_commit_reference`].
#[derive(Clone, Copy, Debug)]
pub struct NewCommitReference<'a> {
    /// The issue that is mentioned.
    pub issue: IssueId,
    /// The repository of the commit.
    pub repository: RepoId,
    /// The commit id (hex).
    pub commit: &'a str,
    /// The first line of the commit message.
    pub summary: &'a str,
    /// What the push did: `reference`, `close` or `reopen`.
    pub action: &'a str,
    /// Who pushed; `None`: a deploy key.
    pub actor_id: Option<UserId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Appends a `commit_referenced` entry. Does not touch the issue.
pub async fn insert_commit_reference(
    tx: &mut WriteTx,
    reference: &NewCommitReference<'_>,
) -> Result<TimelineId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, old_value, new_value, created_at, \
         updated_at, ref_repo_id) VALUES ($1, 'commit_referenced', $2, $3, $4, $5, $6, $6, $7) RETURNING id",
    )
    .bind(reference.issue)
    .bind(reference.actor_id)
    .bind(reference.commit)
    .bind(reference.summary)
    .bind(reference.action)
    .bind(reference.now)
    .bind(reference.repository)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The entry `(id, action)` that records `commit` of `repository` on `issue`, if there is one.
pub async fn get_commit_reference<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    repository: RepoId,
    commit: &str,
) -> Result<Option<(TimelineId, String)>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, COALESCE(new_value, 'reference') FROM issue_timeline WHERE kind = 'commit_referenced' \
         AND issue_id = $1 AND ref_repo_id = $2 AND body = $3",
    )
    .bind(issue)
    .bind(repository)
    .bind(commit)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Records what the push did on an existing `commit_referenced` entry.
pub async fn set_commit_reference_action(
    tx: &mut WriteTx,
    entry: TimelineId,
    action: &str,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE issue_timeline SET new_value = $2 WHERE id = $1 AND kind = 'commit_referenced'")
        .bind(entry)
        .bind(action)
        .execute(tx)
        .await?;
    Ok(())
}

/// The issue a comment (a timeline entry of kind `comment`) belongs to.
pub async fn issue_of_comment<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: CommentId,
) -> Result<Option<IssueId>, StoreError> {
    let row: Option<(IssueId,)> =
        sqlx::query_as("SELECT issue_id FROM issue_timeline WHERE id = $1 AND kind = 'comment'")
            .bind(id)
            .fetch_optional(executor)
            .await?;
    Ok(row.map(|(issue,)| issue))
}
