//! Blame: which commit last changed each line of a file (E07.3).

use cove_git::code as git;
use serde::Serialize;

use super::{
    CommitSummary, GIT_TIMEOUT, MAX_LINE_SCAN_BYTES, ResolvedRevision, authorize, git_error, path_of,
    revision_of,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::repos::RepoRef;

/// Lines blamed when no end is asked for.
pub const DEFAULT_BLAME_LINES: usize = 200;
/// The most lines one blame returns.
pub const MAX_BLAME_LINES: usize = 2000;
/// The most revisions an explicit ignore list may hold.
const MAX_IGNORE_LIST: usize = 100;

/// Input of [`blame_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameFile {
    /// The repository.
    pub repo: RepoRef,
    /// The revision whose version of the file is blamed; `HEAD` when absent.
    pub rev: Option<String>,
    /// The file.
    pub path: String,
    /// The first line (1-based); the first when absent.
    pub start_line: Option<usize>,
    /// The last line (1-based, inclusive); `DEFAULT_BLAME_LINES` after the start when absent. At most
    /// [`MAX_BLAME_LINES`] lines are returned; `next_line` continues.
    pub end_line: Option<usize>,
    /// Commits (ids, at most 100) whose changes are looked through.
    pub ignore_revs: Vec<String>,
    /// A file in the repository at `rev` that lists commits to look through (one id per line, `#` starts a
    /// comment), for example `.git-blame-ignore-revs`.
    pub ignore_revs_file: Option<String>,
    /// Ignore changes in white space.
    pub ignore_whitespace: bool,
    /// Detect lines moved within the file.
    pub detect_moves: bool,
    /// Follow only the first parent of merges.
    pub first_parent: bool,
}

impl BlameFile {
    /// Blames `path` of `repo` at `rev` from the first line.
    pub fn new(repo: RepoRef, rev: Option<String>, path: &str) -> Self {
        Self {
            repo,
            rev,
            path: path.to_owned(),
            start_line: None,
            end_line: None,
            ignore_revs: Vec::new(),
            ignore_revs_file: None,
            ignore_whitespace: false,
            detect_moves: false,
            first_parent: false,
        }
    }
}

/// A run of lines from one commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BlameHunk {
    /// The commit (hex); described in [`Blame::commits`].
    pub commit: String,
    /// The first line of the run in the blamed version (1-based).
    pub start_line: usize,
    /// The number of lines.
    pub lines: usize,
    /// The first line in the commit's version of the file.
    pub original_start_line: usize,
    /// The file's path in that commit (differs after a rename).
    pub original_path: String,
    /// A root commit: the lines may be older (they are not looked through to older history).
    pub boundary: bool,
    /// The lines were looked through a commit of the ignore list.
    pub ignored: bool,
    /// The lines stayed with an ignored commit because no older line matched.
    pub unblamable: bool,
}

/// One line with its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BlameLine {
    /// The line number (1-based).
    pub line: usize,
    /// The text without the line end.
    pub text: String,
}

/// The result of [`blame_file`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Blame {
    /// The revision blamed.
    pub revision: ResolvedRevision,
    /// The path (normalised).
    pub path: String,
    /// The number of lines of the file.
    pub total_lines: usize,
    /// The first and last line returned; `None` for an empty file.
    pub range: Option<(usize, usize)>,
    /// The runs of lines, in line order.
    pub hunks: Vec<BlameHunk>,
    /// The text of the lines of the range.
    pub lines: Vec<BlameLine>,
    /// The commits the hunks name, in order of first use.
    pub commits: Vec<CommitSummary>,
    /// The line to continue with when the range was cut by the limits.
    pub next_line: Option<usize>,
    /// The number of ignored revisions that were applied.
    pub ignored_revs: usize,
}

/// Blames a file: for each line of the range, the commit that last changed it. Renames are followed and
/// commits of an ignore list (explicit, or a file of the repository) are looked through. Files over
/// `MAX_LINE_SCAN_BYTES` (16 MiB) are refused. A range is cut at [`MAX_BLAME_LINES`] lines (`next_line`).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision`, `path` (`unknown`,
/// `invalid`, `not_a_file`, `too_large`), `start_line`/`end_line` (`out_of_range`), `ignore_revs` and
/// `ignore_revs_file` (`invalid`); `DeadlineExceeded`.
pub async fn blame_file(ctx: &Ctx, actor: &Actor, input: BlameFile) -> Result<Blame, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let rev = revision_of(input.rev.as_deref())?;
    let path = path_of(&input.path)?;
    if path.is_empty() {
        return Err(Error::invalid("path", codes::REQUIRED));
    }
    if input.ignore_revs.len() > MAX_IGNORE_LIST {
        return Err(Error::invalid("ignore_revs", codes::TOO_LONG));
    }
    let ignore_file = match input.ignore_revs_file.as_deref().map(str::trim) {
        Some(file) if !file.is_empty() => {
            Some(path_of(file).map_err(|_| Error::invalid("ignore_revs_file", codes::INVALID))?)
        }
        _ => None,
    };
    let start = input.start_line.unwrap_or(1);
    if start == 0 {
        return Err(Error::invalid("start_line", codes::OUT_OF_RANGE));
    }
    let wanted_end = match input.end_line {
        Some(0) => return Err(Error::invalid("end_line", codes::OUT_OF_RANGE)),
        Some(end) if end < start => return Err(Error::invalid("end_line", codes::OUT_OF_RANGE)),
        Some(end) => end,
        None => start.saturating_add(DEFAULT_BLAME_LINES - 1),
    };
    let cut = start.saturating_add(MAX_BLAME_LINES - 1);
    let end = wanted_end.min(cut);
    let result = ctx
        .repos()
        .blame(
            id.get(),
            git::Blame {
                rev,
                path,
                start,
                end,
                ignore_revs: input.ignore_revs.clone(),
                ignore_revs_file: ignore_file,
                ignore_whitespace: input.ignore_whitespace,
                detect_moves: input.detect_moves,
                first_parent: input.first_parent,
                max_bytes: MAX_LINE_SCAN_BYTES,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| match e {
            cove_git::GitError::TooLarge => Error::invalid("path", super::codes::TOO_LARGE),
            cove_git::GitError::LineRange => Error::invalid("start_line", codes::OUT_OF_RANGE),
            cove_git::GitError::InvalidIgnoreRevs => Error::invalid("ignore_revs", codes::INVALID),
            other => git_error(id, "blame a file", other),
        })?;
    let first = result.range.map_or(1, |(first, _)| first);
    // More follows when the window was a default or was cut by the limit and the file goes on.
    let until = if input.end_line.is_some() {
        wanted_end.min(result.total_lines)
    } else {
        result.total_lines
    };
    let next_line = result
        .range
        .and_then(|(_, last)| (last < until).then_some(last + 1));
    Ok(Blame {
        revision: result.revision.into(),
        path: result.path,
        total_lines: result.total_lines,
        range: result.range,
        hunks: result
            .hunks
            .into_iter()
            .map(|h| BlameHunk {
                commit: h.commit.to_hex(),
                start_line: h.start,
                lines: h.lines,
                original_start_line: h.orig_start,
                original_path: h.orig_path,
                boundary: h.boundary,
                ignored: h.ignored,
                unblamable: h.unblamable,
            })
            .collect(),
        lines: result
            .text
            .into_iter()
            .enumerate()
            .map(|(i, text)| BlameLine {
                line: first + i,
                text,
            })
            .collect(),
        commits: result.commits.into_iter().map(CommitSummary::from).collect(),
        next_line,
        ignored_revs: result.ignored_revs,
    })
}
