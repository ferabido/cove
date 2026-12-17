//! The `attachments` table (migration `0111_attachments.sql`): the files of releases, issues and comments.
//!
//! The bytes are not here: a row names its object by the SHA-256 of the content. Who may read a row is
//! decided in `cove-core` from the parent; this module stores and finds rows.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{AttachmentId, CommentId, IssueId, ReleaseId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

macro_rules! columns {
    () => {
        "a.id, a.uuid, a.repository_id, a.uploader_id, a.blob_sha256, a.name, a.content_type, \
     a.size, a.download_count, a.release_id, a.issue_id, a.comment_id, a.created_at"
    };
}

/// An attachment as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct AttachmentRow {
    /// The id.
    pub id: AttachmentId,
    /// The public name in URLs.
    pub uuid: String,
    /// The repository it belongs to.
    pub repository_id: RepoId,
    /// Who uploaded it.
    pub uploader_id: Option<UserId>,
    /// SHA-256 of the content, lowercase hexadecimal.
    pub blob_sha256: String,
    /// The file name.
    pub name: String,
    /// The media type.
    pub content_type: String,
    /// The size in bytes.
    pub size: i64,
    /// Downloads counted (release assets).
    pub download_count: i64,
    /// The release it is a file of.
    pub release_id: Option<ReleaseId>,
    /// The issue it is attached to.
    pub issue_id: Option<IssueId>,
    /// The comment it is attached to.
    pub comment_id: Option<CommentId>,
    /// When the upload completed.
    pub created_at: Timestamp,
}

/// A new attachment for [`insert`].
#[derive(Clone, Copy, Debug)]
pub struct NewAttachment<'a> {
    /// The public name.
    pub uuid: &'a str,
    /// The repository.
    pub repository_id: RepoId,
    /// The uploader.
    pub uploader_id: Option<UserId>,
    /// The object key.
    pub blob_sha256: &'a str,
    /// The file name.
    pub name: &'a str,
    /// The media type.
    pub content_type: &'a str,
    /// The size in bytes.
    pub size: i64,
    /// The release it is a file of.
    pub release_id: Option<ReleaseId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts an attachment. A name that a release already has among its files is [`StoreError::Conflict`]
/// only when the service checks it first; the table itself allows equal names.
pub async fn insert(tx: &mut WriteTx, row: &NewAttachment<'_>) -> Result<AttachmentId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO attachments (uuid, repository_id, uploader_id, blob_sha256, name, content_type, size, \
         release_id, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
    )
    .bind(row.uuid)
    .bind(row.repository_id)
    .bind(row.uploader_id)
    .bind(row.blob_sha256)
    .bind(row.name)
    .bind(row.content_type)
    .bind(row.size)
    .bind(row.release_id)
    .bind(row.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The attachment with the public name `uuid`.
pub async fn get_by_uuid<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    uuid: &str,
) -> Result<Option<AttachmentRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM attachments a WHERE a.uuid = $1"
    ))
    .bind(uuid)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The attachment `id`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: AttachmentId,
) -> Result<Option<AttachmentRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM attachments a WHERE a.id = $1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The files of a release, oldest first; at most `limit`.
pub async fn list_for_release<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    release: ReleaseId,
    limit: u32,
) -> Result<Vec<AttachmentRow>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM attachments a WHERE a.release_id = $1 ORDER BY a.id LIMIT $2"
    ))
    .bind(release)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// The files of several releases, by release then id; at most `limit` in all.
pub async fn list_for_releases<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    releases: &[ReleaseId],
    limit: u32,
) -> Result<Vec<AttachmentRow>, StoreError> {
    if releases.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Sqlite>::new(concat!(
        "SELECT ",
        columns!(),
        " FROM attachments a WHERE a.release_id IN ("
    ));
    let mut separated = query.separated(", ");
    for id in releases {
        separated.push_bind(*id);
    }
    query
        .push(") ORDER BY a.release_id, a.id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// How many files a release has.
pub async fn count_for_release<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    release: ReleaseId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar("SELECT count(*) FROM attachments WHERE release_id = $1")
        .bind(release)
        .fetch_one(executor)
        .await?;
    Ok(n)
}

/// The files of an issue itself (not of its comments), oldest first; at most `limit`.
pub async fn list_for_issue<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<AttachmentRow>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM attachments a WHERE a.issue_id = $1 ORDER BY a.id LIMIT $2"
    ))
    .bind(issue)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// The files of several comments, by comment then id; at most `limit` in all.
pub async fn list_for_comments<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    comments: &[CommentId],
    limit: u32,
) -> Result<Vec<AttachmentRow>, StoreError> {
    if comments.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Sqlite>::new(concat!(
        "SELECT ",
        columns!(),
        " FROM attachments a WHERE a.comment_id IN ("
    ));
    let mut separated = query.separated(", ");
    for id in comments {
        separated.push_bind(*id);
    }
    query
        .push(") ORDER BY a.comment_id, a.id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// How many files an issue has itself.
pub async fn count_for_issue<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar("SELECT count(*) FROM attachments WHERE issue_id = $1")
        .bind(issue)
        .fetch_one(executor)
        .await?;
    Ok(n)
}

/// How many files a comment has.
pub async fn count_for_comment<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    comment: CommentId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar("SELECT count(*) FROM attachments WHERE comment_id = $1")
        .bind(comment)
        .fetch_one(executor)
        .await?;
    Ok(n)
}

/// What an unattached attachment is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parent {
    /// A file of a release.
    Release(ReleaseId),
    /// A file of an issue or pull request.
    Issue(IssueId),
    /// A file of a comment.
    Comment(CommentId),
}

/// Attaches an unattached attachment to `parent`. Returns whether it changed (an attachment that already
/// has a parent stays where it is).
pub async fn attach(tx: &mut WriteTx, id: AttachmentId, parent: Parent) -> Result<bool, StoreError> {
    let (sql, value) = match parent {
        Parent::Release(r) => (
            "UPDATE attachments SET release_id = $2 WHERE id = $1 AND release_id IS NULL \
             AND issue_id IS NULL AND comment_id IS NULL",
            r.get(),
        ),
        Parent::Issue(i) => (
            "UPDATE attachments SET issue_id = $2 WHERE id = $1 AND release_id IS NULL \
             AND issue_id IS NULL AND comment_id IS NULL",
            i.get(),
        ),
        Parent::Comment(c) => (
            "UPDATE attachments SET comment_id = $2 WHERE id = $1 AND release_id IS NULL \
             AND issue_id IS NULL AND comment_id IS NULL",
            c.get(),
        ),
    };
    let done = sqlx::query(sql).bind(id).bind(value).execute(tx).await?;
    Ok(done.rows_affected() > 0)
}

/// Renames an attachment.
pub async fn rename(tx: &mut WriteTx, id: AttachmentId, name: &str) -> Result<(), StoreError> {
    sqlx::query("UPDATE attachments SET name = $2 WHERE id = $1")
        .bind(id)
        .bind(name)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes an attachment row. Returns whether there was one. The object stays until the cleanup job finds
/// that no row uses it.
pub async fn delete(tx: &mut WriteTx, id: AttachmentId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM attachments WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Counts one download.
pub async fn count_download(tx: &mut WriteTx, id: AttachmentId) -> Result<(), StoreError> {
    sqlx::query("UPDATE attachments SET download_count = download_count + 1 WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes the unattached rows created before `before`; returns how many. At most `limit` rows go in one
/// call, the oldest first.
pub async fn delete_stale_unattached(
    tx: &mut WriteTx,
    before: Timestamp,
    limit: u32,
) -> Result<u64, StoreError> {
    let done = sqlx::query(
        "DELETE FROM attachments WHERE id IN (SELECT id FROM attachments WHERE created_at < $1 \
         AND release_id IS NULL AND issue_id IS NULL AND comment_id IS NULL ORDER BY created_at LIMIT $2)",
    )
    .bind(before)
    .bind(i64::from(limit))
    .execute(tx)
    .await?;
    Ok(done.rows_affected())
}

/// Whether any row uses the object `sha256`.
pub async fn blob_in_use<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    sha256: &str,
) -> Result<bool, StoreError> {
    // The object store is shared with attachments, package blobs, Git LFS and Actions artifacts and caches.
    let found = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM attachments WHERE blob_sha256 = $1) \
         OR EXISTS (SELECT 1 FROM package_blobs WHERE sha256 = $1) \
         OR EXISTS (SELECT 1 FROM lfs_objects WHERE oid = $1) \
         OR EXISTS (SELECT 1 FROM action_artifacts WHERE blob_sha256 = $1) \
         OR EXISTS (SELECT 1 FROM action_caches WHERE blob_sha256 = $1)",
    )
    .bind(sha256)
    .fetch_one(executor)
    .await?;
    Ok(found)
}

/// The total size of the rows of one repository, in bytes, for the quota.
pub async fn repository_bytes<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar("SELECT COALESCE(sum(size), 0) FROM attachments WHERE repository_id = $1")
        .bind(repo)
        .fetch_one(executor)
        .await?;
    Ok(n)
}

/// The files of an issue and of its comments, by id; at most `limit`.
pub async fn list_for_thread<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    limit: u32,
) -> Result<Vec<AttachmentRow>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM attachments a WHERE a.issue_id = $1 OR a.comment_id IN \
         (SELECT t.id FROM issue_timeline t WHERE t.issue_id = $1) ORDER BY a.id LIMIT $2"
    ))
    .bind(issue)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// The issue a comment belongs to.
pub async fn issue_of_comment<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    comment: CommentId,
) -> Result<Option<IssueId>, StoreError> {
    let id = sqlx::query_scalar("SELECT issue_id FROM issue_timeline WHERE id = $1 AND kind = 'comment'")
        .bind(comment)
        .fetch_optional(executor)
        .await?;
    Ok(id)
}

/// The author of an issue or of a comment (`None`: unknown or an account that is gone), for the rule that
/// the author may change what they wrote.
pub async fn comment_author<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    comment: CommentId,
) -> Result<Option<UserId>, StoreError> {
    let id: Option<Option<UserId>> =
        sqlx::query_scalar("SELECT actor_id FROM issue_timeline WHERE id = $1 AND kind = 'comment'")
            .bind(comment)
            .fetch_optional(executor)
            .await?;
    Ok(id.flatten())
}

/// How many files `parent` has, inside a transaction.
pub async fn count_for_parent_in_tx(tx: &mut WriteTx, parent: Parent) -> Result<i64, StoreError> {
    let n = match parent {
        Parent::Release(id) => count_for_release(&mut *tx, id).await?,
        Parent::Issue(id) => count_for_issue(&mut *tx, id).await?,
        Parent::Comment(id) => count_for_comment(&mut *tx, id).await?,
    };
    Ok(n)
}
