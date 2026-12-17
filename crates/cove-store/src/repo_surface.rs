//! Queries behind the repository half of the remaining Gitea surface (E09.16): comments across a
//! repository, deleting an issue, who follows an issue or watches a repository, who can be assigned,
//! tracked time across a repository, the teams of a repository and the pull request that merged a commit.
//! The rules are in `cove_core`; this module finds and removes rows.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{IssueId, RepoId, TeamId, TimeEntryId, TimelineId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

// ---------------------------------------------------------------------------------------------------
// Comments across a repository

/// A comment with the number and kind of its issue.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepoCommentRow {
    /// The id.
    pub id: TimelineId,
    /// The issue.
    pub issue_id: IssueId,
    /// The number of the issue in the repository.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub issue_kind: String,
    /// The author.
    pub actor_id: Option<UserId>,
    /// Their name.
    pub actor_name: Option<String>,
    /// Their display name.
    pub actor_display_name: Option<String>,
    /// The text.
    pub body: String,
    /// When it was written.
    pub created_at: Timestamp,
    /// The last change.
    pub updated_at: Timestamp,
    /// The last edit.
    pub edited_at: Option<Timestamp>,
}

const COMMENT_COLUMNS: &str = "SELECT t.id, t.issue_id, i.number, i.kind AS issue_kind, t.actor_id, \
     u.name AS actor_name, u.display_name AS actor_display_name, t.body, t.created_at, t.updated_at, \
     t.edited_at FROM issue_timeline t JOIN issues i ON i.id = t.issue_id \
     LEFT JOIN users u ON u.id = t.actor_id WHERE t.kind = 'comment' AND i.repository_id = ";

/// The position of [`list_repository_comments`].
#[derive(Clone, Copy, Debug)]
pub struct ListRepoComments {
    /// The repository.
    pub repository_id: RepoId,
    /// Comments of issues.
    pub issues: bool,
    /// Comments of pull requests.
    pub pulls: bool,
    /// Only comments updated at or after this time.
    pub since: Option<Timestamp>,
    /// Only comments updated at or before this time.
    pub before: Option<Timestamp>,
    /// Only comments after this id (the cursor).
    pub after: Option<TimelineId>,
    /// At most this many rows.
    pub limit: u32,
}

/// The comments of a repository's issues and pull requests, oldest first (by id).
pub async fn list_repository_comments<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListRepoComments,
) -> Result<Vec<RepoCommentRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(COMMENT_COLUMNS);
    query.push_bind(filter.repository_id);
    match (filter.issues, filter.pulls) {
        (true, true) => {}
        (true, false) => {
            query.push(" AND i.kind = 'issue'");
        }
        (false, true) => {
            query.push(" AND i.kind = 'pull_request'");
        }
        (false, false) => {
            query.push(" AND 1 = 0");
        }
    }
    if let Some(since) = filter.since {
        query.push(" AND t.updated_at >= ").push_bind(since);
    }
    if let Some(before) = filter.before {
        query.push(" AND t.updated_at <= ").push_bind(before);
    }
    if let Some(after) = filter.after {
        query.push(" AND t.id > ").push_bind(after);
    }
    query
        .push(" ORDER BY t.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The comment `id` of a repository, whatever its issue.
pub async fn get_repository_comment<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    id: TimelineId,
) -> Result<Option<RepoCommentRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(COMMENT_COLUMNS);
    query.push_bind(repo).push(" AND t.id = ").push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Deleting an issue

/// Deletes an issue or pull request; the foreign keys remove its timeline, labels, assignees, reviews,
/// subscriptions, notifications, attachments' rows and the rest.
pub async fn delete_issue(tx: &mut WriteTx, issue: IssueId) -> Result<(), StoreError> {
    let done = sqlx::query("DELETE FROM issues WHERE id = $1")
        .bind(issue)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// People

/// A user as listed.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PersonRow {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name.
    pub display_name: String,
    /// Administrator of the instance.
    pub is_admin: bool,
    /// `active` or `disabled`.
    pub state: String,
}

/// The users who follow an issue (a subscription that is on), in id order after `after`.
pub async fn issue_subscribers<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    after: Option<UserId>,
    limit: u32,
) -> Result<Vec<PersonRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT u.id, u.name, u.display_name, u.is_admin, u.state FROM issue_subscriptions s \
         JOIN users u ON u.id = s.user_id WHERE s.subscribed = 1 AND s.issue_id = ",
    );
    query.push_bind(issue);
    if let Some(after) = after {
        query.push(" AND u.id > ").push_bind(after);
    }
    query.push(" ORDER BY u.id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The users who watch everything of a repository (level `all`), in id order after `after`.
pub async fn repository_subscribers<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    after: Option<UserId>,
    limit: u32,
) -> Result<Vec<PersonRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT u.id, u.name, u.display_name, u.is_admin, u.state FROM repository_watches w \
         JOIN users u ON u.id = w.user_id WHERE w.level = 'all' AND w.repository_id = ",
    );
    query.push_bind(repo);
    if let Some(after) = after {
        query.push(" AND u.id > ").push_bind(after);
    }
    query.push(" ORDER BY u.id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The users who might hold access to a repository: its owner (`owner`, when a user), its collaborators
/// and the members of the teams of `organization` that cover it; in id order after `after`. Whether they
/// may write is for the caller to decide.
pub async fn access_candidates<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    owner: Option<UserId>,
    organization: Option<UserId>,
    after: Option<UserId>,
    limit: u32,
) -> Result<Vec<PersonRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT u.id, u.name, u.display_name, u.is_admin, u.state FROM users u WHERE u.id IN (\
         SELECT c.user_id FROM repository_collaborators c WHERE c.repository_id = ",
    );
    query.push_bind(repo);
    if let Some(owner) = owner {
        query.push(" UNION SELECT ").push_bind(owner);
    }
    if let Some(organization) = organization {
        query
            .push(
                " UNION SELECT m.user_id FROM team_members m JOIN teams t ON t.id = m.team_id \
                 WHERE t.organization_id = ",
            )
            .push_bind(organization)
            .push(
                " AND (t.includes_all_repositories = 1 OR EXISTS (SELECT 1 FROM team_repositories r \
                 WHERE r.team_id = t.id AND r.repository_id = ",
            )
            .push_bind(repo)
            .push("))");
    }
    query.push(")");
    if let Some(after) = after {
        query.push(" AND u.id > ").push_bind(after);
    }
    query.push(" ORDER BY u.id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Tracked time across a repository

/// A tracked time with the number of its issue.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepoTimeRow {
    /// The id.
    pub id: TimeEntryId,
    /// The issue.
    pub issue_id: IssueId,
    /// The number of the issue.
    pub number: i64,
    /// Who spent it.
    pub user_id: Option<UserId>,
    /// Their name.
    pub user_name: Option<String>,
    /// Their display name.
    pub user_display_name: Option<String>,
    /// The seconds.
    pub seconds: i64,
    /// When it was entered.
    pub created_at: Timestamp,
}

/// The position of [`list_repository_times`].
#[derive(Clone, Copy, Debug)]
pub struct ListRepoTimes {
    /// The repository.
    pub repository_id: RepoId,
    /// Only the time of this user.
    pub user: Option<UserId>,
    /// Only entries at or after this time.
    pub since: Option<Timestamp>,
    /// Only entries at or before this time.
    pub before: Option<Timestamp>,
    /// Only entries older than this id (the cursor).
    pub after: Option<TimeEntryId>,
    /// At most this many rows.
    pub limit: u32,
}

/// The tracked time of a repository's issues, newest first.
pub async fn list_repository_times<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListRepoTimes,
) -> Result<Vec<RepoTimeRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT t.id, t.issue_id, i.number, t.user_id, u.name AS user_name, \
         u.display_name AS user_display_name, t.seconds, t.created_at FROM issue_tracked_times t \
         JOIN issues i ON i.id = t.issue_id LEFT JOIN users u ON u.id = t.user_id \
         WHERE i.repository_id = ",
    );
    query.push_bind(filter.repository_id);
    if let Some(user) = filter.user {
        query.push(" AND t.user_id = ").push_bind(user);
    }
    if let Some(since) = filter.since {
        query.push(" AND t.created_at >= ").push_bind(since);
    }
    if let Some(before) = filter.before {
        query.push(" AND t.created_at <= ").push_bind(before);
    }
    if let Some(after) = filter.after {
        query.push(" AND t.id < ").push_bind(after);
    }
    query
        .push(" ORDER BY t.id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Teams of a repository

/// The teams of `organization` that cover a repository (every repository, or listed), by lowercase name
/// after `after`.
pub async fn repository_team_ids<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    organization: UserId,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<(TeamId, String)>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT t.id, t.lower_name FROM teams t WHERE t.organization_id = ",
    );
    query
        .push_bind(organization)
        .push(
            " AND (t.includes_all_repositories = 1 OR EXISTS (SELECT 1 FROM team_repositories r \
             WHERE r.team_id = t.id AND r.repository_id = ",
        )
        .push_bind(repo)
        .push("))");
    if let Some(after) = after {
        query.push(" AND t.lower_name > ").push_bind(after.to_owned());
    }
    query
        .push(" ORDER BY t.lower_name LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Pull requests

/// The number of the pull request of `repo` whose merge produced `commit`.
pub async fn pull_number_by_merge_commit<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
    commit: &str,
) -> Result<Option<i64>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT i.number FROM pull_requests p JOIN issues i ON i.id = p.issue_id \
         WHERE p.repository_id = $1 AND p.merge_commit = $2 ORDER BY i.number LIMIT 1",
    )
    .bind(repo)
    .bind(commit)
    .fetch_optional(executor)
    .await?)
}

// ---------------------------------------------------------------------------------------------------
// Reviews

/// Takes the dismissal back from a review; `NotFound` when it was not dismissed.
pub async fn undismiss_review(
    tx: &mut WriteTx,
    review: crate::ids::ReviewId,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE pull_reviews SET dismissed_at = NULL, dismissed_by_id = NULL, dismissed_message = NULL, \
         dismissed_reason = NULL, updated_at = $2 WHERE id = $1 AND dismissed_at IS NOT NULL",
    )
    .bind(review)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Avatars of repositories (migration `0191_repo_avatars.sql`)

/// The avatar of a repository as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepoAvatarRow {
    /// The media type of `data` (`image/png`).
    pub content_type: String,
    /// The picture.
    pub data: Vec<u8>,
    /// When it was uploaded.
    pub updated_at: Timestamp,
}

/// The avatar of a repository, if it has one.
pub async fn get_repository_avatar<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<Option<RepoAvatarRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT content_type, data, updated_at FROM repository_avatars WHERE repository_id = $1",
    )
    .bind(repo)
    .fetch_optional(executor)
    .await?)
}

/// When the avatar was uploaded; `None` without one. Does not load the picture.
pub async fn repository_avatar_version<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<Option<Timestamp>, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT updated_at FROM repository_avatars WHERE repository_id = $1")
            .bind(repo)
            .fetch_optional(executor)
            .await?,
    )
}

/// Stores the avatar of a repository, replacing an earlier one.
pub async fn set_repository_avatar(
    tx: &mut WriteTx,
    repo: RepoId,
    avatar: &RepoAvatarRow,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO repository_avatars (repository_id, content_type, data, updated_at) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (repository_id) DO UPDATE SET \
         content_type = excluded.content_type, data = excluded.data, updated_at = excluded.updated_at",
    )
    .bind(repo)
    .bind(&avatar.content_type)
    .bind(&avatar.data)
    .bind(avatar.updated_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Removes the avatar of a repository; whether there was one.
pub async fn delete_repository_avatar(tx: &mut WriteTx, repo: RepoId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM repository_avatars WHERE repository_id = $1")
        .bind(repo)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}
