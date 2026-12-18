//! The `releases` table (migration `0110_releases.sql`).
//!
//! Rules (who may publish, tag creation, notes, events) live in `cove-core`; this module stores and finds
//! rows. Lists are keyset-paginated, newest first by `(created_at, id)`.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{ReleaseId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The columns of [`ReleaseRow`], for `FROM releases r`.
macro_rules! columns {
    () => {
        "r.id, r.repository_id, r.tag_name, r.target, r.title, r.body, r.is_draft, \
     r.is_prerelease, r.author_id, r.created_at, r.updated_at, r.published_at, \
     (SELECT u.name FROM users u WHERE u.id = r.author_id) AS author_name"
    };
}

/// A release as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ReleaseRow {
    /// The id.
    pub id: ReleaseId,
    /// The repository.
    pub repository_id: RepoId,
    /// The tag.
    pub tag_name: String,
    /// The branch or commit a new tag is made at; empty: the default branch.
    pub target: String,
    /// The title.
    pub title: String,
    /// The notes (Markdown, user content).
    pub body: String,
    /// A draft is not public and has no tag yet, maybe.
    #[sqlx(try_from = "Flag")]
    pub is_draft: bool,
    /// Marked as a pre-release.
    #[sqlx(try_from = "Flag")]
    pub is_prerelease: bool,
    /// Who made it.
    pub author_id: Option<UserId>,
    /// When it was made.
    pub created_at: Timestamp,
    /// The last change.
    pub updated_at: Timestamp,
    /// When it was published; `None` for a draft.
    pub published_at: Option<Timestamp>,
    /// The author's user name.
    pub author_name: Option<String>,
}

/// A new release for [`insert`].
#[derive(Clone, Copy, Debug)]
pub struct NewRelease<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// The tag.
    pub tag_name: &'a str,
    /// Where a new tag is made.
    pub target: &'a str,
    /// The title.
    pub title: &'a str,
    /// The notes.
    pub body: &'a str,
    /// A draft.
    pub is_draft: bool,
    /// A pre-release.
    pub is_prerelease: bool,
    /// The author.
    pub author_id: Option<UserId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a release. A tag that already has one in the repository is [`StoreError::Conflict`].
pub async fn insert(tx: &mut WriteTx, release: &NewRelease<'_>) -> Result<ReleaseId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO releases (repository_id, tag_name, target, title, body, is_draft, is_prerelease, \
         author_id, created_at, updated_at, published_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, $10) RETURNING id",
    )
    .bind(release.repository_id)
    .bind(release.tag_name)
    .bind(release.target)
    .bind(release.title)
    .bind(release.body)
    .bind(flag(release.is_draft))
    .bind(flag(release.is_prerelease))
    .bind(release.author_id)
    .bind(release.now)
    .bind((!release.is_draft).then_some(release.now))
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The release `id` of `repo`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    id: ReleaseId,
) -> Result<Option<ReleaseRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM releases r WHERE r.repository_id = $1 AND r.id = $2"
    ))
    .bind(repo)
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The release of the tag `tag` in `repo`.
pub async fn get_by_tag<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    tag: &str,
) -> Result<Option<ReleaseRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM releases r WHERE r.repository_id = $1 AND r.tag_name = $2"
    ))
    .bind(repo)
    .bind(tag)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The newest published release that is no pre-release: what "latest" means.
pub async fn latest<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<Option<ReleaseRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM releases r WHERE r.repository_id = $1 AND r.is_draft = 0 \
         AND r.is_prerelease = 0 ORDER BY r.created_at DESC, r.id DESC LIMIT 1"
    ))
    .bind(repo)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The id of the newest published release that is no pre-release (see [`latest`]).
pub async fn latest_id<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<Option<ReleaseId>, StoreError> {
    let id = sqlx::query_scalar(
        "SELECT r.id FROM releases r WHERE r.repository_id = $1 AND r.is_draft = 0 \
         AND r.is_prerelease = 0 ORDER BY r.created_at DESC, r.id DESC LIMIT 1",
    )
    .bind(repo)
    .fetch_optional(executor)
    .await?;
    Ok(id)
}

/// Which releases [`list`] returns.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListFilter {
    /// Include drafts.
    pub drafts: bool,
    /// `Some(true)`: only pre-releases, `Some(false)`: no pre-releases.
    pub prerelease: Option<bool>,
    /// Only releases that are not drafts and, with `drafts`, only drafts.
    pub only_drafts: bool,
}

/// A page after `(created_at, id)` of the last item.
pub type After = (Timestamp, i64);

/// The releases of `repo`, newest first, after `after`; at most `limit`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    filter: ListFilter,
    after: Option<After>,
    limit: u32,
) -> Result<Vec<ReleaseRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT ",
        columns!(),
        " FROM releases r WHERE r.repository_id = "
    ));
    query.push_bind(repo);
    if filter.only_drafts {
        query.push(" AND r.is_draft = 1");
    } else if !filter.drafts {
        query.push(" AND r.is_draft = 0");
    }
    if let Some(pre) = filter.prerelease {
        query.push(" AND r.is_prerelease = ").push_bind(flag(pre));
    }
    if let Some((time, id)) = after {
        query
            .push(" AND (r.created_at, r.id) < (")
            .push_bind(time)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY r.created_at DESC, r.id DESC LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The tags of `tags` that have a release in `repo` (drafts included only when `drafts`).
pub async fn tags_with_release<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    tags: &[String],
    drafts: bool,
) -> Result<Vec<String>, StoreError> {
    if tags.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new("SELECT tag_name FROM releases WHERE repository_id = ");
    query.push_bind(repo).push(" AND tag_name IN (");
    let mut separated = query.separated(", ");
    for tag in tags {
        separated.push_bind(tag);
    }
    query.push(")");
    if !drafts {
        query.push(" AND is_draft = 0");
    }
    Ok(query.build_query_scalar().fetch_all(executor).await?)
}

/// The values [`update`] writes.
#[derive(Clone, Copy, Debug)]
pub struct Update<'a> {
    /// The tag (a draft may change it).
    pub tag_name: &'a str,
    /// Where a new tag is made.
    pub target: &'a str,
    /// The title.
    pub title: &'a str,
    /// The notes.
    pub body: &'a str,
    /// A draft.
    pub is_draft: bool,
    /// A pre-release.
    pub is_prerelease: bool,
    /// Time of the change; also the publication time when a draft is published now.
    pub now: Timestamp,
}

/// Writes the editable fields of a release. A draft that becomes published gets `published_at`. A tag that
/// another release of the repository has is [`StoreError::Conflict`].
pub async fn update(tx: &mut WriteTx, id: ReleaseId, values: &Update<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE releases SET tag_name = $2, target = $3, title = $4, body = $5, is_draft = $6, \
         is_prerelease = $7, updated_at = $8, \
         published_at = CASE WHEN $6 = 1 THEN NULL WHEN published_at IS NULL THEN $8 ELSE published_at END \
         WHERE id = $1",
    )
    .bind(id)
    .bind(values.tag_name)
    .bind(values.target)
    .bind(values.title)
    .bind(values.body)
    .bind(flag(values.is_draft))
    .bind(flag(values.is_prerelease))
    .bind(values.now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes a release (its attachments go with it by cascade). Returns whether there was one.
pub async fn delete(tx: &mut WriteTx, id: ReleaseId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM releases WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// How many releases `repo` has, drafts included, counted up to `cap`.
pub async fn count_capped<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    cap: u32,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT 1 FROM releases WHERE repository_id = $1 LIMIT $2) AS capped",
    )
    .bind(repo)
    .bind(i64::from(cap))
    .fetch_one(executor)
    .await?;
    Ok(n)
}

/// A pull request that was merged into the commit `merge_commit`.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct MergedPull {
    /// The number in the repository.
    pub number: i64,
    /// The title.
    pub title: String,
    /// The author's user name; `None` when the account is gone.
    pub author_name: Option<String>,
    /// The commit that holds the work on the base branch.
    pub merge_commit: String,
}

/// The merged pull requests of `repo` whose merge commit is one of `commits`.
pub async fn merged_pulls_of_commits<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
    commits: &[String],
) -> Result<Vec<MergedPull>, StoreError> {
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT i.number, i.title, (SELECT u.name FROM users u WHERE u.id = i.author_id) AS author_name, \
         p.merge_commit FROM pull_requests p JOIN issues i ON i.id = p.issue_id \
         WHERE i.repository_id = ",
    );
    query.push_bind(repo).push(" AND p.merge_commit IN (");
    let mut separated = query.separated(", ");
    for commit in commits {
        separated.push_bind(commit);
    }
    query.push(") ORDER BY i.number");
    Ok(query.build_query_as().fetch_all(executor).await?)
}
