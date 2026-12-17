//! Reading code: revisions, branches and tags, directories, file search and file content (E07.1, E07.2).
//!
//! The services of this module read a repository's git data on behalf of an actor. Every one of them
//! takes an [`Actor`] and a [`RepoRef`], checks read access to the code unit through the repository access
//! rules (a private repository answers [`Error::NotFound`] to those without access), validates its input,
//! applies limits and runs the typed operations of `cove-git` with the deadline of the call.
//!
//! | Service | Module | Returns |
//! |---|---|---|
//! | [`resolve_revision`] | `refs` | a [`ResolvedRevision`] |
//! | [`list_branches`], [`list_tags`] | `refs` | `Page<Branch>`, `Page<Tag>` |
//! | [`list_directory`] | `tree` | a [`Directory`] with a `Page<DirectoryEntry>` |
//! | [`find_files`] | `tree` | [`FoundFiles`] |
//! | [`search_code`] | `search` | [`SearchResults`] |
//! | [`stat_path`], [`read_file`], [`read_raw`] | `content` | [`PathStat`], [`FileContent`], [`RawFile`] |
//! | [`read_resource`], [`list_repository_resources`] | `resource` | `cove://` resources (E03.11) |
//!
//! # Revisions
//!
//! A `rev` input is a plain name: `HEAD` (the default when absent), a branch, a tag (slashes allowed), a
//! full `refs/...` name or an object id of 4 hex digits or more. Expressions (`main~3`, `@{1}`, `:/text`)
//! are not evaluated. An unknown revision is `Invalid` on the field `revision` with code `unknown`
//! (`ambiguous` for an abbreviated id with several matches); a repository without commits has no `HEAD`.
//!
//! # Errors
//!
//! Besides `NotFound`, `Unauthenticated`, `Forbidden` (the access check) and `DeadlineExceeded`:
//! `Invalid` with fields `revision`, `path`, `query`, `lines`, `offset`, `cursor` and the codes `unknown`
//! (no such revision or path), `ambiguous`, `invalid`, `not_a_directory`, `not_a_file`, `too_large`,
//! `out_of_range`, `too_long`, `required` (see [`codes`]).
//!
//! # Budgets
//!
//! Lists are cursor-paginated ([`PageRequest`](crate::PageRequest)). File content is capped (`DEFAULT_TEXT_BYTES`, `MAX_TEXT_BYTES`, `MAX_LINE_SCAN_BYTES`), the file
//! search walks at most [`MAX_FIND_VISITED`] tree entries, the last commit per directory entry is looked up
//! through the last-commit cache (`last_commits.quick_budget_ms`) and entries it did not reach are marked.

mod blame;
mod content;
mod diff;
mod editorconfig;
mod history;
mod licenses;
mod objects;
mod refs;
mod resource;
mod search;
mod tree;

use std::time::Duration;

pub use blame::{Blame, BlameFile, BlameHunk, BlameLine, DEFAULT_BLAME_LINES, MAX_BLAME_LINES, blame_file};
pub use content::{
    ContentKind, DEFAULT_TEXT_BYTES, FileContent, LfsInfo, LineRange, MAX_LINE_SCAN_BYTES, MAX_TEXT_BYTES,
    PathStat, RawFile, RawStream, ReadFile, ReadRaw, TextEncoding, read_file, read_raw, stat_path,
};
pub use diff::{
    Compare, CompareMode, Comparison, DEFAULT_COMPARE_COMMITS, DEFAULT_DIFF_FILES, DEFAULT_DIFF_LINES, Diff,
    DiffDetail, DiffFile, DiffHunk, DiffLine, DiffTotals, DiffView, FileStatus, GetDiff, LineKind,
    MAX_COMPARE_COMMITS, MAX_CONTEXT, MAX_DIFF_FILES, MAX_DIFF_LINES, MAX_HUNK_LINES, Whitespace, compare,
    get_diff,
};
pub use editorconfig::get_editorconfig;
pub(crate) use history::list_commits_for;
pub use history::{
    CONTAINING_LIMIT, CONTAINING_SCAN, Commit, CommitCount, CommitDetails, CommitList, ContainingKind,
    ContainingRef, CountCommits, DEFAULT_LOG_PAGE, GetCommit, ListCommits, MAX_LOG_PAGE, MAX_MESSAGE_BYTES,
    Person, Total, count_commits, get_commit, list_commits,
};
pub use licenses::detect_licenses;
pub use objects::{
    AnnotatedTag, Blob, CommitNote, Tagger, get_annotated_tag, get_blob, get_commit_note,
    merged_pull_of_commit,
};
pub use refs::{
    Branch, Divergence, ListBranches, ListTags, ResolvedRevision, RevisionKind, Tag, TagAnnotation,
    list_branches, list_tags, resolve_revision,
};
pub use resource::{
    RESOURCE_BLOB_BYTES, RESOURCE_TEMPLATE, RESOURCE_TEXT_BYTES, RepositoryResource, ResourceBody,
    ResourceEntry, ResourceRead, ResourceUri, SCHEME, list_repository_resources, parse_resource_uri,
    read_resource, resource_uri,
};
pub use search::{
    DEFAULT_BYTES, DEFAULT_MATCHES, MAX_BYTES, MAX_FILES, MAX_GLOB, MAX_GLOBS, MAX_LINE_BYTES, MAX_MATCHES,
    MAX_PATTERN, MAX_SEARCH_CONTEXT, SEARCH_BUDGET, SearchCode, SearchFile, SearchLine, SearchMode,
    SearchResults, SearchStatus, search_code,
};
pub use tree::{
    CommitSummary, Directory, DirectoryEntry, FindFiles, FoundFile, FoundFiles, LastCommitsStatus,
    ListDirectory, MAX_FIND_VISITED, find_files, list_directory,
};

use cove_git::GitError;
use serde::Serialize;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes as base_codes};
use crate::repos::RepoRef;
use crate::repos::access::{Authorized, Db, Resolver, Unit, Wanted};

/// Codes of the `Invalid` errors of this module, besides the general ones of [`crate::codes`].
pub mod codes {
    /// An abbreviated object id matches more than one object.
    pub const AMBIGUOUS: &str = "ambiguous";
    /// The path is a file, a link or a submodule where a directory is needed.
    pub const NOT_A_DIRECTORY: &str = "not_a_directory";
    /// The path is a directory (or a submodule) where a file is needed.
    pub const NOT_A_FILE: &str = "not_a_file";
    /// The content is too large for this kind of read; read a range or the raw bytes.
    pub const TOO_LARGE: &str = "too_large";
    /// The two sides of a three-dot comparison have no common ancestor.
    pub const NO_MERGE_BASE: &str = "no_merge_base";
}

/// The longest time a code query may take (the call's own deadline applies when it comes first).
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a raw transfer may take.
pub(crate) const STREAM_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// The longest revision name accepted.
const MAX_REV: usize = 1024;
/// The longest path accepted.
const MAX_PATH: usize = 4096;

/// What a directory entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// A regular file.
    File,
    /// An executable file.
    Executable,
    /// A directory.
    Directory,
    /// A symbolic link.
    Symlink,
    /// A submodule (the entry's id is a commit of another repository).
    Submodule,
}

impl From<cove_git::code::EntryKind> for EntryKind {
    fn from(kind: cove_git::code::EntryKind) -> Self {
        use cove_git::code::EntryKind as G;
        match kind {
            G::File => Self::File,
            G::Executable => Self::Executable,
            G::Directory => Self::Directory,
            G::Symlink => Self::Symlink,
            G::Submodule => Self::Submodule,
        }
    }
}

/// Reads access to the code unit of the repository `repo` names, for `actor`.
pub(crate) async fn authorize(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<Authorized, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Code))
        .await
}

/// The revision of an input: `HEAD` when absent, checked for length.
pub(crate) fn revision_of(rev: Option<&str>) -> Result<String, Error> {
    let rev = rev.map(str::trim).filter(|r| !r.is_empty()).unwrap_or("HEAD");
    if rev.len() > MAX_REV {
        return Err(Error::invalid("revision", base_codes::TOO_LONG));
    }
    if rev.contains('\0') {
        return Err(Error::invalid("revision", base_codes::INVALID));
    }
    Ok(rev.to_owned())
}

/// The path of an input, checked (a leading and trailing `/` are fine, the empty path is the root).
pub(crate) fn path_of(path: &str) -> Result<String, Error> {
    if path.len() > MAX_PATH {
        return Err(Error::invalid("path", base_codes::TOO_LONG));
    }
    cove_git::code::split_path(path)
        .map(|parts| parts.join("/"))
        .map_err(|_| Error::invalid("path", base_codes::INVALID))
}

/// Maps a failure of the git layer: the caller's mistakes become `Invalid` errors, the rest is logged.
pub(crate) fn git_error(repo: crate::RepoId, what: &'static str, error: GitError) -> Error {
    match error {
        GitError::RevisionNotFound => Error::invalid("revision", base_codes::UNKNOWN),
        GitError::AmbiguousRevision => Error::invalid("revision", codes::AMBIGUOUS),
        GitError::PathNotFound => Error::invalid("path", base_codes::UNKNOWN),
        GitError::InvalidPath => Error::invalid("path", base_codes::INVALID),
        GitError::NotADirectory => Error::invalid("path", codes::NOT_A_DIRECTORY),
        GitError::NotAFile => Error::invalid("path", codes::NOT_A_FILE),
        GitError::DeadlineExceeded | GitError::Cancelled | GitError::Closed => {
            tracing::warn!(repo = %repo, what, "code query ended before it was done");
            Error::DeadlineExceeded
        }
        GitError::InvalidCursor => Error::invalid("cursor", base_codes::INVALID),
        GitError::NotFound => Error::NotFound,
        other => {
            tracing::error!(repo = %repo, what, error = %other, "cannot read a repository");
            Error::Internal
        }
    }
}

/// Builds a page from the items of one page and whether more follow; the cursor is the key of the last
/// item.
pub(crate) fn page_of<T, K: Serialize>(
    list: &'static str,
    items: Vec<T>,
    has_more: bool,
    key: impl Fn(&T) -> K,
) -> crate::Page<T> {
    let next_cursor = if has_more {
        items.last().map(|item| crate::Cursor::encode(list, &key(item)))
    } else {
        None
    };
    crate::Page { items, next_cursor }
}
