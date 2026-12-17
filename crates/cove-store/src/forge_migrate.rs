//! Migrations from other forges (migration `0155_forge_migrations.sql`, E18.5): the job rows, the map of what
//! was copied, the user mapping, and the writes of imported content that keep the source's numbers and times.
//!
//! The rules (what is copied, how users are mapped, what a second run does) live in `cove_core::migrate`.
//! Tokens arrive and leave sealed: the store never sees a plain token.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{ForgeMigrationId, IssueId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

macro_rules! columns {
    () => {
        "id, owner_id, service, base_url, source_path, repository_id, target_owner_id, \
         target_name, token, options, state, step, cursor, progress, error, cancel_requested, created_at, \
         updated_at, finished_at"
    };
}

/// A migration as stored.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MigrationRow {
    /// The id.
    pub id: ForgeMigrationId,
    /// Who started it.
    pub owner_id: UserId,
    /// The kind of source.
    pub service: String,
    /// The API base of the source.
    pub base_url: String,
    /// The project at the source.
    pub source_path: String,
    /// The repository made here.
    pub repository_id: Option<RepoId>,
    /// Who owns the new repository.
    pub target_owner_id: UserId,
    /// The name of the new repository.
    pub target_name: String,
    /// The sealed token; empty: none.
    pub token: String,
    /// The options (JSON).
    pub options: String,
    /// `queued`, `running`, `done`, `failed`, `cancelled`.
    pub state: String,
    /// The step in progress or next.
    pub step: String,
    /// Where inside the step to continue (a page number).
    pub cursor: i64,
    /// The counts (JSON).
    pub progress: String,
    /// The reason of a failure.
    pub error: String,
    /// A cancellation was asked for.
    #[sqlx(try_from = "Flag")]
    pub cancel_requested: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
}

impl std::fmt::Debug for MigrationRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationRow")
            .field("id", &self.id)
            .field("service", &self.service)
            .field("source_path", &self.source_path)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// A migration to insert (state `queued`, step `git`).
#[derive(Clone, Copy)]
pub struct NewMigration<'a> {
    /// Who starts it.
    pub owner_id: UserId,
    /// The kind of source.
    pub service: &'a str,
    /// The API base.
    pub base_url: &'a str,
    /// The project at the source.
    pub source_path: &'a str,
    /// An existing repository to copy into; `None`: the git step makes one.
    pub repository_id: Option<RepoId>,
    /// Who owns the new repository.
    pub target_owner_id: UserId,
    /// Its name.
    pub target_name: &'a str,
    /// The sealed token.
    pub token: &'a str,
    /// The options (JSON).
    pub options: &'a str,
    /// The first step.
    pub step: &'a str,
    /// Now.
    pub now: Timestamp,
}

/// Inserts a migration.
pub async fn insert(tx: &mut WriteTx, new: &NewMigration<'_>) -> Result<ForgeMigrationId, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO forge_migrations (owner_id, service, base_url, source_path, repository_id, \
         target_owner_id, target_name, token, options, state, step, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'queued', $10, $11, $11) RETURNING id",
    )
    .bind(new.owner_id)
    .bind(new.service)
    .bind(new.base_url)
    .bind(new.source_path)
    .bind(new.repository_id)
    .bind(new.target_owner_id)
    .bind(new.target_name)
    .bind(new.token)
    .bind(new.options)
    .bind(new.step)
    .bind(new.now)
    .fetch_one(tx)
    .await?)
}

/// The migration `id`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ForgeMigrationId,
) -> Result<Option<MigrationRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM forge_migrations WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// Migrations by id, newest first, after the cursor `before` (an id), of `owner` or of everybody.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    owner: Option<UserId>,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<MigrationRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM forge_migrations WHERE ($1 IS NULL OR owner_id = $1) \
         AND ($2 IS NULL OR id < $2) ORDER BY id DESC LIMIT $3"
    ))
    .bind(owner)
    .bind(before)
    .bind(limit)
    .fetch_all(executor)
    .await?)
}

/// What [`save`] writes.
#[derive(Clone, Copy)]
pub struct Save<'a> {
    /// The state.
    pub state: &'a str,
    /// The step.
    pub step: &'a str,
    /// The position in the step.
    pub cursor: i64,
    /// The counts (JSON).
    pub progress: &'a str,
    /// The error text.
    pub error: &'a str,
    /// Now.
    pub now: Timestamp,
}

/// Writes the state, position, counts and error. A state that ends the migration sets `finished_at`.
pub async fn save(tx: &mut WriteTx, id: ForgeMigrationId, save: &Save<'_>) -> Result<(), StoreError> {
    let ended = matches!(save.state, "done" | "cancelled");
    sqlx::query(
        "UPDATE forge_migrations SET state = $2, step = $3, cursor = $4, progress = $5, error = $6, \
         updated_at = $7, finished_at = CASE WHEN $8 THEN $7 ELSE NULL END WHERE id = $1",
    )
    .bind(id)
    .bind(save.state)
    .bind(save.step)
    .bind(save.cursor)
    .bind(save.progress)
    .bind(save.error)
    .bind(save.now)
    .bind(ended)
    .execute(tx)
    .await?;
    Ok(())
}

/// Sets the repository the migration copies into.
pub async fn set_repository(
    tx: &mut WriteTx,
    id: ForgeMigrationId,
    repository: RepoId,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE forge_migrations SET repository_id = $2 WHERE id = $1")
        .bind(id)
        .bind(repository)
        .execute(tx)
        .await?;
    Ok(())
}

/// Asks the running job to stop at its next page (`true`), or cancels a migration that is not running.
pub async fn request_cancel(
    tx: &mut WriteTx,
    id: ForgeMigrationId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE forge_migrations SET cancel_requested = 1, updated_at = $2, \
         state = CASE WHEN state = 'running' THEN state ELSE 'cancelled' END, \
         finished_at = CASE WHEN state = 'running' THEN finished_at ELSE $2 END WHERE id = $1 \
         AND state IN ('queued', 'running', 'failed')",
    )
    .bind(id)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Clears the cancellation flag and queues the migration again.
pub async fn requeue(tx: &mut WriteTx, id: ForgeMigrationId, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE forge_migrations SET state = 'queued', cancel_requested = 0, error = '', updated_at = $2, \
         finished_at = NULL WHERE id = $1",
    )
    .bind(id)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Whether a cancellation was asked for.
pub async fn cancel_requested<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ForgeMigrationId,
) -> Result<bool, StoreError> {
    let flag: Option<Flag> =
        sqlx::query_scalar("SELECT cancel_requested FROM forge_migrations WHERE id = $1")
            .bind(id)
            .fetch_optional(executor)
            .await?;
    Ok(flag.is_none_or(|flag| flag.0))
}

/// The local id a source item was copied to.
pub async fn item<'e>(
    executor: impl Executor<'e, Database = Db>,
    migration: ForgeMigrationId,
    kind: &str,
    source_id: &str,
) -> Result<Option<i64>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT local_id FROM forge_migration_items WHERE migration_id = $1 AND kind = $2 AND source_id = $3",
    )
    .bind(migration)
    .bind(kind)
    .bind(source_id)
    .fetch_optional(executor)
    .await?)
}

/// Records that a source item became the local row `local_id`.
pub async fn put_item(
    tx: &mut WriteTx,
    migration: ForgeMigrationId,
    kind: &str,
    source_id: &str,
    local_id: i64,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO forge_migration_items (migration_id, kind, source_id, local_id) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (migration_id, kind, source_id) DO UPDATE SET local_id = excluded.local_id",
    )
    .bind(migration)
    .bind(kind)
    .bind(source_id)
    .bind(local_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// The user a source user was mapped to, and whether that is a placeholder.
pub async fn mapped_user<'e>(
    executor: impl Executor<'e, Database = Db>,
    migration: ForgeMigrationId,
    source_key: &str,
) -> Result<Option<(UserId, bool)>, StoreError> {
    let row: Option<(UserId, Flag)> = sqlx::query_as(
        "SELECT user_id, placeholder FROM forge_migration_users WHERE migration_id = $1 AND source_key = $2",
    )
    .bind(migration)
    .bind(source_key)
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|(user, placeholder)| (user, placeholder.0)))
}

/// Records the user a source user became.
pub async fn put_mapped_user(
    tx: &mut WriteTx,
    migration: ForgeMigrationId,
    source_key: &str,
    user: UserId,
    placeholder: bool,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO forge_migration_users (migration_id, source_key, user_id, placeholder) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (migration_id, source_key) DO NOTHING",
    )
    .bind(migration)
    .bind(source_key)
    .bind(user)
    .bind(flag(placeholder))
    .execute(tx)
    .await?;
    Ok(())
}

/// The number of placeholder users of a migration.
pub async fn placeholder_count<'e>(
    executor: impl Executor<'e, Database = Db>,
    migration: ForgeMigrationId,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM forge_migration_users WHERE migration_id = $1 AND placeholder = 1",
    )
    .bind(migration)
    .fetch_one(executor)
    .await?)
}

/// The active user whose verified e-mail address is `lower_email`.
pub async fn user_by_verified_email<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_email: &str,
) -> Result<Option<UserId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT u.id FROM user_emails e JOIN users u ON u.id = e.user_id \
         WHERE e.lower_email = $1 AND e.verified_at IS NOT NULL AND u.state = 'active' AND u.kind = 'user' \
         ORDER BY u.id LIMIT 1",
    )
    .bind(lower_email)
    .fetch_optional(executor)
    .await?)
}

/// An issue or pull request as the source had it.
#[derive(Clone, Copy, Debug)]
pub struct ImportedIssue<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// The number the source gave it.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: &'a str,
    /// The title.
    pub title: &'a str,
    /// The body.
    pub body: &'a str,
    /// The author.
    pub author_id: Option<UserId>,
    /// Creation time at the source.
    pub created_at: Timestamp,
    /// Last change at the source.
    pub updated_at: Timestamp,
    /// Closed, when and by whom.
    pub closed: Option<(Timestamp, Option<UserId>)>,
}

/// Whether `number` is used in the repository.
pub async fn number_taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    number: i64,
) -> Result<bool, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM issues WHERE repository_id = $1 AND number = $2)")
            .bind(repo)
            .bind(number)
            .fetch_one(executor)
            .await?,
    )
}

/// Inserts an issue with the number and times of the source and raises the repository's counter to at least
/// that number. A number in use is [`StoreError::Conflict`].
pub async fn insert_issue(tx: &mut WriteTx, issue: &ImportedIssue<'_>) -> Result<IssueId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issues (repository_id, number, kind, title, body, author_id, is_closed, closed_at, \
         closed_by_id, state_reason, comment_count, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 0, $11, $12) RETURNING id",
    )
    .bind(issue.repository_id)
    .bind(issue.number)
    .bind(issue.kind)
    .bind(issue.title)
    .bind(issue.body)
    .bind(issue.author_id)
    .bind(flag(issue.closed.is_some()))
    .bind(issue.closed.map(|c| c.0))
    .bind(issue.closed.and_then(|c| c.1))
    .bind(issue.closed.map(|_| "completed"))
    .bind(issue.created_at)
    .bind(issue.updated_at)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO issue_indexes (repository_id, max_index) VALUES ($1, $2) \
         ON CONFLICT (repository_id) DO UPDATE SET max_index = MAX(issue_indexes.max_index, excluded.max_index)",
    )
    .bind(issue.repository_id)
    .bind(issue.number)
    .execute(tx)
    .await?;
    Ok(id)
}

/// A comment as the source had it.
#[derive(Clone, Copy, Debug)]
pub struct ImportedComment<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// The author.
    pub author_id: Option<UserId>,
    /// The text.
    pub body: &'a str,
    /// Creation time at the source.
    pub created_at: Timestamp,
    /// Last change at the source.
    pub updated_at: Timestamp,
}

/// Inserts a comment with the times of the source and counts it.
pub async fn insert_comment(tx: &mut WriteTx, comment: &ImportedComment<'_>) -> Result<i64, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, created_at, updated_at, edited_at) \
         VALUES ($1, 'comment', $2, $3, $4, $5, CASE WHEN $5 > $4 THEN $5 ELSE NULL END) RETURNING id",
    )
    .bind(comment.issue_id)
    .bind(comment.author_id)
    .bind(comment.body)
    .bind(comment.created_at)
    .bind(comment.updated_at)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE issues SET comment_count = comment_count + 1 WHERE id = $1")
        .bind(comment.issue_id)
        .execute(tx)
        .await?;
    Ok(id)
}

/// Adds an assignee.
pub async fn add_assignee(
    tx: &mut WriteTx,
    issue: IssueId,
    user: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO issue_assignees (issue_id, user_id, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (issue_id, user_id) DO NOTHING",
    )
    .bind(issue)
    .bind(user)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Closes or opens a milestone as the source had it.
pub async fn set_milestone_closed(
    tx: &mut WriteTx,
    id: crate::ids::MilestoneId,
    closed: bool,
    closed_at: Option<Timestamp>,
    created_at: Timestamp,
    updated_at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE milestones SET is_closed = $2, closed_at = $3, created_at = $4, updated_at = $5 WHERE id = $1",
    )
    .bind(id)
    .bind(flag(closed))
    .bind(closed_at)
    .bind(created_at)
    .bind(updated_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Sets the creation and last change times of a label as the source had them.
pub async fn set_label_times(
    tx: &mut WriteTx,
    id: crate::ids::LabelId,
    created_at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE labels SET created_at = $2, updated_at = $2 WHERE id = $1")
        .bind(id)
        .bind(created_at)
        .execute(tx)
        .await?;
    Ok(())
}

/// Sets the times a pull request's issue row had at the source after its rows were made.
pub async fn set_pull_merged(
    tx: &mut WriteTx,
    issue: IssueId,
    at: Timestamp,
    by: Option<UserId>,
    commit: Option<&str>,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE pull_requests SET merged_at = $2, merged_by_id = $3, merge_commit = $4 WHERE issue_id = $1",
    )
    .bind(issue)
    .bind(at)
    .bind(by)
    .bind(commit)
    .execute(tx)
    .await?;
    Ok(())
}

/// Marks a pull request's head branch as gone (the usual state of a migrated closed pull request).
pub async fn set_head_deleted(tx: &mut WriteTx, issue: IssueId, deleted: bool) -> Result<(), StoreError> {
    sqlx::query("UPDATE pull_requests SET head_deleted = $2 WHERE issue_id = $1")
        .bind(issue)
        .bind(flag(deleted))
        .execute(tx)
        .await?;
    Ok(())
}

/// Sets the release's times as the source had them.
pub async fn set_release_times(
    tx: &mut WriteTx,
    id: crate::ids::ReleaseId,
    created_at: Timestamp,
    published_at: Option<Timestamp>,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE releases SET created_at = $2, updated_at = $2, published_at = $3 WHERE id = $1")
        .bind(id)
        .bind(created_at)
        .bind(published_at)
        .execute(tx)
        .await?;
    Ok(())
}

/// The number of rows of the tables a migration fills (the report of an import and the tests compare them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableCounts {
    /// Users and organizations.
    pub users: i64,
    /// Repositories.
    pub repositories: i64,
    /// Issues.
    pub issues: i64,
    /// Pull requests.
    pub pulls: i64,
    /// Comments.
    pub comments: i64,
    /// Labels.
    pub labels: i64,
    /// Milestones.
    pub milestones: i64,
    /// Releases.
    pub releases: i64,
    /// Release files and other attachments.
    pub attachments: i64,
}

/// Counts the rows (`issues` counts issues only, not pull requests).
pub async fn table_counts<'e>(executor: impl Executor<'e, Database = Db>) -> Result<TableCounts, StoreError> {
    let (users, repositories, issues, pulls, comments, labels, milestones, releases, attachments): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM users), (SELECT count(*) FROM repositories), \
         (SELECT count(*) FROM issues WHERE kind = 'issue'), (SELECT count(*) FROM issues WHERE kind = 'pull_request'), \
         (SELECT count(*) FROM issue_timeline WHERE kind = 'comment'), (SELECT count(*) FROM labels), \
         (SELECT count(*) FROM milestones), (SELECT count(*) FROM releases), (SELECT count(*) FROM attachments)",
    )
    .fetch_one(executor)
    .await?;
    Ok(TableCounts {
        users,
        repositories,
        issues,
        pulls,
        comments,
        labels,
        milestones,
        releases,
        attachments,
    })
}

/// The migration of `service` into `target_owner` from `source_path`, if there is one (an import that ran
/// before is found again and not repeated).
pub async fn find<'e>(
    executor: impl Executor<'e, Database = Db>,
    service: &str,
    target_owner: UserId,
    source_path: &str,
) -> Result<Option<ForgeMigrationId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM forge_migrations WHERE service = $1 AND target_owner_id = $2 AND source_path = $3 \
         ORDER BY id LIMIT 1",
    )
    .bind(service)
    .bind(target_owner)
    .bind(source_path)
    .fetch_optional(executor)
    .await?)
}
