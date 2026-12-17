//! The `activities` table (migration `0125_activity.sql`): what people did, for the activity feeds, the
//! contribution heatmap and the activity of a repository over a period.
//!
//! Rows are written in the transaction of the command that caused them (`cove_core::activity`). Who may
//! read which rows is decided in `cove-core` (the repositories a viewer may see, passed in as
//! [`Visible`]) and applied here in SQL; a user who keeps their activity private is hidden from everyone
//! but themself and administrators.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::repos::{Visible, push_visibility};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// An action to record.
#[derive(Clone, Copy, Debug)]
pub struct NewActivity<'a> {
    /// The repository.
    pub repository: RepoId,
    /// Who did it.
    pub actor: UserId,
    /// The kind when the thread is an issue (or there is no thread).
    pub kind: &'a str,
    /// The kind when the thread is a pull request.
    pub pull_kind: &'a str,
    /// The issue or pull request, with its number.
    pub thread: Option<(crate::ids::IssueId, i64)>,
    /// The reference of a push, empty otherwise.
    pub ref_name: &'a str,
    /// The time of the command.
    pub now: Timestamp,
}

/// Records an action. An action in a repository that is gone records nothing.
pub async fn insert(tx: &mut WriteTx, entry: &NewActivity<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO activities (repository_id, actor_user_id, kind, thread_number, ref_name, created_at) \
         SELECT r.id, $2, CASE WHEN (SELECT i.kind FROM issues i WHERE i.id = $3) = 'pull_request' \
         THEN $5 ELSE $4 END, $6, $7, $8 FROM repositories r WHERE r.id = $1",
    )
    .bind(entry.repository)
    .bind(entry.actor)
    .bind(entry.thread.map(|(issue, _)| issue))
    .bind(entry.kind)
    .bind(entry.pull_kind)
    .bind(entry.thread.map(|(_, number)| number))
    .bind(entry.ref_name)
    .bind(entry.now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Whose actions a read lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// What one user did.
    Actor(UserId),
    /// What happened in the repositories of one owner (a user or an organization).
    Owner(UserId),
    /// What happened in one repository.
    Repository(RepoId),
    /// What happened in the repositories of a team (its list, or all of its organization's).
    Team(crate::ids::TeamId),
    /// The dashboard of a user: their own actions, what happened in their repositories and in those they
    /// watch, and what the users they follow did.
    Dashboard(UserId),
}

/// An action as stored, with the names around it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ActivityRow {
    /// The position; the cursor.
    pub id: i64,
    /// The repository.
    pub repository_id: RepoId,
    /// The owner's name.
    pub owner_name: String,
    /// The repository's name at read time.
    pub repository_name: String,
    /// Who did it.
    pub actor_user_id: UserId,
    /// The actor's name.
    pub actor_name: String,
    /// The actor's display name.
    pub actor_display_name: String,
    /// The kind.
    pub kind: String,
    /// The number of the issue or pull request.
    pub thread_number: Option<i64>,
    /// Its title now.
    pub thread_title: Option<String>,
    /// The reference of a push.
    pub ref_name: String,
    /// When it happened.
    pub created_at: Timestamp,
}

/// What a read asks for.
#[derive(Clone, Copy, Debug)]
pub struct Read<'a> {
    /// The repositories the reader may see.
    pub visible: Visible,
    /// A token's restriction.
    pub only: Option<&'a [RepoId]>,
    /// The reader, who sees their own private activity.
    pub viewer: Option<UserId>,
    /// Whose actions.
    pub scope: Scope,
    /// Only actions at or after this time.
    pub since: Option<Timestamp>,
    /// Only actions before this time.
    pub until: Option<Timestamp>,
    /// Only actions with an `id` below this (the cursor).
    pub before: Option<i64>,
    /// Only these kinds; empty: all.
    pub kinds: &'a [&'a str],
    /// At most this many rows.
    pub limit: u32,
}

/// The kinds that belong to the issues, pull requests and releases units, which can be switched off.
const ISSUE_KINDS: &str = "'issue_opened', 'issue_closed', 'issue_reopened', 'issue_commented'";
const PULL_KINDS: &str =
    "'pull_opened', 'pull_closed', 'pull_reopened', 'pull_merged', 'pull_commented', 'pull_reviewed'";

/// The conditions every read shares: visibility, units, private activity and the scope.
fn push_filter(query: &mut QueryBuilder<Sqlite>, read: &Read<'_>) {
    push_visibility(query, read.visible, read.only);
    query.push(format_args!(
        " AND (a.kind NOT IN ({ISSUE_KINDS}) OR r.issues_enabled = 1) \
         AND (a.kind NOT IN ({PULL_KINDS}) OR r.pull_requests_enabled = 1) \
         AND (a.kind != 'release_published' OR r.releases_enabled = 1)"
    ));
    if read.visible != Visible::All {
        query.push(
            " AND (NOT EXISTS (SELECT 1 FROM user_activity_settings s \
             WHERE s.user_id = a.actor_user_id AND s.private = 1)",
        );
        if let Some(viewer) = read.viewer {
            query.push(" OR a.actor_user_id = ").push_bind(viewer);
        }
        query.push(")");
    }
    match read.scope {
        Scope::Actor(user) => {
            query.push(" AND a.actor_user_id = ").push_bind(user);
        }
        Scope::Owner(owner) => {
            query.push(" AND r.owner_id = ").push_bind(owner);
        }
        Scope::Repository(repository) => {
            query.push(" AND a.repository_id = ").push_bind(repository);
        }
        Scope::Team(team) => {
            query
                .push(
                    " AND (EXISTS (SELECT 1 FROM team_repositories tr WHERE tr.repository_id = a.repository_id \
                     AND tr.team_id = ",
                )
                .push_bind(team)
                .push(
                    ") OR EXISTS (SELECT 1 FROM teams t WHERE t.includes_all_repositories = 1 \
                     AND t.organization_id = r.owner_id AND t.id = ",
                )
                .push_bind(team)
                .push("))");
        }
        Scope::Dashboard(user) => {
            query
                .push(" AND (a.actor_user_id = ")
                .push_bind(user)
                .push(" OR r.owner_id = ")
                .push_bind(user)
                .push(
                    " OR EXISTS (SELECT 1 FROM repository_watches w WHERE w.repository_id = a.repository_id \
                     AND w.user_id = ",
                )
                .push_bind(user)
                .push(" AND w.level = 'all')")
                .push(" OR EXISTS (SELECT 1 FROM user_follows f WHERE f.follower_id = ")
                .push_bind(user)
                .push(" AND f.followed_id = a.actor_user_id))");
        }
    }
    if let Some(since) = read.since {
        query.push(" AND a.created_at >= ").push_bind(since);
    }
    if let Some(until) = read.until {
        query.push(" AND a.created_at < ").push_bind(until);
    }
    if !read.kinds.is_empty() {
        query.push(" AND a.kind IN (");
        let mut list = query.separated(", ");
        for kind in read.kinds {
            list.push_bind((*kind).to_owned());
        }
        query.push(")");
    }
}

const FROM: &str = " FROM activities a JOIN repositories r ON r.id = a.repository_id \
     JOIN users u ON u.id = r.owner_id JOIN users x ON x.id = a.actor_user_id";

/// Actions, newest first.
pub async fn read<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    read: &Read<'_>,
) -> Result<Vec<ActivityRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT a.id, a.repository_id, u.name AS owner_name, r.name AS repository_name, a.actor_user_id, \
         x.name AS actor_name, x.display_name AS actor_display_name, a.kind, a.thread_number, \
         (SELECT i.title FROM issues i WHERE i.repository_id = a.repository_id AND i.number = a.thread_number) \
         AS thread_title, a.ref_name, a.created_at",
    );
    query.push(FROM).push(" WHERE 1 = 1");
    push_filter(&mut query, read);
    if let Some(before) = read.before {
        query.push(" AND a.id < ").push_bind(before);
    }
    query
        .push(" ORDER BY a.id DESC LIMIT ")
        .push_bind(i64::from(read.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// A day of the heatmap: the start of the day (Unix seconds, UTC) and how many actions it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct DayRow {
    /// The start of the day, in Unix seconds.
    pub day: i64,
    /// The actions of that day.
    pub contributions: i64,
}

/// The days with actions since `read.since`, oldest first.
pub async fn heatmap<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    read: &Read<'_>,
) -> Result<Vec<DayRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT (a.created_at / 86400000) * 86400 AS day, COUNT(*) AS contributions",
    );
    query.push(FROM).push(" WHERE 1 = 1");
    push_filter(&mut query, read);
    query.push(" GROUP BY day ORDER BY day");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// How many actions of one kind.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct KindCount {
    /// The kind.
    pub kind: String,
    /// How many.
    pub count: i64,
}

/// The actions of the read grouped by kind.
pub async fn count_by_kind<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    read: &Read<'_>,
) -> Result<Vec<KindCount>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new("SELECT a.kind AS kind, COUNT(*) AS count");
    query.push(FROM).push(" WHERE 1 = 1");
    push_filter(&mut query, read);
    query.push(" GROUP BY a.kind ORDER BY a.kind");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// A user and how many actions they did.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ActorCount {
    /// The user.
    pub user_id: UserId,
    /// Their name.
    pub name: String,
    /// How many actions.
    pub count: i64,
}

/// The users with the most actions of the read, most active first.
pub async fn top_actors<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    read: &Read<'_>,
) -> Result<Vec<ActorCount>, StoreError> {
    let mut query =
        QueryBuilder::<Sqlite>::new("SELECT a.actor_user_id AS user_id, x.name AS name, COUNT(*) AS count");
    query.push(FROM).push(" WHERE 1 = 1");
    push_filter(&mut query, read);
    query
        .push(" GROUP BY a.actor_user_id, x.name ORDER BY count DESC, x.name LIMIT ")
        .push_bind(i64::from(read.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Whether a user keeps their activity private.
pub async fn is_private<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE((SELECT private FROM user_activity_settings WHERE user_id = $1), 0)",
    )
    .bind(user)
    .fetch_one(executor)
    .await?)
}

/// Sets whether a user keeps their activity private.
pub async fn set_private(
    tx: &mut WriteTx,
    user: UserId,
    private: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO user_activity_settings (user_id, private, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id) DO UPDATE SET private = excluded.private, updated_at = excluded.updated_at",
    )
    .bind(user)
    .bind(private)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes actions older than `before`; returns how many.
pub async fn purge(tx: &mut WriteTx, before: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM activities WHERE created_at < $1")
        .bind(before)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}
