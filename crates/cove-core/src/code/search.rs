//! Code search in a repository (E07.5): the library's grep on a revision, sized for a model's context.

use std::time::Duration;

use cove_git::GitError;
use cove_git::code as git;
use serde::{Deserialize, Serialize};

use super::{ResolvedRevision, authorize, git_error, path_of, revision_of};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::page::Cursor;
use crate::repos::RepoRef;

/// The longest pattern.
pub const MAX_PATTERN: usize = 1024;
/// The most globs in `include` and in `exclude`, each.
pub const MAX_GLOBS: usize = 20;
/// The longest glob.
pub const MAX_GLOB: usize = 256;
/// Matching lines per result when none are asked for, and at most.
pub const DEFAULT_MATCHES: u32 = 50;
/// See [`DEFAULT_MATCHES`].
pub const MAX_MATCHES: u32 = 200;
/// Files with matches per result: at most.
pub const MAX_FILES: u32 = 50;
/// Context lines before and after a match: at most.
pub const MAX_SEARCH_CONTEXT: u32 = 10;
/// The text of a result (all lines together) is cut at this size by default: 32 KiB.
pub const DEFAULT_BYTES: u32 = 32 * 1024;
/// The largest size a caller may ask for: 256 KiB.
pub const MAX_BYTES: u32 = 256 * 1024;
/// A line longer than this is cut: 500 bytes.
pub const MAX_LINE_BYTES: usize = 500;
/// A search stops after this long and says so (the call's own deadline comes first when earlier).
pub const SEARCH_BUDGET: Duration = Duration::from_secs(5);
/// The hard limit of the library call.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(10);

/// How the query is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    /// Plain text.
    #[default]
    Fixed,
    /// A regular expression (Rust `regex` syntax: no look-around or back-references, linear time).
    Regex,
}

/// Input of [`search_code`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchCode {
    /// The repository.
    pub repo: RepoRef,
    /// The revision; `HEAD` when absent. Ignored when `cursor` is set (the cursor names the commit).
    pub rev: Option<String>,
    /// What to search for (not empty).
    pub query: String,
    /// Plain text or regular expression.
    pub mode: SearchMode,
    /// Match letter case exactly (off by default).
    pub case_sensitive: bool,
    /// The match must be a whole word.
    pub whole_word: bool,
    /// Search only below this directory.
    pub under: Option<String>,
    /// Globs of the files to search (none: all). Without `/` a glob matches the file name at any depth
    /// (`*.rs`); with `/` it is relative to `under` (`src/**/*.rs`).
    pub include: Vec<String>,
    /// Globs of files to leave out, same rules.
    pub exclude: Vec<String>,
    /// Context lines around each match: 0 when absent, at most [`MAX_SEARCH_CONTEXT`].
    pub context: Option<u32>,
    /// Matching lines in the result: [`DEFAULT_MATCHES`] when absent, at most [`MAX_MATCHES`].
    pub max_matches: Option<u32>,
    /// Files with matches in the result: at most [`MAX_FILES`], default the number of matches.
    pub max_files: Option<u32>,
    /// The size of the text of all lines: [`DEFAULT_BYTES`] when absent, at most [`MAX_BYTES`].
    pub max_bytes: Option<u32>,
    /// Where to continue: the `next_cursor` of the previous result.
    pub cursor: Option<Cursor>,
}

/// A line of a file with matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SearchLine {
    /// The line number, from 1.
    pub line: u64,
    /// The text without the newline, cut at [`MAX_LINE_BYTES`].
    pub text: String,
    /// A match; `false` for a context line.
    pub is_match: bool,
    /// For a match, the byte column (from 1) of its first occurrence.
    pub column: Option<u64>,
    /// The text was cut.
    pub truncated: bool,
}

/// A file with matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SearchFile {
    /// The path from the root of the repository.
    pub path: String,
    /// The matches and their context, in file order.
    pub lines: Vec<SearchLine>,
    /// How many of the lines are matches.
    pub matches: usize,
}

/// Why a search ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    /// Every file was searched: the result is everything there is.
    Complete,
    /// The cap on matching lines was reached; more exist.
    MatchLimit,
    /// The cap on files was reached; more exist.
    FileLimit,
    /// The size cap was reached.
    ByteLimit,
    /// The time budget ran out before the whole tree was searched.
    TimeBudget,
}

/// The result of [`search_code`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SearchResults {
    /// The revision searched (a cursor pins the commit).
    pub revision: ResolvedRevision,
    /// The files with matches, in path order.
    pub files: Vec<SearchFile>,
    /// Matching lines in `files`.
    pub matches: usize,
    /// Binary files that contain the query (not shown).
    pub binary_files: Vec<String>,
    /// `true` when nothing was left out.
    pub complete: bool,
    /// Why the search ended.
    pub status: SearchStatus,
    /// Pass it back to continue; absent when `complete`, and after a time stop that found nothing (narrow
    /// the search with `under`, `include` or `exclude` then).
    pub next_cursor: Option<Cursor>,
}

/// What a cursor holds: the commit, the file and the last line done.
#[derive(Serialize, Deserialize)]
struct Position(String, String, u64);

fn globs(field: &'static str, list: &[String]) -> Result<Vec<String>, Error> {
    if list.len() > MAX_GLOBS {
        return Err(Error::invalid(field, codes::TOO_LONG));
    }
    list.iter()
        .map(|g| {
            let g = g.trim();
            if g.is_empty() || g.contains('\0') || g.contains('\n') {
                Err(Error::invalid(field, codes::INVALID))
            } else if g.len() > MAX_GLOB {
                Err(Error::invalid(field, codes::TOO_LONG))
            } else {
                Ok(g.to_owned())
            }
        })
        .collect()
}

/// Searches the files of a revision for a text or a regular expression.
///
/// Files are searched in path order; binary files are listed, not shown. The result stops at the first
/// cap (matches, files, size) or at [`SEARCH_BUDGET`] and says why in `status`; `next_cursor` continues
/// where it stopped on the same commit. Resuming searches the files before the position again (the
/// library cannot start in the middle), so narrow big searches with `under`, `include` and `exclude`.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `query` (`required`, `too_long`,
/// `invalid` for a regular expression that does not compile), `revision`, `path`, `include`, `exclude`
/// (`too_long`, `invalid`), `context`, `max_matches`, `max_files`, `max_bytes` (`out_of_range`),
/// `cursor`; `DeadlineExceeded`.
pub async fn search_code(ctx: &Ctx, actor: &Actor, input: SearchCode) -> Result<SearchResults, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let query = input.query.as_str();
    if query.is_empty() {
        return Err(Error::invalid("query", codes::REQUIRED));
    }
    if query.len() > MAX_PATTERN {
        return Err(Error::invalid("query", codes::TOO_LONG));
    }
    if query.contains('\0') || query.contains('\n') {
        return Err(Error::invalid("query", codes::INVALID));
    }
    let include = globs("include", &input.include)?;
    let exclude = globs("exclude", &input.exclude)?;
    let under = path_of(input.under.as_deref().unwrap_or(""))?;
    let bounded = |field: &'static str, value: Option<u32>, default: u32, max: u32| {
        let value = value.unwrap_or(default);
        if value > max {
            Err(Error::invalid(field, codes::OUT_OF_RANGE))
        } else {
            Ok(value.max(1) as usize)
        }
    };
    let context = match input.context {
        Some(c) if c > MAX_SEARCH_CONTEXT => return Err(Error::invalid("context", codes::OUT_OF_RANGE)),
        c => c.unwrap_or(0) as usize,
    };
    let max_matches = bounded("max_matches", input.max_matches, DEFAULT_MATCHES, MAX_MATCHES)?;
    let max_files = bounded("max_files", input.max_files, max_matches as u32, MAX_FILES)?;
    let max_bytes = bounded("max_bytes", input.max_bytes, DEFAULT_BYTES, MAX_BYTES)?;

    let (rev, after_position) = match &input.cursor {
        Some(cursor) => {
            let Position(commit, path, line) = cursor.decode("search")?;
            if commit.len() < 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::invalid("cursor", codes::INVALID));
            }
            (commit, Some(git::SearchPosition { path, line }))
        }
        None => (revision_of(input.rev.as_deref())?, None),
    };

    let result = ctx
        .repos()
        .search_code(
            id.get(),
            git::SearchCode {
                rev,
                pattern: input.query.clone(),
                mode: match input.mode {
                    SearchMode::Fixed => git::SearchMode::Fixed,
                    SearchMode::Regex => git::SearchMode::Regex,
                },
                case_sensitive: input.case_sensitive,
                whole_word: input.whole_word,
                under,
                include,
                exclude,
                before: context,
                after: context,
                after_position,
                max_matches,
                max_files,
                max_bytes,
                max_line_bytes: MAX_LINE_BYTES,
                budget: SEARCH_BUDGET,
            },
            library_deadline(SEARCH_TIMEOUT),
        )
        .await
        .map_err(|e| match e {
            GitError::InvalidPattern(_) => Error::invalid("query", codes::INVALID),
            GitError::InvalidPathFilter => Error::invalid("include", codes::INVALID),
            e => git_error(id, "search code", e),
        })?;

    let commit = result.revision.commit.to_hex();
    let status = match result.stopped {
        git::SearchStop::Complete => SearchStatus::Complete,
        git::SearchStop::Matches => SearchStatus::MatchLimit,
        git::SearchStop::Files => SearchStatus::FileLimit,
        git::SearchStop::Bytes => SearchStatus::ByteLimit,
        git::SearchStop::Time => SearchStatus::TimeBudget,
    };
    // A time stop before the first result has no position; the search would start over.
    let next_cursor = result
        .next
        .map(|p| Cursor::encode("search", &Position(commit, p.path, p.line)));
    Ok(SearchResults {
        revision: result.revision.into(),
        files: result
            .files
            .into_iter()
            .map(|f| SearchFile {
                path: f.path,
                matches: f.matches,
                lines: f
                    .lines
                    .into_iter()
                    .map(|l| SearchLine {
                        line: l.number,
                        text: l.text,
                        is_match: l.is_match,
                        column: l.column,
                        truncated: l.truncated,
                    })
                    .collect(),
            })
            .collect(),
        matches: result.matches,
        binary_files: result.binary_files,
        complete: status == SearchStatus::Complete,
        status,
        next_cursor,
    })
}
