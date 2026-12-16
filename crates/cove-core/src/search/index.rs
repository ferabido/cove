//! Indexed code search across repositories (E16.2): a trigram index of the default branches, kept by a
//! job, searched by substring with the permission filter of the repository lists.
//!
//! # What is indexed
//!
//! Only while the instance setting `code_search_enabled` is on (default: off). The job [`JOB`]
//! (`code_index.update`) reads the tree of the tip of the default branch of one repository
//! (`cove_git::RepoStorage::index_files`) and stores the text files in `cove-store`'s FTS5 trigram table.
//! It is queued after every push to the default branch and every update of a repository (by the subscriber
//! of the language statistics, which watches the same events), and for all repositories by [`SYNC_JOB`]
//! (`code_index.sync`), which runs when the setting changes and once a day. A file whose blob did not change
//! is not read again; a file that left the tree leaves the index. No child process is started: the walk is
//! the library's.
//!
//! | Limit | Value | Effect |
//! |---|---|---|
//! | [`MAX_FILE_BYTES`] | 256 KiB | a larger file is not indexed |
//! | [`MAX_FILES`] | 20,000 per repository | the rest is left out, the state says `truncated` |
//! | [`MAX_REPOSITORY_BYTES`] | 64 MiB per repository | as above |
//! | [`MAX_ENTRIES`] | 200,000 tree entries | as above |
//!
//! Binary files, files that are not UTF-8, vendored and generated files (by name; `.gitattributes` of the
//! commit overrides) are left out. A repository without a default branch has no index.
//!
//! # Searching
//!
//! [`search_code_index`] finds files that contain the text (at least three characters, any case, as a
//! substring) in the repositories the actor may read: the filter of `repos::access::Resolver::listing`, the
//! SQL twin of the access decision, is part of the one query, so a hit of a repository the actor may not
//! see never leaves the database. Filters: `repo:`, `owner:`, `language:`, `path:`. Hits come in the order
//! owner, repository, path and page by cursor; each shows up to [`LINES_PER_FILE`] matching lines with the
//! byte ranges of the match. The index lags a push by the time of the job; a search shows what the index
//! holds.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use cove_git::code::IndexFiles;
use cove_store::code_index::{self as store, NewFile, SearchFiles};
use cove_store::ids::RepoId;
use cove_store::jobs::NewJob;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access;

/// The job that updates the index of one repository.
pub const JOB: &str = "code_index.update";
/// The job that queues the update of every repository, or removes the index when the setting is off.
pub const SYNC_JOB: &str = "code_index.sync";

/// A larger file is not indexed.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// The most files of one repository.
pub const MAX_FILES: usize = 20_000;
/// The most bytes of text of one repository.
pub const MAX_REPOSITORY_BYTES: u64 = 64 * 1024 * 1024;
/// The walk looks at this many tree entries at most.
pub const MAX_ENTRIES: usize = 200_000;
/// The longest the job may take for one repository.
const WALK_TIMEOUT: Duration = Duration::from_secs(180);
/// Files stored per write transaction, so the single writer is never held for long.
const BATCH: usize = 200;
/// Repositories queued per step of the sync job.
const SYNC_STEP: u32 = 500;

/// The shortest search text, in characters (the trigram index needs three).
pub const MIN_QUERY_CHARS: usize = 3;
/// The longest search text, in characters.
pub const MAX_QUERY_CHARS: usize = 200;
/// Matching lines shown per file.
pub const LINES_PER_FILE: usize = 5;
/// A longer line is cut, in characters.
pub const LINE_MAX_CHARS: usize = 300;
/// The most files on a page.
pub const MAX_PAGE: u32 = 50;

const LIST: &str = "code_index_search";

// ---------------------------------------------------------------------------------------------------
// Building the index

/// What [`update_repository`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Updated {
    /// The setting is off: nothing was done.
    Disabled,
    /// The repository is gone (its files went with it).
    Gone,
    /// The index holds the tip already.
    Current,
    /// The index was brought to the tip: `changed` files were read, `files` are in the index.
    Stored {
        /// Files read and stored (new or changed).
        changed: usize,
        /// Files in the index now.
        files: usize,
    },
    /// There is no default branch: the index of the repository was removed.
    Cleared,
}

fn git_failed(id: RepoId, error: &cove_git::GitError) -> Error {
    if matches!(error, cove_git::GitError::DeadlineExceeded) {
        tracing::warn!(repo = %id, "the code index ran out of time");
        return Error::DeadlineExceeded;
    }
    tracing::error!(repo = %id, error = %error, "cannot update the code index");
    Error::Internal
}

/// Brings the index of repository `id` to the tip of its default branch. **Internal**: no actor, no
/// permission check; the job calls it.
///
/// A push that arrives while the walk runs finds the job queued or running and queues nothing, so after
/// storing the tip is looked at again and, if it moved, the walk is repeated (at most three times).
///
/// Errors: `DeadlineExceeded` when the walk took longer than the budget; `Internal`.
pub async fn update_repository(ctx: &Ctx, id: RepoId) -> Result<Updated, Error> {
    let mut outcome = Updated::Current;
    for _ in 0..3 {
        if !ctx.instance().code_search_enabled {
            return Ok(Updated::Disabled);
        }
        let Some(row) = cove_store::repos::get(ctx.store().reader(), id).await? else {
            return Ok(Updated::Gone);
        };
        let state = store::state(ctx.store().reader(), id).await?;
        let spec = format!("refs/heads/{}", row.default_branch);
        let tip = match ctx
            .repos()
            .resolve_revision(id.get(), &spec, library_deadline(Duration::from_secs(10)))
            .await
        {
            Ok(rev) => rev,
            Err(cove_git::GitError::RevisionNotFound | cove_git::GitError::NotFound) => {
                if state.is_some() {
                    let mut uow = ctx.write(&Actor::System).await?;
                    store::clear(uow.tx(), id).await?;
                    uow.commit().await?;
                    return Ok(Updated::Cleared);
                }
                return Ok(outcome);
            }
            Err(error) => return Err(git_failed(id, &error)),
        };
        let commit = tip.commit.to_hex();
        if state
            .as_ref()
            .is_some_and(|s| s.commit_id == commit && s.branch == row.default_branch)
        {
            return Ok(outcome);
        }
        let known: HashMap<String, String> = store::blobs(ctx.store().reader(), id)
            .await?
            .into_iter()
            .collect();
        let scan = ctx
            .repos()
            .index_files(
                id.get(),
                IndexFiles {
                    rev: commit.clone(),
                    max_entries: MAX_ENTRIES,
                    max_files: MAX_FILES,
                    max_file_bytes: MAX_FILE_BYTES,
                    max_total_bytes: MAX_REPOSITORY_BYTES,
                    known: known.clone(),
                    skip: Arc::new(crate::languages::vendored_or_generated),
                },
                library_deadline(WALK_TIMEOUT),
            )
            .await
            .map_err(|e| git_failed(id, &e))?;
        let seen: HashSet<&str> = scan.files.iter().map(|f| f.path.as_str()).collect();
        let gone: Vec<String> = known
            .keys()
            .filter(|p| !seen.contains(p.as_str()))
            .cloned()
            .collect();
        let fresh: Vec<NewFile> = scan
            .files
            .iter()
            .filter_map(|file| {
                file.content.as_ref().map(|content| NewFile {
                    path: file.path.clone(),
                    blob_id: file.blob_id.clone(),
                    language: crate::languages::language_of(&file.path),
                    size: i64::try_from(file.size).unwrap_or(i64::MAX),
                    content: content.clone(),
                })
            })
            .collect();
        for chunk in fresh.chunks(BATCH) {
            let mut uow = ctx.write(&Actor::System).await?;
            store::put_files(uow.tx(), id, chunk).await?;
            uow.commit().await?;
        }
        let mut uow = ctx.write(&Actor::System).await?;
        store::remove_files(uow.tx(), id, &gone).await?;
        let now = uow.now();
        store::set_state(uow.tx(), id, &row.default_branch, &commit, scan.truncated, now).await?;
        uow.commit().await?;
        outcome = Updated::Stored {
            changed: fresh.len(),
            files: scan.files.len(),
        };
    }
    Ok(outcome)
}

#[derive(Serialize, Deserialize)]
struct Payload {
    repo: i64,
}

/// Queues the update of one repository (not twice while one is pending or running).
pub async fn queue(ctx: &Ctx, id: RepoId) -> Result<(), Error> {
    let job = NewJob::new(JOB)
        .payload(&Payload { repo: id.get() })
        .map_err(|_| Error::Internal)?
        .unique(format!("{JOB}:{}", id.get()))
        .max_attempts(3);
    crate::jobs::enqueue(ctx, &Actor::System, &job).await?;
    Ok(())
}

/// Queues [`SYNC_JOB`]: the update of every repository, or the removal of the index when the setting is
/// off.
pub async fn queue_sync(ctx: &Ctx) -> Result<(), Error> {
    let job = NewJob::new(SYNC_JOB).unique(SYNC_JOB).max_attempts(3);
    crate::jobs::enqueue(ctx, &Actor::System, &job).await?;
    Ok(())
}

/// Why a job failed: whether trying again can help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFailure {
    /// A later attempt may succeed.
    pub retryable: bool,
    /// What went wrong, for the job's `last_error`.
    pub message: String,
}

impl JobFailure {
    fn of(error: &Error) -> Self {
        Self {
            retryable: matches!(error, Error::DeadlineExceeded | Error::Internal),
            message: error.to_string(),
        }
    }
}

/// The handler of [`JOB`]; `payload` is the job's JSON text. A repository that is gone is success.
pub async fn run_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let Payload { repo } = serde_json::from_str(payload).map_err(|e| JobFailure {
        retryable: false,
        message: format!("invalid payload: {e}"),
    })?;
    update_repository(ctx, RepoId::new(repo))
        .await
        .map(|_| ())
        .map_err(|e| JobFailure::of(&e))
}

/// The handler of [`SYNC_JOB`]: with the setting off, removes the index; on, queues the update of every
/// repository that has a default branch.
pub async fn run_sync_job(ctx: &Ctx) -> Result<(), JobFailure> {
    sync(ctx).await.map_err(|e| JobFailure::of(&e))
}

async fn sync(ctx: &Ctx) -> Result<(), Error> {
    if !ctx.instance().code_search_enabled {
        let mut uow = ctx.write(&Actor::System).await?;
        let removed = store::clear_all(uow.tx()).await?;
        uow.commit().await?;
        if removed > 0 {
            tracing::info!(files = removed, "removed the code index");
        }
        return Ok(());
    }
    let mut after = 0;
    loop {
        let ids = store::repositories_after(ctx.store().reader(), after, SYNC_STEP).await?;
        let Some(last) = ids.last() else {
            return Ok(());
        };
        after = last.get();
        for id in ids {
            queue(ctx, id).await?;
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Searching

/// Input of [`search_code_index`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeIndexSearch {
    /// The text to find: [`MIN_QUERY_CHARS`] to [`MAX_QUERY_CHARS`] characters, on one line.
    pub query: String,
    /// Only this repository, `(owner, name)` without regard to case.
    pub repo: Option<(String, String)>,
    /// Only repositories of this user or organization.
    pub owner: Option<String>,
    /// Only files of this language (`rust`, `typescript`, ...), without regard to case.
    pub language: Option<String>,
    /// Only files whose path contains this text, without regard to case.
    pub path: Option<String>,
}

/// A repository of a hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CodeHitRepository {
    /// The id.
    pub id: RepoId,
    /// The owner's name.
    pub owner: String,
    /// The name.
    pub name: String,
}

/// A line of a hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CodeLine {
    /// The line number, from 1.
    pub number: u64,
    /// The text without the newline, cut at [`LINE_MAX_CHARS`] characters.
    pub text: String,
    /// The byte ranges `(start, end)` of the matches inside `text`.
    pub ranges: Vec<(usize, usize)>,
    /// The text was cut.
    pub truncated: bool,
}

/// A file with matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CodeHit {
    /// The repository.
    pub repository: CodeHitRepository,
    /// The branch the index follows (the default branch when it was indexed).
    pub branch: String,
    /// The path from the root of the repository.
    pub path: String,
    /// The language by file name, lowercase; empty when unknown.
    pub language: String,
    /// The size of the file in bytes.
    pub size: u64,
    /// How many lines match.
    pub matching_lines: usize,
    /// The first [`LINES_PER_FILE`] matching lines.
    pub lines: Vec<CodeLine>,
}

#[derive(Serialize, Deserialize)]
struct Position(String, String, String);

fn lines_of(content: &str, needle: &str) -> (usize, Vec<CodeLine>) {
    let mut count = 0;
    let mut lines = Vec::new();
    for (index, line) in content.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let lower = line.to_lowercase();
        if !lower.contains(needle) {
            continue;
        }
        count += 1;
        if lines.len() >= LINES_PER_FILE {
            continue;
        }
        let truncated = line.chars().count() > LINE_MAX_CHARS;
        let text: String = if truncated {
            line.chars().take(LINE_MAX_CHARS).collect()
        } else {
            line.to_owned()
        };
        let lower_text = text.to_lowercase();
        // Lowercasing can change the length of a character; the ranges are then left out.
        let ranges = if lower_text.len() == text.len() {
            lower_text
                .match_indices(needle)
                .map(|(start, found)| (start, start + found.len()))
                .collect()
        } else {
            Vec::new()
        };
        lines.push(CodeLine {
            number: index as u64 + 1,
            text,
            ranges,
            truncated,
        });
    }
    (count, lines)
}

/// Whether the instance keeps a code index (the setting `code_search_enabled`); the web shows the code tab
/// of the search only then.
pub fn enabled(ctx: &Ctx) -> bool {
    ctx.instance().code_search_enabled
}

/// Searches the code index: files of the default branches that contain the text, in the repositories the
/// actor may read.
///
/// Errors: `Conflict` (`disabled`) when the instance does not index code; `Unauthenticated` (an anonymous
/// actor when the instance hides discovery or requires signing in), `Forbidden` (a token without
/// `read:repository`); `Invalid` on `query` (`required`, `too_short`, `too_long`, `invalid` for a text
/// with a line break) or `cursor`.
pub async fn search_code_index(
    ctx: &Ctx,
    actor: &Actor,
    input: CodeIndexSearch,
    page: PageRequest,
) -> Result<Page<CodeHit>, Error> {
    crate::discovery::gate(ctx, actor)?;
    if !ctx.instance().code_search_enabled {
        return Err(Error::conflict(codes::DISABLED));
    }
    let query = input.query.trim();
    let length = query.chars().count();
    if length == 0 {
        return Err(Error::invalid("query", codes::REQUIRED));
    }
    if query.contains(['\n', '\r']) {
        return Err(Error::invalid("query", codes::INVALID));
    }
    if length < MIN_QUERY_CHARS {
        return Err(Error::invalid("query", codes::TOO_SHORT));
    }
    if length > MAX_QUERY_CHARS {
        return Err(Error::invalid("query", codes::TOO_LONG));
    }
    let listing = access::Resolver::new(ctx, actor).listing()?;
    let position: Option<Position> = page.cursor.as_ref().map(|c| c.decode(LIST)).transpose()?;
    let limit = page.limit().min(MAX_PAGE);
    let matching = store::phrase(query);
    let (owner, repo) = match &input.repo {
        Some((owner, repo)) => (Some(owner.to_lowercase()), Some(repo.to_lowercase())),
        None => (input.owner.as_ref().map(|o| o.to_lowercase()), None),
    };
    let language = input
        .language
        .as_ref()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty());
    let path = input
        .path
        .as_ref()
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty());
    let rows = store::search(
        ctx.store().reader(),
        &SearchFiles {
            visible: listing.visible,
            only: listing.only.as_deref(),
            matching: &matching,
            owner_lower_name: owner.as_deref(),
            repo_lower_name: repo.as_deref(),
            language: language.as_deref(),
            path_contains: path.as_deref(),
            after: position
                .as_ref()
                .map(|p| (p.0.as_str(), p.1.as_str(), p.2.as_str())),
            limit: limit + 1,
        },
    )
    .await?;
    let needle = query.to_lowercase();
    let rows: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let key = Position(
                row.owner_lower_name.clone(),
                row.repository_lower_name.clone(),
                row.path.clone(),
            );
            (key, row)
        })
        .collect();
    Ok(Page::from_probe(
        rows,
        limit,
        |(key, _)| Cursor::encode(LIST, key),
        |(_, row)| {
            let (matching_lines, lines) = lines_of(&row.content, &needle);
            CodeHit {
                repository: CodeHitRepository {
                    id: row.repository_id,
                    owner: row.owner_name,
                    name: row.repository_name,
                },
                branch: row.branch,
                path: row.path,
                language: row.language,
                size: u64::try_from(row.size).unwrap_or(0),
                matching_lines,
                lines,
            }
        },
    ))
}

/// What the index holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct IndexTotals {
    /// Repositories with an index.
    pub repositories: u64,
    /// Files in it.
    pub files: u64,
    /// Their size in bytes.
    pub bytes: u64,
}

/// What the index holds. Administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn index_totals(ctx: &Ctx, actor: &Actor) -> Result<IndexTotals, Error> {
    crate::instance::administer(actor, crate::actor::Access::Read)?;
    let (repositories, files, bytes) = store::totals(ctx.store().reader()).await?;
    Ok(IndexTotals {
        repositories: u64::try_from(repositories).unwrap_or(0),
        files: u64::try_from(files).unwrap_or(0),
        bytes: u64::try_from(bytes).unwrap_or(0),
    })
}
