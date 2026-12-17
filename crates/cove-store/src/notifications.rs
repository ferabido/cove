//! The notification inbox (migration `0050_notifications.sql`) and the thread an event is about.
//!
//! Rules (who is notified, who may read what) live in `cove_core::notifications`; this module stores and
//! finds rows. Everything that lists is keyset-paginated and bounded. Watching and subscriptions are in
//! `crate::watching`.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::grants::TeamUnit;
use crate::ids::{CommentId, IssueId, NotificationId, RepoId, UserId};
use crate::repos::{Visible, push_visibility_for};
use crate::store::WriteTx;
use crate::time::Timestamp;

// ---------------------------------------------------------------------------------------------------
// The thread an event is about

/// What the notification fan-out needs to know about an issue.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ThreadRow {
    /// The issue.
    pub id: IssueId,
    /// Its repository.
    pub repository_id: RepoId,
    /// Its number.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: String,
}

/// The thread of an issue id; `None` when it is gone.
pub async fn thread<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Option<ThreadRow>, StoreError> {
    let row = sqlx::query_as("SELECT id, repository_id, number, kind FROM issues WHERE id = $1")
        .bind(issue)
        .fetch_optional(executor)
        .await?;
    Ok(row)
}

// ---------------------------------------------------------------------------------------------------
// The inbox

/// A notification to make or update.
#[derive(Clone, Debug)]
pub struct Notify<'a> {
    /// Who is notified.
    pub user: UserId,
    /// The repository of the thread.
    pub repository: RepoId,
    /// The thread.
    pub issue: IssueId,
    /// The kind of the event (`issue.comment_created`).
    pub kind: &'a str,
    /// `mentioned`, `assigned`, `subscribed` or `watching`.
    pub reason: &'a str,
    /// Who caused it.
    pub actor: Option<UserId>,
    /// The comment, if the event is one.
    pub comment: Option<CommentId>,
    /// The time of the event.
    pub at: Timestamp,
}

/// Makes the entry of `user` for the thread, or updates it: latest kind, reason, actor and comment, unread
/// again. An event older than the entry changes nothing, and neither does the same event again (same
/// time, kind, actor and comment), so a delivery that is repeated is harmless. Returns whether the entry
/// changed.
pub async fn upsert(tx: &mut WriteTx, n: &Notify<'_>) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO notifications (user_id, repository_id, issue_id, unread, pinned, kind, reason, actor_id, \
         comment_id, created_at, updated_at) VALUES ($1, $2, $3, 1, 0, $4, $5, $6, $7, $8, $8) \
         ON CONFLICT (user_id, issue_id) DO UPDATE SET unread = 1, kind = excluded.kind, \
         reason = excluded.reason, actor_id = excluded.actor_id, comment_id = excluded.comment_id, \
         updated_at = excluded.updated_at \
         WHERE excluded.updated_at > notifications.updated_at \
         OR (excluded.updated_at = notifications.updated_at AND (excluded.kind <> notifications.kind \
         OR COALESCE(excluded.actor_id, 0) <> COALESCE(notifications.actor_id, 0) \
         OR COALESCE(excluded.comment_id, 0) <> COALESCE(notifications.comment_id, 0)))",
    )
    .bind(n.user)
    .bind(n.repository)
    .bind(n.issue)
    .bind(n.kind)
    .bind(n.reason)
    .bind(n.actor)
    .bind(n.comment)
    .bind(n.at)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// An inbox entry with what the list shows of its thread.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct EntryRow {
    /// The entry.
    pub id: NotificationId,
    /// The repository.
    pub repository_id: RepoId,
    /// The repository owner's name.
    pub owner_name: String,
    /// The repository's name.
    pub repository_name: String,
    /// The issue.
    pub issue_id: IssueId,
    /// Its number.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub issue_kind: String,
    /// The title (user content).
    pub title: String,
    /// The issue is closed.
    #[sqlx(try_from = "Flag")]
    pub is_closed: bool,
    /// Not read yet.
    #[sqlx(try_from = "Flag")]
    pub unread: bool,
    /// Pinned by the user.
    #[sqlx(try_from = "Flag")]
    pub pinned: bool,
    /// The kind of the latest event.
    pub kind: String,
    /// Why the user got it.
    pub reason: String,
    /// Who caused the latest event.
    pub actor_id: Option<UserId>,
    /// The actor's name.
    pub actor_name: Option<String>,
    /// The comment of the latest event.
    pub comment_id: Option<CommentId>,
    /// First made.
    pub created_at: Timestamp,
    /// Latest event.
    pub updated_at: Timestamp,
}

/// What an inbox list shows.
#[derive(Clone, Copy, Debug)]
pub struct InboxFilter<'a> {
    /// The owner of the inbox.
    pub user: UserId,
    /// The repositories the viewer may see.
    pub visible: Visible,
    /// A token's restriction.
    pub only: Option<&'a [RepoId]>,
    /// `Some(true)`: unread only; `Some(false)`: read only.
    pub unread: Option<bool>,
    /// Pinned ones only.
    pub pinned: bool,
    /// One repository.
    pub repository: Option<RepoId>,
    /// The kind of the latest event.
    pub kind: Option<&'a str>,
    /// After this `(updated_at, id)`.
    pub after: Option<(Timestamp, NotificationId)>,
    /// At most this many rows.
    pub limit: u32,
}

/// The inbox, newest first, without the entries of repositories the viewer may not see (any more).
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &InboxFilter<'_>,
) -> Result<Vec<EntryRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(
        "SELECT n.id, n.repository_id, u.name AS owner_name, r.name AS repository_name, n.issue_id, \
         i.number, i.kind AS issue_kind, i.title, i.is_closed, n.unread, n.pinned, n.kind, n.reason, \
         n.actor_id, a.name AS actor_name, n.comment_id, n.created_at, n.updated_at \
         FROM notifications n JOIN issues i ON i.id = n.issue_id JOIN repositories r ON r.id = n.repository_id \
         JOIN users u ON u.id = r.owner_id LEFT JOIN users a ON a.id = n.actor_id WHERE n.user_id = ",
    );
    query.push_bind(filter.user);
    // The viewer's sight of the repository, as it is now; the units are the issues' (a team with
    // pull-request access only is not asked here).
    push_visibility_for(&mut query, filter.visible, filter.only, TeamUnit::Issues);
    query.push(
        " AND ((i.kind = 'issue' AND r.issues_enabled = 1) OR (i.kind = 'pull_request' AND r.pull_requests_enabled = 1))",
    );
    match filter.unread {
        Some(true) => {
            query.push(" AND n.unread = 1");
        }
        Some(false) => {
            query.push(" AND n.unread = 0");
        }
        None => {}
    }
    if filter.pinned {
        query.push(" AND n.pinned = 1");
    }
    if let Some(repository) = filter.repository {
        query.push(" AND n.repository_id = ").push_bind(repository);
    }
    if let Some(kind) = filter.kind {
        query.push(" AND n.kind = ").push_bind(kind.to_owned());
    }
    if let Some((at, id)) = filter.after {
        query
            .push(" AND (n.updated_at, n.id) < (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY n.updated_at DESC, n.id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The unread and pinned counters of a user: two numbers from the partial indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Counts {
    /// Unread entries.
    pub unread: i64,
    /// Pinned entries (read or not).
    pub pinned: i64,
}

/// The counters of a user's inbox, in one query.
pub async fn counts<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<Counts, StoreError> {
    let counts = sqlx::query_as(
        "SELECT (SELECT count(*) FROM notifications WHERE user_id = $1 AND unread = 1) AS unread, \
         (SELECT count(*) FROM notifications WHERE user_id = $1 AND pinned = 1) AS pinned",
    )
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(counts)
}

/// The unread count of one repository of a user's inbox.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepositoryCount {
    /// The repository.
    pub repository_id: RepoId,
    /// The owner's name.
    pub owner_name: String,
    /// The repository's name.
    pub name: String,
    /// Unread entries.
    pub unread: i64,
}

/// The repositories with the most unread entries of a user (at most `limit`), most first.
pub async fn unread_by_repository<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    limit: u32,
) -> Result<Vec<RepositoryCount>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT c.repository_id, u.name AS owner_name, r.name, c.unread FROM \
         (SELECT repository_id, count(*) AS unread FROM notifications WHERE user_id = $1 AND unread = 1 \
          GROUP BY repository_id ORDER BY count(*) DESC, repository_id LIMIT $2) c \
         JOIN repositories r ON r.id = c.repository_id JOIN users u ON u.id = r.owner_id \
         ORDER BY c.unread DESC, c.repository_id",
    )
    .bind(user)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// What marking as read selects: always the user's own entries.
#[derive(Clone, Debug)]
pub enum ReadSelection<'a> {
    /// These entries.
    Ids(&'a [NotificationId]),
    /// Those of one repository.
    Repository(RepoId),
    /// All updated at or before this time.
    Before(Timestamp),
    /// The entry of one thread.
    Issue(IssueId),
}

/// Marks the unread entries a selection names as read; returns how many changed.
pub async fn mark_read(
    tx: &mut WriteTx,
    user: UserId,
    selection: &ReadSelection<'_>,
) -> Result<u64, StoreError> {
    let mut query = QueryBuilder::<Db>::new("UPDATE notifications SET unread = 0 WHERE user_id = ");
    query.push_bind(user).push(" AND unread = 1");
    match selection {
        ReadSelection::Ids(ids) => {
            if ids.is_empty() {
                return Ok(0);
            }
            query.push(" AND id IN (");
            let mut list = query.separated(", ");
            for id in *ids {
                list.push_bind(*id);
            }
            query.push(")");
        }
        ReadSelection::Repository(repo) => {
            query.push(" AND repository_id = ").push_bind(*repo);
        }
        ReadSelection::Before(at) => {
            query.push(" AND updated_at <= ").push_bind(*at);
        }
        ReadSelection::Issue(issue) => {
            query.push(" AND issue_id = ").push_bind(*issue);
        }
    }
    let done = query.build().execute(tx).await?;
    Ok(done.rows_affected())
}

/// Pins or unpins an entry of a user; `false` when the user has no such entry.
pub async fn set_pinned(
    tx: &mut WriteTx,
    user: UserId,
    id: NotificationId,
    pinned: bool,
) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE notifications SET pinned = $3 WHERE user_id = $1 AND id = $2")
        .bind(user)
        .bind(id)
        .bind(flag(pinned))
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether the user has an unread entry for the thread.
pub async fn has_unread_for_issue<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    issue: IssueId,
) -> Result<bool, StoreError> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM notifications WHERE user_id = $1 AND issue_id = $2 AND unread = 1")
            .bind(user)
            .bind(issue)
            .fetch_optional(executor)
            .await?;
    Ok(found.is_some())
}
