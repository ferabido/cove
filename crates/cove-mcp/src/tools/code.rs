//! The `code` toolset (E07.7): reading the code of a repository through MCP alone. `list_branches`,
//! `list_tags`, `list_directory`, `find_files`, `read_file`, `search_code`, `list_commits`, `get_commit`,
//! `get_diff`, `compare_refs` and `blame_file` over `cove_core::code`. The services own the rules
//! (permission, validation, limits); the tools translate arguments and results.
//!
//! Results are sized for a model's context, not for a program:
//!
//! - Defaults are small (a file read is 12 KiB, a page of commits 20, a diff is statistics first) and
//!   every tool offers a way to the rest: `next_cursor`, `next_line` or a narrower query, always with a
//!   `hint` in words.
//! - A result that would not fit the tool's output budget is asked for again with a smaller page (the
//!   `fit` helper below) and marked `truncated`; the cursor continues right after what was returned.
//! - File contents, commit messages, diff lines and the like are [`Untrusted`]. Text blocks that hold many
//!   lines (a search snippet, a hunk, a run of blamed lines) are one `Untrusted` value each, in the shape
//!   the model knows from `grep -n` and `git diff`, so the marker does not cost more than the text.
//! - Results link to the files and directories they are about (`cove://` resources), so a client can read
//!   them without another call.

use std::future::Future;

use cove_core::code::{
    self, ContentKind, DiffDetail, DiffFile, DiffView, EntryKind, FileStatus, LastCommitsStatus, LineKind,
    LineRange, SearchStatus, Whitespace, resource_uri,
};
use cove_core::repos::{self, RepoRef};
use cove_core::{Access, Cursor, PageRequest, Scope, ScopeCategory, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ResourceLink;
use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Truncation, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];

/// Room kept free in the output budget for what is added after a result was measured (the hint, the
/// truncation marker).
const SLACK: usize = 1536;
/// The bytes of file text one `read_file` call returns when `max_bytes` is not given, and at most.
const DEFAULT_FILE_BYTES: u32 = 12 * 1024;
const MAX_FILE_BYTES: u32 = 16 * 1024;
/// Search: the bytes of matching lines, by default and at most.
const DEFAULT_SEARCH_BYTES: u32 = 12 * 1024;
/// Search: matches by default and at most.
const DEFAULT_SEARCH_MATCHES: u32 = 30;
/// Blame: lines by default and at most.
const DEFAULT_BLAME_LINES: usize = 100;
const MAX_BLAME_LINES: usize = 300;
/// The longest commit message `get_commit` returns, in bytes.
const MESSAGE_BYTES: usize = 8 * 1024;
/// Resource links a result carries at most.
const MAX_LINKS: usize = 5;

/// `list_branches`.
pub const LIST_BRANCHES: ToolSpec = ToolSpec {
    name: "list_branches",
    title: "List branches",
    description: "List the branches of a repository you may read, by name, with the tip commit. Filter by name with `query`; `divergence` adds how far each is ahead of and behind the default branch. Use list_commits for a branch's history.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_tags`.
pub const LIST_TAGS: ToolSpec = ToolSpec {
    name: "list_tags",
    title: "List tags",
    description: "List the tags of a repository you may read, by name, with the commit each leads to (annotated tags are peeled). Filter by name with `query`.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_directory`.
pub const LIST_DIRECTORY: ToolSpec = ToolSpec {
    name: "list_directory",
    title: "List a directory",
    description: "List one directory of a repository at a revision: directories first, then files, with sizes. Start at the root (empty `path`) and go down; `last_commits` adds the commit that last changed each entry. To find a file by name use find_files; to read one use read_file.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `find_files`.
pub const FIND_FILES: ToolSpec = ToolSpec {
    name: "find_files",
    title: "Find files by name",
    description: "Find files by a fuzzy match on their path (the characters of `query` in order, any case), best match first. Narrow with `under` in a large repository. To search file contents use search_code.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `read_file`.
pub const READ_FILE: ToolSpec = ToolSpec {
    name: "read_file",
    title: "Read a file",
    description: "Read a text file at a revision, at most 12 KiB per call. Use `start_line` and `end_line` for a range; when the file goes on, the result has `next_line`. Binary files, links and submodules are described, not shown. The file is also linked as a resource.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `search_code`.
pub const SEARCH_CODE: ToolSpec = ToolSpec {
    name: "search_code",
    title: "Search code",
    description: "Search the file contents of a repository at a revision for a text or a regular expression. Matches come per file as `line:text` (context lines as `line-text`). Narrow with `under`, `include` and `exclude` globs; when more exists the result has `next_cursor`. Without `repository` it searches the code index of the default branches of every repository you may see (when the instance has it on): plain text of at least 3 characters, with `owner`, `language` and `path` filters. To find files by name use find_files.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_commits`.
pub const LIST_COMMITS: ToolSpec = ToolSpec {
    name: "list_commits",
    title: "List commits",
    description: "List the commits reachable from a revision, newest first, optionally only those that touched `path` (with `follow` across renames) or match `author` or `message`. `with_total` adds the number of commits. Read one commit with get_commit, its changes with get_diff.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_commit`.
pub const GET_COMMIT: ToolSpec = ToolSpec {
    name: "get_commit",
    title: "Get a commit",
    description: "Get one commit: message, author, parents and optionally the branches and tags that contain it. The changes are in get_diff.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_diff`.
pub const GET_DIFF: ToolSpec = ToolSpec {
    name: "get_diff",
    title: "Get the changes of a commit",
    description: "Show what a commit changed against its first parent. By default only statistics: totals and one entry per file with lines added and removed. Ask for `detail` patch with `paths` for the files you want to read; more files continue with `next_cursor`. To compare two refs use compare_refs.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `compare_refs`.
pub const COMPARE_REFS: ToolSpec = ToolSpec {
    name: "compare_refs",
    title: "Compare two revisions",
    description: "Compare `base` with `head` (default: the default branch): how far apart they are, the commits of head that base lacks, and the changes (statistics by default, patches with `detail` patch and `paths`). Three-dot mode (the default) shows what head did since it left base.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `blame_file`.
pub const BLAME_FILE: ToolSpec = ToolSpec {
    name: "blame_file",
    title: "Blame a file",
    description: "Show which commit last changed each line of a file, for a range of at most 300 lines (100 by default). The lines come in hunks of one commit; `next_line` continues. Follows renames. To see the history of a whole file use list_commits with `path`.",
    toolset: "code",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_BRANCHES, list_branches)
        .add(LIST_TAGS, list_tags)
        .add(LIST_DIRECTORY, list_directory)
        .add(FIND_FILES, find_files)
        .add(READ_FILE, read_file)
        .add(SEARCH_CODE, search_code)
        .add(LIST_COMMITS, list_commits)
        .add(GET_COMMIT, get_commit)
        .add(GET_DIFF, get_diff)
        .add(COMPARE_REFS, compare_refs)
        .add(BLAME_FILE, blame_file);
}

// ---------------------------------------------------------------------------------------------------
// Shared pieces

/// Gives the errors of the code services a message that says what to do next, and the tools' own names
/// for their arguments.
pub(crate) fn explain(error: impl Into<ToolError>) -> ToolError {
    let error: ToolError = error.into();
    let error = error.rename_field("revision", "rev");
    let Some(first) = error.fields().first() else {
        return error;
    };
    let message = match (&*first.field, first.code) {
        ("rev", "unknown") => {
            "No such revision. List the branches with list_branches or the tags with list_tags, or pass a commit id."
        }
        ("path", "unknown") => {
            "No such path at this revision. Use list_directory or find_files to see what exists."
        }
        ("path", "not_a_file") => "The path is a directory or a submodule. Use list_directory to list it.",
        ("path", "not_a_directory") => "The path is a file. Use read_file to read it.",
        ("path", "too_large") => "The file is too large to blame. Use read_file with a range instead.",
        ("cursor", "invalid") => {
            "The cursor does not belong to this request. Pass next_cursor of the previous page, with the same other arguments."
        }
        _ => return error,
    };
    error.with_message(message)
}

/// A repository's `owner/name`: as given, or looked up for an id.
pub(crate) async fn full_name(call: &ToolCall, repo: &RepoRef) -> Result<String, ToolError> {
    match repo {
        RepoRef::Name { owner, name } => Ok(format!("{owner}/{name}")),
        RepoRef::Id(_) => repos::get_repository(call.ctx(), call.actor(), repo.clone())
            .await
            .map(|repo| repo.full_name)
            .map_err(ToolError::from),
    }
}

/// An RFC 3339 time from Unix seconds.
pub(crate) fn time(seconds: Option<i64>) -> Option<String> {
    seconds.map(|s| Timestamp::from_unix_millis(s.saturating_mul(1000)).to_string())
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Runs `fetch(size)` and, when the serialized result is over the tool's output budget, again with a
/// smaller `size` (a page size, a number of bytes), at most three more times. Returns the value and
/// whether it was asked for again, so the caller can mark the result `truncated`.
pub(crate) async fn fit<T, F, Fut>(
    call: &ToolCall,
    size: u32,
    floor: u32,
    fetch: F,
) -> Result<(T, bool), ToolError>
where
    T: Serialize,
    F: Fn(u32) -> Fut,
    Fut: Future<Output = Result<T, ToolError>>,
{
    let target = call.budget().bytes().saturating_sub(SLACK).max(1);
    let floor = floor.max(1);
    let mut size = size.max(floor);
    for attempt in 0..4 {
        let value = fetch(size).await?;
        let bytes = serde_json::to_vec(&value)
            .map_err(|_| ToolError::internal())?
            .len();
        if bytes <= target || size <= floor || attempt == 3 {
            return Ok((value, attempt > 0));
        }
        let scaled = u32::try_from(u64::from(size) * target as u64 / bytes as u64).unwrap_or(1);
        size = scaled.clamp(floor, size.saturating_sub(1).max(floor));
    }
    unreachable!("the loop returns on its last attempt")
}

pub(crate) fn truncated(shrunk: bool) -> Option<Truncation> {
    shrunk.then(Truncation::page)
}

/// A link to a file or directory of the repository at `commit`.
fn link(repository: &str, commit: &str, path: &str, directory: bool) -> Option<ResourceLink> {
    let (owner, name) = repository.split_once('/')?;
    let last = path.rsplit('/').next().filter(|last| !last.is_empty());
    Some(ResourceLink {
        uri: resource_uri(owner, name, Some(commit), path),
        name: last.map_or_else(|| repository.to_owned(), str::to_owned),
        description: None,
        mime_type: directory.then(|| "inode/directory".to_owned()),
    })
}

/// A revision as a result names it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RevisionView {
    /// The revision as it was asked for (`HEAD` when none was).
    pub name: String,
    /// The commit it is (full id); pass it as `rev` to keep reading the same state.
    pub commit: String,
}

impl From<code::ResolvedRevision> for RevisionView {
    fn from(revision: code::ResolvedRevision) -> RevisionView {
        RevisionView {
            name: revision.name,
            commit: revision.commit,
        }
    }
}

/// What a path is.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KindView {
    File,
    Executable,
    Directory,
    Symlink,
    Submodule,
}

impl From<EntryKind> for KindView {
    fn from(kind: EntryKind) -> KindView {
        match kind {
            EntryKind::File => KindView::File,
            EntryKind::Executable => KindView::Executable,
            EntryKind::Directory => KindView::Directory,
            EntryKind::Symlink => KindView::Symlink,
            EntryKind::Submodule => KindView::Submodule,
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// list_branches, list_tags

/// Input of `list_branches`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListBranchesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Only branches whose name contains this text.
    #[serde(default)]
    pub query: Option<String>,
    /// Add how many commits each branch is ahead of and behind the default branch.
    #[serde(default)]
    pub divergence: bool,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most branches on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A branch.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BranchView {
    /// The name (`feature/x`).
    pub name: String,
    /// The tip commit (full id).
    pub commit: String,
    /// The default branch of the repository.
    #[serde(skip_serializing_if = "is_false")]
    pub is_default: bool,
    /// When the tip was committed (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    /// The first line of the tip's message.
    pub summary: Untrusted,
    /// The tip's author.
    pub author: Untrusted,
    /// Commits the branch has that the default branch has not; with `divergence`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u64>,
    /// Commits the default branch has that the branch has not; with `divergence`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
    /// The combined commit status of the tip: `pending`, `success` or `failure`; absent when nothing was
    /// reported for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
}

impl From<code::Branch> for BranchView {
    fn from(branch: code::Branch) -> BranchView {
        BranchView {
            name: branch.name,
            commit: branch.commit,
            is_default: branch.is_default,
            committed_at: time(branch.commit_time),
            summary: Untrusted::new(branch.summary),
            author: Untrusted::new(branch.author),
            ahead: branch.divergence.map(|d| d.ahead),
            behind: branch.divergence.map(|d| d.behind),
            status: branch.status.map(|s| s.state.as_str()),
        }
    }
}

async fn list_branches(call: ToolCall, input: ListBranchesInput) -> Result<Listing<BranchView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| {
            code::list_branches(
                call.ctx(),
                call.actor(),
                code::ListBranches {
                    repo: repo.clone(),
                    query: input.query.clone(),
                    divergence: input.divergence,
                    page,
                },
            )
        },
        BranchView::from,
    )
    .await
    .map_err(explain)
}

/// Input of `list_tags`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTagsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Only tags whose name contains this text.
    #[serde(default)]
    pub query: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most tags on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A tag.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TagView {
    /// The name (`v1.0`).
    pub name: String,
    /// The commit the tag leads to (full id).
    pub commit: String,
    /// The tag is annotated (has a message of its own).
    #[serde(skip_serializing_if = "is_false")]
    pub annotated: bool,
    /// When the commit was made (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    /// The first line of the commit's message.
    pub summary: Untrusted,
}

impl From<code::Tag> for TagView {
    fn from(tag: code::Tag) -> TagView {
        TagView {
            name: tag.name,
            commit: tag.commit,
            annotated: tag.tag_object.is_some(),
            committed_at: time(tag.commit_time),
            summary: Untrusted::new(tag.summary),
        }
    }
}

async fn list_tags(call: ToolCall, input: ListTagsInput) -> Result<Listing<TagView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| {
            code::list_tags(
                call.ctx(),
                call.actor(),
                code::ListTags {
                    repo: repo.clone(),
                    query: input.query.clone(),
                    divergence: false,
                    page,
                },
            )
        },
        TagView::from,
    )
    .await
    .map_err(explain)
}

// ---------------------------------------------------------------------------------------------------
// list_directory

/// Input of `list_directory`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListDirectoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    #[doc = "A branch, tag, commit id (4 or more hex digits) or full ref name; the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// The directory, `/`-separated from the root; empty or omitted for the root.
    #[serde(default)]
    pub path: Option<String>,
    /// Add the commit that last changed each entry (slower in large directories; entries it did not
    /// reach in time have none and `last_commits` says `incomplete`).
    #[serde(default)]
    pub last_commits: bool,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most entries on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// The commit that last changed an entry.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LastCommitView {
    /// The commit (full id).
    pub id: String,
    /// The first line of its message.
    pub summary: Untrusted,
    /// When it was made (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// One entry of a directory.
#[derive(Debug, Serialize, JsonSchema)]
pub struct EntryView {
    /// The name.
    pub name: String,
    /// The path from the root; pass it as `path` to list a directory or read a file.
    pub path: String,
    /// What it is.
    pub kind: KindView,
    /// The size in bytes (files and links).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The commit that last changed it, when asked for and found in time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_commit: Option<LastCommitView>,
}

/// A directory.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DirectoryOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The state read.
    pub revision: RevisionView,
    /// The directory's path; empty for the root.
    pub path: String,
    /// How many entries the directory has in all.
    pub total_entries: usize,
    /// Whether the last commits are all there; only with `last_commits`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_commits: Option<LastCommitsView>,
    /// The entries of this page: directories first, then the rest, by name.
    pub entries: Vec<EntryView>,
    /// Pass this as `cursor` to get the next page. Absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Present when the page is shorter than asked because of the output budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncation>,
    /// How to get more, when there is more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Whether the last commits of a listing are complete.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LastCommitsView {
    Complete,
    Incomplete,
}

impl ToolOutput for DirectoryOutput {
    fn links(&self) -> Vec<ResourceLink> {
        link(&self.repository, &self.revision.commit, &self.path, true)
            .into_iter()
            .collect()
    }
}

async fn list_directory(call: ToolCall, input: ListDirectoryInput) -> Result<DirectoryOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let (directory, shrunk) = fit(&call, input.limit.unwrap_or(50), 1, |limit| {
        let service = code::ListDirectory {
            repo: repo.clone(),
            rev: input.rev.clone(),
            path: input.path.clone().unwrap_or_default(),
            last_commits: input.last_commits,
            page: PageRequest {
                cursor: input.cursor.clone().map(Cursor::from),
                limit: Some(limit),
            },
        };
        async {
            let directory = code::list_directory(call.ctx(), call.actor(), service)
                .await
                .map_err(explain)?;
            Ok(directory)
        }
    })
    .await?;
    let repository = full_name(&call, &repo).await?;
    let more = directory.entries.next_cursor.is_some();
    Ok(DirectoryOutput {
        repository,
        revision: directory.revision.into(),
        path: directory.path,
        total_entries: directory.total_entries,
        last_commits: match directory.last_commits {
            LastCommitsStatus::NotRequested => None,
            LastCommitsStatus::Complete => Some(LastCommitsView::Complete),
            LastCommitsStatus::Incomplete => Some(LastCommitsView::Incomplete),
        },
        entries: directory
            .entries
            .items
            .into_iter()
            .map(|entry| EntryView {
                name: entry.name,
                path: entry.path,
                kind: entry.kind.into(),
                size: entry.size,
                last_commit: entry.last_commit.map(|c| LastCommitView {
                    id: c.id,
                    summary: Untrusted::new(c.summary),
                    at: time(c.time),
                }),
            })
            .collect(),
        next_cursor: directory.entries.next_cursor.map(|c| c.as_str().to_owned()),
        truncated: truncated(shrunk),
        hint: more.then(|| "The directory has more entries: pass next_cursor as cursor.".to_owned()),
    })
}

// ---------------------------------------------------------------------------------------------------
// find_files

/// Input of `find_files`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindFilesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// What to look for: its characters must appear in order in the path, in any case (`rdme` finds
    /// `README.md`).
    pub query: String,
    #[doc = "A branch, tag, commit id (4 or more hex digits) or full ref name; the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// Look only below this directory.
    #[serde(default)]
    pub under: Option<String>,
    /// The most results, 1 to 100; 20 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A file found.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FoundFileView {
    /// The path from the root.
    pub path: String,
    /// What it is.
    pub kind: KindView,
}

/// The result of `find_files`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FindFilesOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The state searched.
    pub revision: RevisionView,
    /// The best matches, best first.
    pub matches: Vec<FoundFileView>,
    /// The search stopped before it saw every path, so better matches may exist.
    #[serde(skip_serializing_if = "is_false")]
    pub incomplete: bool,
    /// How to get better results, when the search was incomplete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ToolOutput for FindFilesOutput {
    fn links(&self) -> Vec<ResourceLink> {
        self.matches
            .iter()
            .filter(|m| matches!(m.kind, KindView::File | KindView::Executable))
            .take(MAX_LINKS)
            .filter_map(|m| link(&self.repository, &self.revision.commit, &m.path, false))
            .collect()
    }
}

async fn find_files(call: ToolCall, input: FindFilesInput) -> Result<FindFilesOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let found = code::find_files(
        call.ctx(),
        call.actor(),
        code::FindFiles {
            repo: repo.clone(),
            rev: input.rev,
            query: input.query,
            under: input.under,
            limit: input.limit,
        },
    )
    .await
    .map_err(explain)?;
    Ok(FindFilesOutput {
        repository: full_name(&call, &repo).await?,
        revision: found.revision.into(),
        matches: found
            .matches
            .into_iter()
            .map(|m| FoundFileView {
                path: m.path,
                kind: m.kind.into(),
            })
            .collect(),
        incomplete: found.truncated,
        hint: found.truncated.then(|| {
            "The search stopped before it saw every path in this large repository: narrow it with `under` or a more specific query.".to_owned()
        }),
    })
}

// ---------------------------------------------------------------------------------------------------
// read_file

/// Input of `read_file`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadFileInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The file, `/`-separated from the root.
    pub path: String,
    #[doc = "A branch, tag, commit id (4 or more hex digits) or full ref name; the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// The first line to read (1-based); the start of the file when omitted.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub start_line: Option<u32>,
    /// The last line to read; as many as fit when omitted.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub end_line: Option<u32>,
    /// The most bytes of text to return, 1 to 16384; 12288 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 16384))]
    pub max_bytes: Option<u32>,
}

/// What a file is.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentKindView {
    Text,
    Binary,
    Symlink,
    Submodule,
    LfsPointer,
}

/// A file read.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FileOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The state read.
    pub revision: RevisionView,
    /// The path read.
    pub path: String,
    /// `text` has `content`; the other kinds are described by the fields below.
    pub kind: ContentKindView,
    /// The size of the file in bytes.
    pub size: u64,
    /// The text of the lines returned (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Untrusted>,
    /// The first line returned (1-based); with `content`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// The last line returned; with `content`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    /// The number of lines of the file, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_lines: Option<u32>,
    /// The file continues after the lines returned: its first line is `next_line`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_line: Option<u32>,
    /// Where a symbolic link points (user content); for `symlink`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<Untrusted>,
    /// The commit of a submodule (in the other repository); for `submodule`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submodule_commit: Option<String>,
    /// The object id and size of the real file on the LFS server; for `lfs_pointer`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lfs: Option<LfsView>,
    /// How to get the rest, or what to do with a file that is not text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The LFS object a pointer file names.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LfsView {
    /// The object id.
    pub oid: String,
    /// The size of the object in bytes.
    pub size: u64,
    /// The repository holds the object: `content` is then the real file, not the pointer.
    pub available: bool,
}

impl ToolOutput for FileOutput {
    fn links(&self) -> Vec<ResourceLink> {
        link(&self.repository, &self.revision.commit, &self.path, false)
            .into_iter()
            .collect()
    }
}

async fn read_file(call: ToolCall, input: ReadFileInput) -> Result<FileOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let lines = match (input.start_line, input.end_line) {
        (None, None) => None,
        (start, end) => Some(LineRange {
            start: start.unwrap_or(1),
            end,
        }),
    };
    let asked = input.max_bytes.unwrap_or(DEFAULT_FILE_BYTES).min(MAX_FILE_BYTES);
    let (content, _) = fit(&call, asked, asked.min(256), |max_bytes| {
        let service = code::ReadFile {
            repo: repo.clone(),
            rev: input.rev.clone(),
            path: input.path.clone(),
            lines,
            max_bytes: Some(u64::from(max_bytes)),
        };
        async {
            let file = code::read_file(call.ctx(), call.actor(), service)
                .await
                .map_err(|e| explain(e).rename_field("lines", "start_line"))?;
            Ok(file)
        }
    })
    .await?;
    let repository = full_name(&call, &repo).await?;
    let hint = match content.kind {
        ContentKind::Text => content.next_line.map(|line| {
            format!(
                "The file continues: call again with start_line {line} (and an end_line for a bounded range)."
            )
        }),
        ContentKind::Binary => Some(
            "Binary file: no text to show. Its bytes can be read through the linked resource.".to_owned(),
        ),
        ContentKind::LfsPointer => {
            Some("An LFS pointer: the content is on an LFS server, not in this repository.".to_owned())
        }
        ContentKind::Submodule | ContentKind::Symlink => None,
    };
    let text = matches!(content.kind, ContentKind::Text);
    Ok(FileOutput {
        repository,
        revision: content.revision.into(),
        path: content.path,
        kind: match content.kind {
            ContentKind::Text => ContentKindView::Text,
            ContentKind::Binary => ContentKindView::Binary,
            ContentKind::Symlink => ContentKindView::Symlink,
            ContentKind::Submodule => ContentKindView::Submodule,
            ContentKind::LfsPointer => ContentKindView::LfsPointer,
        },
        size: content.size,
        content: content.text.filter(|_| text).map(Untrusted::new),
        start_line: text.then_some(content.start_line),
        end_line: text.then_some(content.end_line),
        total_lines: content.total_lines,
        next_line: content.next_line,
        symlink_target: content.symlink_target.as_deref().map(Untrusted::new),
        submodule_commit: matches!(content.kind, ContentKind::Submodule).then(|| content.id.clone()),
        lfs: content.lfs.map(|l| LfsView {
            oid: l.oid,
            size: l.size,
            available: l.available,
        }),
        hint,
    })
}

// ---------------------------------------------------------------------------------------------------
// search_code

/// How the query of `search_code` is read.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchModeArg {
    // Plain text.
    #[default]
    Text,
    // A regular expression (Rust regex syntax: no look-around, no back-references).
    Regex,
}

/// Input of `search_code`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchCodeInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`. Omit it to search the code
    /// index of all repositories you may see (default branches only).
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// What to search for: one line of at most 1,024 bytes (across repositories: 3 to 200 characters of
    /// plain text).
    pub query: String,
    /// Across repositories only: only repositories of this user or organization.
    #[serde(default)]
    pub owner: Option<String>,
    /// Across repositories only: only files of this language (`rust`, `python`, ...).
    #[serde(default)]
    pub language: Option<String>,
    /// Across repositories only: only files whose path contains this text.
    #[serde(default)]
    pub path: Option<String>,
    #[doc = "A branch, tag, commit id (4 or more hex digits) or full ref name; the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// Plain `text` (the default) or a `regex`.
    #[serde(default)]
    pub mode: SearchModeArg,
    /// Match the case exactly; off by default.
    #[serde(default)]
    pub case_sensitive: bool,
    /// Match whole words only.
    #[serde(default)]
    pub whole_word: bool,
    /// Search only below this directory.
    #[serde(default)]
    pub under: Option<String>,
    /// Only files that match one of these globs (`*.rs` at any depth, `src/**/*.rs` below `under`).
    #[serde(default)]
    pub include: Vec<String>,
    /// Skip files that match one of these globs.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Lines of context before and after each match, 0 to 10; none when omitted.
    #[serde(default)]
    #[schemars(range(min = 0, max = 10))]
    pub context: Option<u32>,
    /// The most matches, 1 to 100; 30 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub max_matches: Option<u32>,
    /// The next_cursor of the previous result, to continue the search; omit to start.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Why a search ended.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatusView {
    Complete,
    MatchLimit,
    FileLimit,
    ByteLimit,
    TimeBudget,
}

/// The matches in one file.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchFileView {
    /// `owner/name` of the repository; only in a search across repositories.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The path.
    pub path: String,
    /// How many matches the file has in this result.
    pub matches: usize,
    /// The lines (user content), one per line as `line:text` for a match and `line-text` for context.
    pub snippet: Untrusted,
}

/// The result of `search_code`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchOutput {
    /// The repository (`owner/name`); absent in a search across repositories.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The state searched; absent in a search across repositories (the index holds default branches).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<RevisionView>,
    /// Matches in all files of this result.
    pub matches: usize,
    /// The files with matches.
    pub files: Vec<SearchFileView>,
    /// Binary files that contain the query (not shown).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub binary_files: Vec<String>,
    /// Why the search ended; anything but `complete` means more may exist.
    pub status: SearchStatusView,
    /// Pass this as `cursor` to continue the search. Absent when it is done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Present when the result is shorter than asked because of the output budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncation>,
    /// How to get more or better results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ToolOutput for SearchOutput {
    fn links(&self) -> Vec<ResourceLink> {
        let (Some(repository), Some(revision)) = (&self.repository, &self.revision) else {
            return Vec::new();
        };
        self.files
            .iter()
            .take(MAX_LINKS)
            .filter_map(|f| link(repository, &revision.commit, &f.path, false))
            .collect()
    }
}

async fn search_code(call: ToolCall, input: SearchCodeInput) -> Result<SearchOutput, ToolError> {
    let Some(repository) = input.repository.clone() else {
        return search_index(call, input).await;
    };
    let repo = RepoRef::from(repository);
    let mode = match input.mode {
        SearchModeArg::Text => code::SearchMode::Fixed,
        SearchModeArg::Regex => code::SearchMode::Regex,
    };
    let (results, shrunk) = fit(&call, DEFAULT_SEARCH_BYTES, 512, |max_bytes| {
        let service = code::SearchCode {
            repo: repo.clone(),
            rev: input.rev.clone(),
            query: input.query.clone(),
            mode,
            case_sensitive: input.case_sensitive,
            whole_word: input.whole_word,
            under: input.under.clone(),
            include: input.include.clone(),
            exclude: input.exclude.clone(),
            context: input.context,
            max_matches: Some(input.max_matches.unwrap_or(DEFAULT_SEARCH_MATCHES).min(100)),
            max_files: None,
            max_bytes: Some(max_bytes),
            cursor: input.cursor.clone().map(Cursor::from),
        };
        async {
            let results = code::search_code(call.ctx(), call.actor(), service)
                .await
                .map_err(explain)?;
            Ok(search_output(results))
        }
    })
    .await?;
    let SearchOutput {
        revision,
        matches,
        files,
        binary_files,
        status,
        next_cursor,
        ..
    } = results;
    let hint = match (&next_cursor, status) {
        (Some(_), _) => Some(
            "More results exist: pass next_cursor as cursor to continue, or narrow the search with `under`, `include`, `exclude` or a more specific query.".to_owned(),
        ),
        (None, SearchStatusView::Complete) => None,
        (None, _) => Some(
            "The search stopped early: narrow it with `under`, `include`, `exclude` or a more specific query.".to_owned(),
        ),
    };
    Ok(SearchOutput {
        repository: Some(full_name(&call, &repo).await?),
        revision,
        matches,
        files,
        binary_files,
        status,
        next_cursor,
        truncated: truncated(shrunk),
        hint,
    })
}

/// `search_code` without a repository: the code index of all repositories the caller may read (E16.2).
async fn search_index(call: ToolCall, input: SearchCodeInput) -> Result<SearchOutput, ToolError> {
    use cove_core::search::index::{self, CodeHit, CodeIndexSearch};
    // Options of the search in one repository that the index cannot honour are refused, not ignored.
    let unsupported = [
        ("rev", input.rev.is_some()),
        ("mode", matches!(input.mode, SearchModeArg::Regex)),
        ("case_sensitive", input.case_sensitive),
        ("whole_word", input.whole_word),
        ("under", input.under.is_some()),
        ("include", !input.include.is_empty()),
        ("exclude", !input.exclude.is_empty()),
        ("context", input.context.is_some()),
    ];
    if let Some((field, _)) = unsupported.iter().find(|(_, set)| *set) {
        return Err(cove_core::Error::invalid(*field, cove_core::codes::INVALID).into());
    }
    let search = CodeIndexSearch {
        query: input.query.clone(),
        repo: None,
        owner: input.owner.clone(),
        language: input.language.clone(),
        path: input.path.clone(),
    };
    let view = |hit: CodeHit| {
        let snippet = hit
            .lines
            .iter()
            .map(|line| {
                let cut = if line.truncated { " [line cut]" } else { "" };
                format!("{}:{}{cut}", line.number, line.text)
            })
            .collect::<Vec<_>>()
            .join("\n");
        SearchFileView {
            repository: Some(format!("{}/{}", hit.repository.owner, hit.repository.name)),
            path: hit.path,
            matches: hit.matching_lines,
            snippet: Untrusted::new(snippet),
        }
    };
    let limit = input
        .max_matches
        .map(|n| n.clamp(1, index::MAX_PAGE))
        .or(Some(20));
    let listing = call
        .page(
            input.cursor.clone(),
            limit,
            |page| index::search_code_index(call.ctx(), call.actor(), search.clone(), page),
            view,
        )
        .await?;
    let matches = listing.items.iter().map(|f| f.matches).sum();
    let status = if listing.next_cursor.is_some() {
        SearchStatusView::FileLimit
    } else {
        SearchStatusView::Complete
    };
    let hint = listing.next_cursor.as_ref().map(|_| {
        "More files match: pass next_cursor as cursor to continue, or narrow the search with `owner`, `language` or `path`."
            .to_owned()
    });
    Ok(SearchOutput {
        repository: None,
        revision: None,
        matches,
        files: listing.items,
        binary_files: Vec::new(),
        status,
        next_cursor: listing.next_cursor,
        truncated: listing.truncated,
        hint,
    })
}

/// The service's result as the tool's, without the repository name and the hints (added by the caller).
fn search_output(results: code::SearchResults) -> SearchOutput {
    SearchOutput {
        repository: None,
        revision: Some(results.revision.into()),
        matches: results.matches,
        files: results
            .files
            .into_iter()
            .map(|file| {
                let snippet = file
                    .lines
                    .iter()
                    .map(|line| {
                        let separator = if line.is_match { ':' } else { '-' };
                        let cut = if line.truncated { " [line cut]" } else { "" };
                        format!("{}{separator}{}{cut}", line.line, line.text)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                SearchFileView {
                    repository: None,
                    path: file.path,
                    matches: file.matches,
                    snippet: Untrusted::new(snippet),
                }
            })
            .collect(),
        binary_files: results.binary_files,
        status: match results.status {
            SearchStatus::Complete => SearchStatusView::Complete,
            SearchStatus::MatchLimit => SearchStatusView::MatchLimit,
            SearchStatus::FileLimit => SearchStatusView::FileLimit,
            SearchStatus::ByteLimit => SearchStatusView::ByteLimit,
            SearchStatus::TimeBudget => SearchStatusView::TimeBudget,
        },
        next_cursor: results.next_cursor.map(|c| c.as_str().to_owned()),
        truncated: None,
        hint: None,
    }
}

// ---------------------------------------------------------------------------------------------------
// list_commits, get_commit

/// Input of `list_commits`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListCommitsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    #[doc = "Where the history starts: a branch, tag, commit id or full ref name; the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// Leave out the history of these revisions (`main` lists what a branch added to main).
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Only commits that changed this file or directory.
    #[serde(default)]
    pub path: Option<String>,
    /// With a file `path`: follow it across renames.
    #[serde(default)]
    pub follow: bool,
    /// Only commits whose author name or email contains this text (any case).
    #[serde(default)]
    pub author: Option<String>,
    /// Only commits whose message contains this text (any case).
    #[serde(default)]
    pub message: Option<String>,
    /// Follow only the first parent of merges.
    #[serde(default)]
    pub first_parent: bool,
    /// Also return the number of commits (not with `author` or `message`); the first count of a large
    /// history can take a few seconds, later ones are cached.
    #[serde(default)]
    pub with_total: bool,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most commits on the page, 1 to 100; 20 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A commit in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitView {
    /// The commit id (full).
    pub id: String,
    /// The parents' ids; more than one is a merge.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<String>,
    /// The author's name.
    pub author: Untrusted,
    /// When it was authored (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authored_at: Option<String>,
    /// The first line of the message.
    pub summary: Untrusted,
}

impl From<code::Commit> for CommitView {
    fn from(commit: code::Commit) -> CommitView {
        CommitView {
            id: commit.id,
            parents: commit.parents,
            author: Untrusted::new(commit.author.name),
            authored_at: time(commit.author.time),
            summary: Untrusted::new(commit.summary),
        }
    }
}

/// The result of `list_commits`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitsOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The commit the history starts at (full id).
    pub start: String,
    /// The path the page ended following, when `follow` went through a rename.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The commits, newest first.
    pub commits: Vec<CommitView>,
    /// The number of commits in this history, with `with_total` when it could be counted in time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// Pass this as `cursor` to get the next page. Absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Present when the page is shorter than asked because of the output budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncation>,
    /// How to get more, when there is more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ToolOutput for CommitsOutput {}

async fn list_commits(call: ToolCall, input: ListCommitsInput) -> Result<CommitsOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let (list, shrunk) = fit(&call, input.limit.unwrap_or(20), 1, |limit| {
        let service = code::ListCommits {
            repo: repo.clone(),
            rev: input.rev.clone(),
            exclude: input.exclude.clone(),
            path: input.path.clone(),
            follow: input.follow,
            author: input.author.clone(),
            message: input.message.clone(),
            first_parent: input.first_parent,
            with_total: input.with_total,
            page: PageRequest {
                cursor: input.cursor.clone().map(Cursor::from),
                limit: Some(limit),
            },
        };
        async {
            code::list_commits(call.ctx(), call.actor(), service)
                .await
                .map_err(explain)
        }
    })
    .await?;
    let next_cursor = list.commits.next_cursor.map(|c| c.as_str().to_owned());
    Ok(CommitsOutput {
        repository: full_name(&call, &repo).await?,
        start: list.start,
        path: list.path,
        commits: list.commits.items.into_iter().map(CommitView::from).collect(),
        total: list.total.map(|t| t.count),
        hint: next_cursor
            .is_some()
            .then(|| "The history goes on: pass next_cursor as cursor.".to_owned()),
        next_cursor,
        truncated: truncated(shrunk),
    })
}

/// Input of `get_commit`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetCommitInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    #[doc = "The commit: a commit id (4 or more hex digits), a branch, a tag or a full ref name; the tip of the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// Also list the branches and tags that contain the commit (at most 20).
    #[serde(default)]
    pub containing: bool,
}

/// A parent of a commit.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ParentView {
    /// The commit id (full).
    pub id: String,
    /// The first line of its message.
    pub summary: Untrusted,
}

/// A branch or tag.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RefView {
    /// `branch` or `tag`.
    pub kind: &'static str,
    /// The short name.
    pub name: String,
}

/// A commit.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The commit id (full).
    pub id: String,
    /// The id of the commit's root tree.
    pub tree: String,
    /// The parents; none for a root commit.
    pub parents: Vec<ParentView>,
    /// The author's name.
    pub author: Untrusted,
    /// When it was authored (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authored_at: Option<String>,
    /// The committer's name.
    pub committer: Untrusted,
    /// When it was committed (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    /// The whole message (cut at 8 KiB; `total_bytes` then says the size).
    pub message: Untrusted,
    /// The branches and tags that contain the commit, when asked for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub containing: Vec<RefView>,
    /// The list of `containing` stopped at a limit; more may exist.
    #[serde(skip_serializing_if = "is_false")]
    pub containing_incomplete: bool,
    /// The combined commit status: `pending`, `success` or `failure`; absent when nothing was reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    /// Whether the commit is signed and the signature verified (see verify_signatures).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<crate::tools::signing::SignatureView>,
    /// What to call next.
    pub hint: String,
}

impl ToolOutput for CommitOutput {
    fn links(&self) -> Vec<ResourceLink> {
        link(&self.repository, &self.id, "", true).into_iter().collect()
    }
}

async fn get_commit(call: ToolCall, input: GetCommitInput) -> Result<CommitOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let details = code::get_commit(
        call.ctx(),
        call.actor(),
        code::GetCommit {
            repo: repo.clone(),
            rev: input.rev,
            containing: input.containing,
        },
    )
    .await
    .map_err(explain)?;
    let mut commit = details.commit;
    let commit_signature = commit.signature.take();
    let message = commit.message.unwrap_or_else(|| commit.summary.clone());
    Ok(CommitOutput {
        repository: full_name(&call, &repo).await?,
        hint: format!("get_diff with rev {} shows what it changed.", commit.id),
        id: commit.id,
        tree: commit.tree,
        parents: details
            .parents
            .into_iter()
            .map(|p| ParentView {
                id: p.id,
                summary: Untrusted::new(p.summary),
            })
            .collect(),
        author: Untrusted::new(commit.author.name),
        authored_at: time(commit.author.time),
        committer: Untrusted::new(commit.committer.name),
        committed_at: time(commit.committer.time),
        message: Untrusted::bounded(&message, MESSAGE_BYTES),
        containing: details
            .containing
            .into_iter()
            .map(|r| RefView {
                kind: match r.kind {
                    code::ContainingKind::Branch => "branch",
                    code::ContainingKind::Tag => "tag",
                },
                name: r.name,
            })
            .collect(),
        containing_incomplete: details.containing_truncated,
        status: details.status.map(|s| s.state.as_str()),
        signature: commit_signature.map(Into::into),
    })
}

// ---------------------------------------------------------------------------------------------------
// get_diff, compare_refs

/// How much of the changes to return.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DetailArg {
    // Per file: status and lines added and removed, no patches.
    #[default]
    Stats,
    // The patch of each file of the page.
    Patch,
}

/// Input of `get_diff`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetDiffInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    #[doc = "The commit: a commit id (4 or more hex digits), a branch, a tag or a full ref name; the tip of the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// For a merge commit: which parent to compare with, 1 for the first (the default).
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub parent: Option<u32>,
    /// `stats` (the default) or `patch`. Read statistics first, then ask for the patches of the files you
    /// need with `paths`.
    #[serde(default)]
    pub detail: DetailArg,
    /// Only these files or directories (at most 20).
    #[serde(default)]
    pub paths: Vec<String>,
    /// Ignore white space changes.
    #[serde(default)]
    pub ignore_whitespace: bool,
    /// Lines of context around each change, 0 to 25; 3 when omitted.
    #[serde(default)]
    #[schemars(range(min = 0, max = 25))]
    pub context: Option<u32>,
    /// The most files on the page, 1 to 100 (30 by default with `stats`, 10 with `patch`).
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub files: Option<u32>,
    /// With `patch`: the most diff lines on the page, 1 to 1000; 400 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 1000))]
    pub max_lines: Option<u32>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Which side of a comparison.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompareModeArg {
    // What head did since it left base (git diff base...head).
    #[default]
    ThreeDot,
    // The difference of the two trees (git diff base head).
    TwoDot,
}

/// Input of `compare_refs`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompareRefsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The base: a branch, tag, commit id or full ref name.
    pub base: String,
    /// The head: a branch, tag, commit id or full ref name; the default branch when omitted.
    #[serde(default)]
    pub head: Option<String>,
    /// `three_dot` (the default): what head did since it left base. `two_dot`: the difference between
    /// the two states.
    #[serde(default)]
    pub mode: CompareModeArg,
    /// `stats` (the default) or `patch`.
    #[serde(default)]
    pub detail: DetailArg,
    /// Only these files or directories (at most 20).
    #[serde(default)]
    pub paths: Vec<String>,
    /// Ignore white space changes.
    #[serde(default)]
    pub ignore_whitespace: bool,
    /// Lines of context around each change, 0 to 25; 3 when omitted.
    #[serde(default)]
    #[schemars(range(min = 0, max = 25))]
    pub context: Option<u32>,
    /// How many commits of head that base lacks to list, 0 to 50; 10 when omitted. list_commits with
    /// `rev` head and `exclude` base pages through all of them.
    #[serde(default)]
    #[schemars(range(min = 0, max = 50))]
    pub commits: Option<u32>,
    /// The most files on the page, 1 to 100 (30 by default with `stats`, 10 with `patch`).
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub files: Option<u32>,
    /// With `patch`: the most diff lines on the page, 1 to 1000; 400 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 1000))]
    pub max_lines: Option<u32>,
    /// The next_cursor of the previous page of the changes; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// What happened to a file.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatusView {
    Added,
    Deleted,
    Modified,
    TypeChanged,
    Renamed,
    Copied,
}

impl From<FileStatus> for StatusView {
    fn from(status: FileStatus) -> StatusView {
        match status {
            FileStatus::Added => StatusView::Added,
            FileStatus::Deleted => StatusView::Deleted,
            FileStatus::Modified => StatusView::Modified,
            FileStatus::TypeChanged => StatusView::TypeChanged,
            FileStatus::Renamed => StatusView::Renamed,
            FileStatus::Copied => StatusView::Copied,
        }
    }
}

/// One hunk of a patch.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HunkView {
    /// The position of the hunk in the file's list of hunks (0-based).
    pub index: usize,
    /// The hunk header: `@@ -old_start,old_lines +new_start,new_lines @@ heading`.
    pub header: String,
    /// The lines of the hunk (user content), as in a unified diff: a space, `+` or `-` in front of each
    /// line.
    pub patch: Untrusted,
    /// The hunk was cut at 1,000 lines.
    #[serde(skip_serializing_if = "is_false")]
    pub cut: bool,
}

/// One file of a diff.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiffFileView {
    /// The path (the new path of a rename).
    pub path: String,
    /// The old path of a rename or copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// What happened to the file.
    pub status: StatusView,
    /// How similar a renamed or copied file is to its source, in percent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similarity: Option<u32>,
    /// The mode before, when it changed (`100644`, `100755`, `120000`, `160000`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_mode: Option<String>,
    /// The mode after, when it changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_mode: Option<String>,
    /// A binary file: no lines, no patch.
    #[serde(skip_serializing_if = "is_false")]
    pub binary: bool,
    /// Lines added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insertions: Option<usize>,
    /// Lines removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<usize>,
    /// How many hunks the file has; with `patch`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hunk_count: Option<usize>,
    /// The hunks of this page, with `patch`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hunks: Vec<HunkView>,
    /// The first hunk shown, when the file's hunks continue from an earlier page.
    #[serde(skip_serializing_if = "is_zero")]
    pub first_hunk: usize,
    /// More hunks of this file follow on the next page.
    #[serde(skip_serializing_if = "is_false")]
    pub more_hunks: bool,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Totals over all files of a diff.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TotalsView {
    /// Files changed.
    pub files: usize,
    /// Lines added.
    pub insertions: usize,
    /// Lines removed.
    pub deletions: usize,
    /// Files added.
    pub added: usize,
    /// Files deleted.
    pub deleted: usize,
    /// Files modified.
    pub modified: usize,
    /// Files renamed.
    pub renamed: usize,
    /// Binary files.
    pub binary_files: usize,
    /// The counting ran out of time: the lines are those of the files counted so far.
    #[serde(skip_serializing_if = "is_false")]
    pub incomplete: bool,
}

/// The changes between two states.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DiffOutput {
    /// The state before (a commit id); absent when compared with the empty tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    /// The state after (a commit id).
    pub new: String,
    /// The common ancestor, in a three-dot comparison.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    /// Totals over all files; on the first page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub totals: Option<TotalsView>,
    /// The files of this page.
    pub files: Vec<DiffFileView>,
    /// Pass this as `cursor` to get the next page. Absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Present when the page is shorter than asked because of the output budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncation>,
    /// Renames were not fully detected: the repository has more changed files than the limit; this many
    /// would be needed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rename_limit_needed: Option<usize>,
    /// How to get more, or what to do next.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl DiffOutput {
    pub(crate) fn links(&self, repository: &str) -> Vec<ResourceLink> {
        self.files
            .iter()
            .filter(|f| !matches!(f.status, StatusView::Deleted))
            .take(MAX_LINKS)
            .filter_map(|f| link(repository, &self.new, &f.path, false))
            .collect()
    }
}

fn diff_file(file: DiffFile) -> DiffFileView {
    let modes_differ = file.old_mode != file.new_mode;
    DiffFileView {
        path: file.path,
        old_path: file.old_path,
        status: file.status.into(),
        similarity: file.similarity,
        old_mode: file.old_mode.filter(|_| modes_differ),
        new_mode: file.new_mode.filter(|_| modes_differ),
        binary: file.binary,
        insertions: file.insertions,
        deletions: file.deletions,
        hunk_count: file.hunk_count,
        hunks: file
            .hunks
            .unwrap_or_default()
            .into_iter()
            .map(|hunk| {
                let header = format!(
                    "@@ -{},{} +{},{} @@{}{}",
                    hunk.old_start,
                    hunk.old_lines,
                    hunk.new_start,
                    hunk.new_lines,
                    if hunk.heading.is_empty() { "" } else { " " },
                    hunk.heading
                );
                let patch = hunk
                    .lines
                    .iter()
                    .map(|line| {
                        let mark = match line.kind {
                            LineKind::Context => ' ',
                            LineKind::Addition => '+',
                            LineKind::Deletion => '-',
                            LineKind::NoNewline => '\\',
                        };
                        format!("{mark}{}", line.text)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                HunkView {
                    index: hunk.index,
                    header,
                    patch: Untrusted::new(patch),
                    cut: hunk.truncated,
                }
            })
            .collect(),
        first_hunk: file.first_hunk,
        more_hunks: file.hunks_truncated,
    }
}

pub(crate) fn diff_output(diff: code::Diff) -> DiffOutput {
    DiffOutput {
        old: diff.old,
        new: diff.new,
        merge_base: diff.merge_base,
        totals: diff.totals.map(|t| TotalsView {
            files: t.files,
            insertions: t.insertions,
            deletions: t.deletions,
            added: t.added,
            deleted: t.deleted,
            modified: t.modified,
            renamed: t.renamed,
            binary_files: t.binary_files,
            incomplete: !t.complete,
        }),
        next_cursor: diff.files.next_cursor.map(|c| c.as_str().to_owned()),
        files: diff.files.items.into_iter().map(diff_file).collect(),
        truncated: None,
        rename_limit_needed: diff.rename_limit_needed,
        hint: None,
    }
}

/// The options of a diff that both tools share.
pub(crate) struct DiffOptions {
    pub(crate) detail: DetailArg,
    pub(crate) paths: Vec<String>,
    pub(crate) ignore_whitespace: bool,
    pub(crate) context: Option<u32>,
    pub(crate) files: Option<u32>,
    pub(crate) max_lines: Option<u32>,
    pub(crate) cursor: Option<String>,
}

impl DiffOptions {
    /// The files per page the caller starts with.
    pub(crate) fn start_files(&self) -> u32 {
        self.files.unwrap_or(match self.detail {
            DetailArg::Stats => 30,
            DetailArg::Patch => 10,
        })
    }

    /// The service's view for a page of `files` files; the lines scale with the files so a smaller page
    /// is smaller in both.
    pub(crate) fn view(&self, files: u32) -> DiffView {
        let start = self.start_files().max(1);
        let lines = self.max_lines.unwrap_or(400);
        DiffView {
            paths: self.paths.clone(),
            renames: true,
            copies: false,
            whitespace: if self.ignore_whitespace {
                Whitespace::IgnoreAll
            } else {
                Whitespace::Exact
            },
            ignore_blank_lines: false,
            context: self.context,
            detail: match self.detail {
                DetailArg::Stats => DiffDetail::Stats,
                DetailArg::Patch => DiffDetail::Hunks,
            },
            files: Some(files),
            max_lines: Some(
                u32::try_from(u64::from(lines) * u64::from(files) / u64::from(start))
                    .unwrap_or(lines)
                    .max(20),
            ),
            totals: self.cursor.is_none(),
            cursor: self.cursor.clone().map(Cursor::from),
        }
    }

    /// The hint that goes with a page of a diff.
    pub(crate) fn hint(&self, output: &DiffOutput) -> Option<String> {
        match (&output.next_cursor, self.detail) {
            (Some(_), DetailArg::Stats) => Some(
                "More files follow: pass next_cursor as cursor. For the patch of a file call again with detail patch and its path in `paths`.".to_owned(),
            ),
            (Some(_), DetailArg::Patch) => Some(
                "More follows: pass next_cursor as cursor to continue with the next hunks and files, or narrow with `paths`.".to_owned(),
            ),
            (None, DetailArg::Stats) if !output.files.is_empty() => Some(
                "These are statistics. For the patch of a file call again with detail patch and its path in `paths`.".to_owned(),
            ),
            (None, _) => None,
        }
    }
}

/// Output of `get_diff`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitDiffOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The changes.
    #[serde(flatten)]
    pub diff: DiffOutput,
}

impl ToolOutput for CommitDiffOutput {
    fn links(&self) -> Vec<ResourceLink> {
        self.diff.links(&self.repository)
    }
}

async fn get_diff(call: ToolCall, input: GetDiffInput) -> Result<CommitDiffOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let options = DiffOptions {
        detail: input.detail,
        paths: input.paths,
        ignore_whitespace: input.ignore_whitespace,
        context: input.context,
        files: input.files,
        max_lines: input.max_lines,
        cursor: input.cursor,
    };
    let parent = input.parent.map(|p| p.saturating_sub(1) as usize);
    let (mut diff, shrunk) = fit(&call, options.start_files(), 1, |files| {
        let service = code::GetDiff {
            repo: repo.clone(),
            rev: input.rev.clone(),
            parent,
            view: options.view(files),
        };
        async {
            let diff = code::get_diff(call.ctx(), call.actor(), service)
                .await
                .map_err(explain)?;
            Ok(diff_output(diff))
        }
    })
    .await?;
    diff.truncated = truncated(shrunk);
    diff.hint = options.hint(&diff);
    Ok(CommitDiffOutput {
        repository: full_name(&call, &repo).await?,
        diff,
    })
}

/// Output of `compare_refs`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CompareOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The base as resolved.
    pub base: RevisionView,
    /// The head as resolved.
    pub head: RevisionView,
    /// How the two were compared.
    pub mode: CompareModeArg,
    /// Commits of head that base lacks, when counted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u64>,
    /// Commits of base that head lacks, when counted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
    /// The newest commits of head that base lacks (first page of the changes only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<CommitView>,
    /// There are more such commits than listed: use list_commits with `rev` head and `exclude` base.
    #[serde(skip_serializing_if = "is_false")]
    pub more_commits: bool,
    /// The changes.
    #[serde(flatten)]
    pub diff: DiffOutput,
}

impl ToolOutput for CompareOutput {
    fn links(&self) -> Vec<ResourceLink> {
        self.diff.links(&self.repository)
    }
}

async fn compare_refs(call: ToolCall, input: CompareRefsInput) -> Result<CompareOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let options = DiffOptions {
        detail: input.detail,
        paths: input.paths,
        ignore_whitespace: input.ignore_whitespace,
        context: input.context,
        files: input.files,
        max_lines: input.max_lines,
        cursor: input.cursor,
    };
    let mode = input.mode;
    let (mut output, shrunk) = fit(&call, options.start_files(), 1, |files| {
        let service = code::Compare {
            repo: repo.clone(),
            base: input.base.clone(),
            head: input.head.clone(),
            mode: match mode {
                CompareModeArg::ThreeDot => code::CompareMode::ThreeDot,
                CompareModeArg::TwoDot => code::CompareMode::TwoDot,
            },
            view: options.view(files),
            commits: Some(input.commits.unwrap_or(10).min(50)),
            with_counts: true,
        };
        async {
            let comparison = code::compare(call.ctx(), call.actor(), service)
                .await
                .map_err(|e| explain(e).rename_field("revision", "base"))?;
            Ok(CompareOutput {
                repository: String::new(),
                base: comparison.base.into(),
                head: comparison.head.into(),
                mode,
                ahead: comparison.ahead,
                behind: comparison.behind,
                more_commits: comparison.commits.next_cursor.is_some(),
                commits: comparison
                    .commits
                    .items
                    .into_iter()
                    .map(CommitView::from)
                    .collect(),
                diff: diff_output(comparison.diff),
            })
        }
    })
    .await?;
    output.repository = full_name(&call, &repo).await?;
    output.diff.truncated = truncated(shrunk);
    output.diff.hint = options.hint(&output.diff);
    Ok(output)
}

// ---------------------------------------------------------------------------------------------------
// blame_file

/// Input of `blame_file`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlameFileInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The file, `/`-separated from the root.
    pub path: String,
    #[doc = "A branch, tag, commit id (4 or more hex digits) or full ref name; the default branch when omitted."]
    #[serde(default)]
    pub rev: Option<String>,
    /// The first line (1-based); 1 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub start_line: Option<u32>,
    /// The last line; 100 lines from the start when omitted, at most 300.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub end_line: Option<u32>,
    /// Commits to skip when blaming (formatting commits): up to 100 ids.
    #[serde(default)]
    pub ignore_revs: Vec<String>,
    /// Ignore white space changes.
    #[serde(default)]
    pub ignore_whitespace: bool,
}

/// A run of lines last changed by one commit.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BlameHunkView {
    /// The first line of the run (1-based).
    pub start_line: usize,
    /// The number of lines.
    pub line_count: usize,
    /// The commit that last changed them (full id; see `commits`).
    pub commit: String,
    /// The path the lines had in that commit, when the file was renamed since.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_path: Option<String>,
    /// The commit is where the history ends (the lines may be older).
    #[serde(skip_serializing_if = "is_false")]
    pub boundary: bool,
    /// The lines (user content), one per line, without numbers.
    pub text: Untrusted,
}

/// A commit named by a blame.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BlameCommitView {
    /// The commit id (full).
    pub id: String,
    /// The first line of the message.
    pub summary: Untrusted,
    /// The author's name.
    pub author: Untrusted,
    /// When it was made (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// The result of `blame_file`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BlameOutput {
    /// The repository (`owner/name`).
    pub repository: String,
    /// The state blamed.
    pub revision: RevisionView,
    /// The path.
    pub path: String,
    /// The number of lines of the file.
    pub total_lines: usize,
    /// The runs of lines, in file order.
    pub hunks: Vec<BlameHunkView>,
    /// The commits the hunks name.
    pub commits: Vec<BlameCommitView>,
    /// The first line not covered by this result; pass it as `start_line` to continue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_line: Option<usize>,
    /// How to get more, when there is more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ToolOutput for BlameOutput {
    fn links(&self) -> Vec<ResourceLink> {
        link(&self.repository, &self.revision.commit, &self.path, false)
            .into_iter()
            .collect()
    }
}

async fn blame_file(call: ToolCall, input: BlameFileInput) -> Result<BlameOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let start = input.start_line.unwrap_or(1) as usize;
    let end = input
        .end_line
        .map_or(start + DEFAULT_BLAME_LINES - 1, |end| end as usize)
        .min(start + MAX_BLAME_LINES - 1);
    let blame = code::blame_file(
        call.ctx(),
        call.actor(),
        code::BlameFile {
            repo: repo.clone(),
            rev: input.rev,
            path: input.path,
            start_line: Some(start),
            end_line: Some(end.max(start)),
            ignore_revs: input.ignore_revs,
            ignore_revs_file: None,
            ignore_whitespace: input.ignore_whitespace,
            detect_moves: false,
            first_parent: false,
        },
    )
    .await
    .map_err(explain)?;
    let repository = full_name(&call, &repo).await?;
    let first = blame.lines.first().map_or(start, |l| l.line);
    let mut hunks: Vec<BlameHunkView> = blame
        .hunks
        .iter()
        .map(|hunk| {
            let text = blame
                .lines
                .iter()
                .skip(hunk.start_line.saturating_sub(first))
                .take(hunk.lines)
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            BlameHunkView {
                start_line: hunk.start_line,
                line_count: hunk.lines,
                commit: hunk.commit.clone(),
                original_path: (hunk.original_path != blame.path).then(|| hunk.original_path.clone()),
                boundary: hunk.boundary,
                text: Untrusted::new(text),
            }
        })
        .collect();
    let commit_view = |id: &str| {
        blame
            .commits
            .iter()
            .find(|c| c.id == id)
            .map(|c| BlameCommitView {
                id: c.id.clone(),
                summary: Untrusted::new(c.summary.clone()),
                author: Untrusted::new(c.author.clone()),
                at: time(c.time),
            })
    };
    // Keep as many hunks as fit the budget, then continue at the first one left out.
    let mut next_line = blame.next_line;
    let mut kept = hunks.len();
    let mut commits: Vec<BlameCommitView> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let target = call.budget().bytes().saturating_sub(SLACK);
    let mut used = 600 + repository.len() + blame.path.len();
    for (index, hunk) in hunks.iter().enumerate() {
        let mut cost = serde_json::to_vec(hunk).map_err(|_| ToolError::internal())?.len() + 1;
        let new_commit = (!seen.contains(&hunk.commit.as_str()))
            .then(|| commit_view(&hunk.commit))
            .flatten();
        if let Some(view) = &new_commit {
            cost += serde_json::to_vec(view).map_err(|_| ToolError::internal())?.len() + 1;
        }
        if index > 0 && used + cost > target {
            kept = index;
            next_line = Some(hunk.start_line);
            break;
        }
        used += cost;
        if let Some(view) = new_commit {
            seen.push(&hunk.commit);
            commits.push(view);
        }
    }
    hunks.truncate(kept);
    let continues = next_line.is_some();
    Ok(BlameOutput {
        repository,
        revision: blame.revision.into(),
        path: blame.path.clone(),
        total_lines: blame.total_lines,
        hunks,
        commits,
        hint: continues.then(|| {
            "The file continues: call again with start_line set to next_line. get_commit shows a commit in full."
                .to_owned()
        }),
        next_line,
    })
}
