//! The `event_feed` table (migration `0083_event_feed.sql`): the durable log of repository events.
//!
//! Rows are written in the transaction of the command that caused the event (`cove_core::feed`), so the
//! feed holds exactly what committed, in commit order. Who may read which rows is decided by the listing
//! filter (the SQL twin of the repository access rules); the shape of `data` is `cove_core::events`.

use crate::db::Db;
use crate::flag::Flag;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId, UserId};
use crate::repos::{Visible, push_visibility};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A feed entry as stored, with the names of the repository and the actor.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct FeedRow {
    /// The cursor value.
    pub seq: i64,
    /// The repository.
    pub repository_id: RepoId,
    /// The owner's name.
    pub owner_name: String,
    /// The repository's name at read time.
    pub repository_name: String,
    /// The kind of the event.
    pub kind: String,
    /// `issue` or `pull_request` for an event about a thread.
    pub thread_kind: Option<String>,
    /// The thread's number.
    pub thread_number: Option<i64>,
    /// `anonymous`, `system`, `user`, `token` or `deploy_key`.
    pub actor_kind: String,
    /// The user behind the actor.
    pub actor_user_id: Option<UserId>,
    /// The user's name.
    pub actor_name: Option<String>,
    /// The event as JSON.
    pub data: String,
    /// When it happened.
    pub created_at: Timestamp,
}

/// An entry to write.
#[derive(Clone, Copy, Debug)]
pub struct NewEntry<'a> {
    /// The repository.
    pub repository: RepoId,
    /// The kind.
    pub kind: &'a str,
    /// The issue or pull request the event is about, with its number; the kind (`issue` or
    /// `pull_request`) is read from the issue.
    pub thread: Option<(IssueId, i64)>,
    /// The actor kind.
    pub actor_kind: &'a str,
    /// The user behind the actor.
    pub actor_user: Option<UserId>,
    /// The event as JSON.
    pub data: &'a str,
    /// The time of the command.
    pub now: Timestamp,
}

/// Appends an entry; returns its `seq` and whether an active webhook could apply to the repository (the
/// same statement answers it, so a commit pays one query per event), or `None` when the repository is gone
/// already (an event about a deleted repository is not kept).
pub async fn insert(tx: &mut WriteTx, entry: &NewEntry<'_>) -> Result<Option<(i64, bool)>, StoreError> {
    let row: Option<(i64, Flag)> = sqlx::query_as(
        "INSERT INTO event_feed (repository_id, kind, thread_kind, thread_number, actor_kind, actor_user_id, \
         data, created_at) SELECT r.id, $2, (SELECT i.kind FROM issues i WHERE i.id = $3), $4, $5, $6, $7, $8 \
         FROM repositories r WHERE r.id = $1 RETURNING seq, \
         EXISTS (SELECT 1 FROM webhooks w WHERE w.active = 1 AND (w.scope = 'system' \
         OR (w.scope = 'repository' AND w.repository_id = $1) \
         OR (w.scope = 'owner' AND w.owner_id = (SELECT owner_id FROM repositories WHERE id = $1))))",
    )
    .bind(entry.repository)
    .bind(entry.kind)
    .bind(entry.thread.map(|(issue, _)| issue))
    .bind(entry.thread.map(|(_, number)| number))
    .bind(entry.actor_kind)
    .bind(entry.actor_user)
    .bind(entry.data)
    .bind(entry.now)
    .fetch_optional(tx)
    .await?;
    Ok(row.map(|(seq, hooks)| (seq, hooks.0)))
}

/// One entry by its `seq`, without a visibility check (the webhook dispatch).
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    seq: i64,
) -> Result<Option<FeedRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(SELECT);
    query.push(" WHERE f.seq = ").push_bind(seq);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// What a read of the feed asks for.
#[derive(Clone, Copy, Debug)]
pub struct Read<'a> {
    /// The repositories the reader may see.
    pub visible: Visible,
    /// A token's restriction.
    pub only: Option<&'a [RepoId]>,
    /// Only entries after this `seq` (exclusive); 0 for the start.
    pub after: i64,
    /// Only this repository.
    pub repository: Option<RepoId>,
    /// Only this thread of the repository (`kind`, number).
    pub thread: Option<(&'a str, i64)>,
    /// Only these kinds; empty: all.
    pub kinds: &'a [String],
    /// At most this many entries.
    pub limit: u32,
}

const SELECT: &str = "SELECT f.seq, f.repository_id, u.name AS owner_name, r.name AS repository_name, f.kind, \
     f.thread_kind, f.thread_number, f.actor_kind, f.actor_user_id, a.name AS actor_name, f.data, f.created_at \
     FROM event_feed f JOIN repositories r ON r.id = f.repository_id JOIN users u ON u.id = r.owner_id \
     LEFT JOIN users a ON a.id = f.actor_user_id";

/// Entries after a position, oldest first, of the repositories the reader may see (and only of units that
/// are switched on). The issue and pull request events of a repository whose unit is off are hidden.
pub async fn read<'e>(
    executor: impl Executor<'e, Database = Db>,
    read: &Read<'_>,
) -> Result<Vec<FeedRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(SELECT);
    query.push(" WHERE f.seq > ").push_bind(read.after);
    push_visibility(&mut query, read.visible, read.only);
    query.push(
        " AND (f.thread_kind IS NULL OR (f.thread_kind = 'issue' AND r.issues_enabled = 1) \
         OR (f.thread_kind = 'pull_request' AND r.pull_requests_enabled = 1))",
    );
    // The releases of a repository whose releases unit is off are not part of its feed (E12.7).
    query.push(" AND (f.kind NOT LIKE 'release.%' OR r.releases_enabled = 1)");
    if let Some(repository) = read.repository {
        query.push(" AND f.repository_id = ").push_bind(repository);
    }
    if let Some((kind, number)) = read.thread {
        query
            .push(" AND f.thread_kind = ")
            .push_bind(kind.to_owned())
            .push(" AND f.thread_number = ")
            .push_bind(number);
    }
    if !read.kinds.is_empty() {
        query.push(" AND f.kind IN (");
        let mut list = query.separated(", ");
        for kind in read.kinds {
            list.push_bind(kind.clone());
        }
        query.push(")");
    }
    query
        .push(" ORDER BY f.seq LIMIT ")
        .push_bind(i64::from(read.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The highest `seq` of the feed (0 when it is empty): where "from now on" starts.
pub async fn last_seq<'e>(executor: impl Executor<'e, Database = Db>) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM event_feed")
        .fetch_one(executor)
        .await?)
}

/// Deletes entries older than `before`; returns how many.
pub async fn purge(tx: &mut WriteTx, before: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM event_feed WHERE created_at < $1")
        .bind(before)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}
