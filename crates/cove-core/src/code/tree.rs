//! Directories and file search (E07.1).

use std::collections::HashMap;

use cove_git::code as git;
use serde::Serialize;

use super::{EntryKind, GIT_TIMEOUT, ResolvedRevision, authorize, git_error, page_of, path_of, revision_of};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::last_commits::last_commits_for_dir;
use crate::page::{Page, PageRequest};
use crate::repos::RepoRef;

/// The file search stops after this many tree entries.
pub const MAX_FIND_VISITED: usize = 200_000;
/// The longest search query.
const MAX_QUERY: usize = 256;
/// The default and the largest number of search results.
const DEFAULT_FIND: u32 = 20;
const MAX_FIND: u32 = 100;

/// A commit in short form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitSummary {
    /// The commit id (hex).
    pub id: String,
    /// The first line of the message.
    pub summary: String,
    /// The author's name.
    pub author: String,
    /// The committer time, Unix seconds.
    pub time: Option<i64>,
}

impl From<git::LastCommit> for CommitSummary {
    fn from(c: git::LastCommit) -> Self {
        Self {
            id: c.commit.to_hex(),
            summary: c.summary,
            author: c.author,
            time: c.time,
        }
    }
}

/// An entry of a directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DirectoryEntry {
    /// The name (one path component).
    pub name: String,
    /// The path from the root of the repository.
    pub path: String,
    /// What it is.
    pub kind: EntryKind,
    /// The object id (hex): a tree, a blob or, for a submodule, a commit of the other repository.
    pub id: String,
    /// The size in bytes of a file or link; `None` for directories and submodules.
    pub size: Option<u64>,
    /// The last commit that changed the entry, when asked for and reached in time.
    pub last_commit: Option<CommitSummary>,
}

/// What became of the last-commit lookup of a directory page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LastCommitsStatus {
    /// Not asked for.
    NotRequested,
    /// Every entry of the page has its commit.
    Complete,
    /// The time budget ran out: entries without `last_commit` were not reached.
    Incomplete,
}

/// A page of a directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Directory {
    /// The revision it is read at.
    pub revision: ResolvedRevision,
    /// The directory (no leading or trailing `/`; empty for the root).
    pub path: String,
    /// The id of the directory's tree (hex).
    pub tree: String,
    /// The number of entries of the whole directory.
    pub total_entries: usize,
    /// What became of the last-commit lookup.
    pub last_commits: LastCommitsStatus,
    /// The entries of this page: directories first, then the rest, each by name.
    pub entries: Page<DirectoryEntry>,
}

/// Input of [`list_directory`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListDirectory {
    /// The repository.
    pub repo: RepoRef,
    /// The revision; `HEAD` when absent.
    pub rev: Option<String>,
    /// The directory; empty for the root.
    pub path: String,
    /// Look up the last commit of every entry of the page.
    pub last_commits: bool,
    /// The page.
    pub page: PageRequest,
}

/// The last commits of some entries of a directory, from [`lookup_last_commits`].
#[derive(Debug)]
pub(crate) struct LastCommits {
    /// In the order of the names asked for.
    pub(crate) commits: Vec<Option<CommitSummary>>,
    pub(crate) complete: bool,
}

/// What to look up in [`lookup_last_commits`].
pub(crate) struct LastCommitQuery<'a> {
    pub(crate) repo: crate::RepoId,
    /// The commit (hex) the listing is of.
    pub(crate) commit: &'a str,
    /// The directory, normalised.
    pub(crate) dir: &'a str,
    /// The entry names.
    pub(crate) names: &'a [String],
}

/// THE place that finds the last commit per directory entry (E07.6): the last-commit cache
/// ([`crate::last_commits::last_commits_for_dir`]: a hit, a copy of the parent's map, or one walk with the
/// short budget and a job for the rest) answers with commit ids, and one batched read of those commits
/// gives their summaries. An entry the walk did not reach has no commit and `complete` is `false`.
pub(crate) async fn lookup_last_commits(ctx: &Ctx, query: LastCommitQuery<'_>) -> Result<LastCommits, Error> {
    let map = last_commits_for_dir(ctx, query.repo, query.commit, query.dir).await?;
    let by_name: HashMap<&str, &str> = map
        .entries
        .iter()
        .filter_map(|e| Some((e.name.as_str(), e.commit.as_deref()?)))
        .collect();
    // The commits of the entries asked for, each once, in the order they are first needed.
    let mut ids: Vec<String> = Vec::new();
    for name in query.names {
        if let Some(id) = by_name.get(name.as_str())
            && !ids.iter().any(|known| known == id)
        {
            ids.push((*id).to_owned());
        }
    }
    let heads = if ids.is_empty() {
        Vec::new()
    } else {
        ctx.repos()
            .commit_heads(query.repo.get(), ids, library_deadline(GIT_TIMEOUT))
            .await
            .map_err(|e| git_error(query.repo, "read the last commits", e))?
    };
    let heads: HashMap<String, CommitSummary> = heads
        .into_iter()
        .map(|head| (head.id.to_hex(), CommitSummary::from(head)))
        .collect();
    let mut complete = map.complete;
    let commits: Vec<Option<CommitSummary>> = query
        .names
        .iter()
        .map(|name| {
            let found = by_name.get(name.as_str()).and_then(|id| heads.get(*id)).cloned();
            complete &= found.is_some();
            found
        })
        .collect();
    Ok(LastCommits { commits, complete })
}

/// Lists a directory at a revision a page at a time: directories first, then files, links and
/// submodules, each group by name. The cursor is the last entry. With `last_commits` the last commit of
/// every entry of the page is looked up through the last-commit cache (`last_commits.quick_budget_ms` for
/// a walk, a job for the rest); entries it did not reach have none and the status is
/// [`LastCommitsStatus::Incomplete`].
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision` (`unknown`, `ambiguous`),
/// `path` (`unknown`, `not_a_directory`, `invalid`), `cursor`; `DeadlineExceeded`.
pub async fn list_directory(ctx: &Ctx, actor: &Actor, input: ListDirectory) -> Result<Directory, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let rev = revision_of(input.rev.as_deref())?;
    let path = path_of(&input.path)?;
    let after = match &input.page.cursor {
        Some(cursor) => {
            let (directory, name): (bool, String) = cursor.decode("directory")?;
            Some(git::EntryPosition { directory, name })
        }
        None => None,
    };
    let listing = ctx
        .repos()
        .list_directory(
            id.get(),
            git::ListDirectory {
                rev,
                path,
                after,
                limit: input.page.limit() as usize,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(id, "list a directory", e))?;

    let mut entries: Vec<DirectoryEntry> = listing
        .entries
        .into_iter()
        .map(|e| DirectoryEntry {
            name: e.name,
            path: e.path,
            kind: e.kind.into(),
            id: e.id.to_hex(),
            size: e.size,
            last_commit: None,
        })
        .collect();
    let mut status = LastCommitsStatus::NotRequested;
    if input.last_commits && !entries.is_empty() {
        let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
        let found = lookup_last_commits(
            ctx,
            LastCommitQuery {
                repo: id,
                commit: &listing.revision.commit.to_hex(),
                dir: &listing.path,
                names: &names,
            },
        )
        .await?;
        for (entry, commit) in entries.iter_mut().zip(found.commits) {
            entry.last_commit = commit;
        }
        status = if found.complete {
            LastCommitsStatus::Complete
        } else {
            LastCommitsStatus::Incomplete
        };
    }
    Ok(Directory {
        revision: listing.revision.into(),
        path: listing.path,
        tree: listing.tree.to_hex(),
        total_entries: listing.total_entries,
        last_commits: status,
        entries: page_of("directory", entries, listing.has_more, |e: &DirectoryEntry| {
            (e.kind == EntryKind::Directory, e.name.clone())
        }),
    })
}

/// Input of [`find_files`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindFiles {
    /// The repository.
    pub repo: RepoRef,
    /// The revision; `HEAD` when absent.
    pub rev: Option<String>,
    /// The fuzzy query: its characters must appear in order in the path, case-insensitively.
    pub query: String,
    /// Search only below this directory.
    pub under: Option<String>,
    /// The number of results: 20 when absent, at most 100.
    pub limit: Option<u32>,
}

/// A file that matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FoundFile {
    /// The path from the root of the repository.
    pub path: String,
    /// What it is.
    pub kind: EntryKind,
    /// The match score; higher is better.
    pub score: i32,
}

/// The result of [`find_files`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FoundFiles {
    /// The revision searched.
    pub revision: ResolvedRevision,
    /// The best matches, best first.
    pub matches: Vec<FoundFile>,
    /// The walk stopped at its limit: better matches may exist; narrow the search with `under`.
    pub truncated: bool,
}

/// Finds files by fuzzy path at a revision. The walk visits at most [`MAX_FIND_VISITED`] tree entries.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `query` (`required`, `too_long`),
/// `revision`, `path`; `DeadlineExceeded`.
pub async fn find_files(ctx: &Ctx, actor: &Actor, input: FindFiles) -> Result<FoundFiles, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let query = input.query.trim();
    if query.is_empty() {
        return Err(Error::invalid("query", codes::REQUIRED));
    }
    if query.chars().count() > MAX_QUERY {
        return Err(Error::invalid("query", codes::TOO_LONG));
    }
    let rev = revision_of(input.rev.as_deref())?;
    let under = path_of(input.under.as_deref().unwrap_or(""))?;
    let limit = input.limit.unwrap_or(DEFAULT_FIND).clamp(1, MAX_FIND) as usize;
    let found = ctx
        .repos()
        .find_files(
            id.get(),
            git::FindFiles {
                rev,
                query: query.to_owned(),
                under,
                limit,
                max_visited: MAX_FIND_VISITED,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(id, "find files", e))?;
    Ok(FoundFiles {
        revision: found.revision.into(),
        matches: found
            .matches
            .into_iter()
            .map(|m| FoundFile {
                path: m.path,
                kind: m.kind.into(),
                score: m.score,
            })
            .collect(),
        truncated: found.truncated,
    })
}
