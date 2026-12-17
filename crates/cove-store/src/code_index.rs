//! The index for code search across repositories (E16.2, migration `0117_code_index.sql`): the text files
//! of the default branch of each repository in an FTS5 table with the trigram tokenizer.
//!
//! `cove-core` decides what is indexed and who may see a hit; this module stores the files, replaces them
//! in batches and runs the substring search with the visibility filter of the repository lists
//! ([`Visible`], `only`) applied in SQL, so a repository the actor may not read never leaves the database.
//!
//! A search is one query: the FTS match is joined with the repository and its owner, filtered, ordered by
//! `(owner, repository, path)` and cut at a position, so pages are stable while files change.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;
use sqlx::QueryBuilder;

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::repos::{Visible, push_visibility};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// What the index holds of one repository.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct IndexState {
    /// The branch that was the default.
    pub branch: String,
    /// The commit (hex) the files belong to.
    pub commit_id: String,
    /// When the index was last updated.
    pub indexed_at: Timestamp,
    /// How many files.
    pub file_count: i64,
    /// Their size in bytes.
    pub byte_count: i64,
    /// The limits stopped the walk before every file was indexed.
    #[sqlx(try_from = "Flag")]
    pub truncated: bool,
}

/// A file to store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewFile {
    /// The path from the root of the repository.
    pub path: String,
    /// The blob (hex), to skip the file when it did not change.
    pub blob_id: String,
    /// The language by file name, lowercase; empty when unknown.
    pub language: String,
    /// The size in bytes.
    pub size: i64,
    /// The text.
    pub content: String,
}

/// The index state of a repository; `None` when it has none.
pub async fn state<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<Option<IndexState>, StoreError> {
    let state = sqlx::query_as(
        "SELECT branch, commit_id, indexed_at, file_count, byte_count, truncated \
         FROM code_index_repos WHERE repository_id = $1",
    )
    .bind(repo)
    .fetch_optional(executor)
    .await?;
    Ok(state)
}

/// `(path, blob id)` of every file of the repository in the index.
pub async fn blobs<'e>(
    executor: impl Executor<'e, Database = Db>,
    repo: RepoId,
) -> Result<Vec<(String, String)>, StoreError> {
    let rows = sqlx::query_as("SELECT path, blob_id FROM code_index_files WHERE repository_id = $1")
        .bind(repo)
        .fetch_all(executor)
        .await?;
    Ok(rows)
}

/// Stores `files` (replacing a file of the same path) in the index of the repository.
pub async fn put_files(tx: &mut WriteTx, repo: RepoId, files: &[NewFile]) -> Result<(), StoreError> {
    for file in files {
        // An update of the content goes through the trigger that fixes the FTS table; `ON CONFLICT` does an
        // update, never a delete and insert, so the row id stays.
        sqlx::query(
            "INSERT INTO code_index_files (repository_id, path, blob_id, language, size, content) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (repository_id, path) DO UPDATE SET \
             blob_id = excluded.blob_id, language = excluded.language, size = excluded.size, \
             content = excluded.content",
        )
        .bind(repo)
        .bind(&file.path)
        .bind(&file.blob_id)
        .bind(&file.language)
        .bind(file.size)
        .bind(&file.content)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Removes the files with these paths from the index of the repository.
pub async fn remove_files(tx: &mut WriteTx, repo: RepoId, paths: &[String]) -> Result<(), StoreError> {
    for path in paths {
        sqlx::query("DELETE FROM code_index_files WHERE repository_id = $1 AND path = $2")
            .bind(repo)
            .bind(path)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// Records the state of the index of a repository after an update; the file and byte counts are those of
/// the files stored now.
pub async fn set_state(
    tx: &mut WriteTx,
    repo: RepoId,
    branch: &str,
    commit: &str,
    truncated: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO code_index_repos \
         (repository_id, branch, commit_id, indexed_at, file_count, byte_count, truncated) \
         SELECT $1, $2, $3, $4, COUNT(*), COALESCE(SUM(size), 0), $5 \
         FROM code_index_files WHERE repository_id = $1 \
         ON CONFLICT (repository_id) DO UPDATE SET \
         branch = excluded.branch, commit_id = excluded.commit_id, indexed_at = excluded.indexed_at, \
         file_count = excluded.file_count, byte_count = excluded.byte_count, truncated = excluded.truncated",
    )
    .bind(repo)
    .bind(branch)
    .bind(commit)
    .bind(now)
    .bind(flag(truncated))
    .execute(tx)
    .await?;
    Ok(())
}

/// Removes everything of one repository from the index.
pub async fn clear(tx: &mut WriteTx, repo: RepoId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM code_index_files WHERE repository_id = $1")
        .bind(repo)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM code_index_repos WHERE repository_id = $1")
        .bind(repo)
        .execute(tx)
        .await?;
    Ok(())
}

/// Removes the whole index. Returns how many files it held.
pub async fn clear_all(tx: &mut WriteTx) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM code_index_files")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM code_index_repos").execute(tx).await?;
    Ok(done.rows_affected())
}

/// How many repositories and files the index holds, and their size in bytes.
pub async fn totals<'e>(executor: impl Executor<'e, Database = Db>) -> Result<(i64, i64, i64), StoreError> {
    let totals = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(file_count), 0), COALESCE(SUM(byte_count), 0) FROM code_index_repos",
    )
    .fetch_one(executor)
    .await?;
    Ok(totals)
}

/// Up to `limit` ids of repositories after `after` that have a default branch (not empty), in id order:
/// the work list of the job that builds the index for all of them.
pub async fn repositories_after<'e>(
    executor: impl Executor<'e, Database = Db>,
    after: i64,
    limit: u32,
) -> Result<Vec<RepoId>, StoreError> {
    let ids: Vec<(i64,)> =
        sqlx::query_as("SELECT id FROM repositories WHERE id > $1 AND is_empty = 0 ORDER BY id LIMIT $2")
            .bind(after)
            .bind(i64::from(limit))
            .fetch_all(executor)
            .await?;
    Ok(ids.into_iter().map(|(id,)| RepoId::new(id)).collect())
}

/// The filter and position of [`search`].
#[derive(Clone, Copy, Debug)]
pub struct SearchFiles<'a> {
    /// The repositories the actor may see.
    pub visible: Visible,
    /// Only these repositories (a token's restriction).
    pub only: Option<&'a [RepoId]>,
    /// The FTS5 match expression, built with [`phrase`].
    pub matching: &'a str,
    /// Only repositories of the owner with this lowercase name.
    pub owner_lower_name: Option<&'a str>,
    /// Only the repository with this lowercase name (with `owner_lower_name`).
    pub repo_lower_name: Option<&'a str>,
    /// Only files of this language (lowercase).
    pub language: Option<&'a str>,
    /// Only files whose path contains this lowercase text.
    pub path_contains: Option<&'a str>,
    /// Only files after `(owner lowercase name, repository lowercase name, path)`.
    pub after: Option<(&'a str, &'a str, &'a str)>,
    /// At most this many files.
    pub limit: u32,
}

/// A file found.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct FoundFile {
    /// The repository.
    pub repository_id: RepoId,
    /// The owner's name.
    pub owner_name: String,
    /// The owner's lowercase name (for the position of a page).
    pub owner_lower_name: String,
    /// The repository's name.
    pub repository_name: String,
    /// The repository's lowercase name.
    pub repository_lower_name: String,
    /// The path.
    pub path: String,
    /// The language, lowercase; empty when unknown.
    pub language: String,
    /// The size in bytes.
    pub size: i64,
    /// The text.
    pub content: String,
    /// The branch the index follows.
    pub branch: String,
}

/// The FTS5 match expression for the literal text: a phrase, so the trigram index finds the text as a
/// substring (quotes doubled).
#[cfg(not(feature = "pg-store"))]
pub fn phrase(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

/// On PostgreSQL: the `LIKE` pattern that finds the text as a substring (served by the trigram index).
#[cfg(feature = "pg-store")]
pub fn phrase(text: &str) -> String {
    crate::users::like_contains(text)
}

/// Files of the index that contain the text of `filter.matching` and that the filter lets through, in the
/// order `(owner, repository, path)`. One query.
pub async fn search<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &SearchFiles<'_>,
) -> Result<Vec<FoundFile>, StoreError> {
    const COLUMNS: &str = "SELECT r.id AS repository_id, u.name AS owner_name, u.lower_name AS owner_lower_name, \
         r.name AS repository_name, r.lower_name AS repository_lower_name, \
         f.path, f.language, f.size, f.content, s.branch AS branch ";
    const JOINS: &str = "JOIN code_index_repos s ON s.repository_id = f.repository_id \
         JOIN repositories r ON r.id = f.repository_id \
         JOIN users u ON u.id = r.owner_id ";
    let mut query = QueryBuilder::<Db>::new(COLUMNS);
    // SQLite: the FTS5 trigram table, joined by rowid. PostgreSQL: `LIKE` on the content (trigram index).
    #[cfg(not(feature = "pg-store"))]
    query.push("FROM code_index_fts JOIN code_index_files f ON f.id = code_index_fts.rowid ");
    #[cfg(feature = "pg-store")]
    query.push("FROM code_index_files f ");
    query.push(JOINS);
    #[cfg(not(feature = "pg-store"))]
    query.push("WHERE code_index_fts MATCH ");
    #[cfg(feature = "pg-store")]
    query.push("WHERE f.content LIKE ");
    query.push_bind(filter.matching.to_owned());
    #[cfg(feature = "pg-store")]
    query.push(" ESCAPE '\\'");
    push_visibility(&mut query, filter.visible, filter.only);
    if let Some(owner) = filter.owner_lower_name {
        query.push(" AND u.lower_name = ").push_bind(owner.to_owned());
    }
    if let Some(repo) = filter.repo_lower_name {
        query.push(" AND r.lower_name = ").push_bind(repo.to_owned());
    }
    if let Some(language) = filter.language {
        query.push(" AND f.language = ").push_bind(language.to_owned());
    }
    if let Some(path) = filter.path_contains {
        query
            .push(" AND f.path LIKE ")
            .push_bind(crate::users::like_contains(path))
            .push(" ESCAPE '\\'");
    }
    if let Some((owner, repo, path)) = filter.after {
        query
            .push(" AND (u.lower_name, r.lower_name, f.path) > (")
            .push_bind(owner.to_owned())
            .push(", ")
            .push_bind(repo.to_owned())
            .push(", ")
            .push_bind(path.to_owned())
            .push(")");
    }
    query
        .push(" ORDER BY u.lower_name, r.lower_name, f.path LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
