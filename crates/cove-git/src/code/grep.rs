//! Code search at a revision (E07.5): the library's `grep` over the files of a commit's tree.
//!
//! The library walks the tree in path order and hands out one file with matches at a time; this module
//! adds what a search for a model needs: glob filters, caps on matches, files and bytes, a time budget, a
//! resume position and the reason a search stopped. See `docs/dev/code.md` for the gaps of the library.

use std::time::{Duration, Instant};

use crate::code::{check_cancel, lossy, rev};
use crate::executor::Deadline;
use crate::{GitError, RepoKey, RepoStorage};

/// At most this many binary files are listed in a result.
const MAX_BINARY_LISTED: usize = 100;

/// How the pattern is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchMode {
    /// A regular expression in the syntax of the Rust `regex` crate (linear time, no look-around).
    Regex,
    /// The pattern is plain text.
    Fixed,
}

/// A place inside a search: lines of `path` up to and including `line` are done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPosition {
    /// The file (path from the root of the repository).
    pub path: String,
    /// The last line already returned; [`SearchPosition::FILE_DONE`] when the whole file is done.
    pub line: u64,
}

impl SearchPosition {
    /// `line` of a position after the last line of its file.
    pub const FILE_DONE: u64 = u64::MAX;
}

/// A request for [`RepoStorage::search_code`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCode {
    /// The revision (a plain name, see the module docs of `code`).
    pub rev: String,
    /// The pattern (not empty).
    pub pattern: String,
    /// How to read it.
    pub mode: SearchMode,
    /// Match letter case exactly.
    pub case_sensitive: bool,
    /// The match must be a whole word.
    pub whole_word: bool,
    /// Search only below this directory (`""`: everywhere).
    pub under: String,
    /// Glob patterns; a file must match one of them (none: every file). A pattern without `/` matches
    /// the file name at any depth (`*.rs`); otherwise it is relative to `under` (`src/**/*.rs`).
    pub include: Vec<String>,
    /// Glob patterns of files to leave out, with the same rules.
    pub exclude: Vec<String>,
    /// Lines of context before each match.
    pub before: usize,
    /// Lines of context after each match.
    pub after: usize,
    /// Resume after this position.
    pub after_position: Option<SearchPosition>,
    /// Stop before returning more than this many matching lines (at least 1).
    pub max_matches: usize,
    /// Stop before returning more than this many files (at least 1).
    pub max_files: usize,
    /// Stop before the text of the lines passes this many bytes (the first line is always returned).
    pub max_bytes: usize,
    /// A line longer than this is cut (at a character boundary).
    pub max_line_bytes: usize,
    /// Stop after this long (checked between files).
    pub budget: Duration,
}

/// A line of a file with matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchLine {
    /// The line number, from 1.
    pub number: u64,
    /// The text without the newline (lossy UTF-8), cut at `max_line_bytes`.
    pub text: String,
    /// A match (`true`) or a context line (`false`).
    pub is_match: bool,
    /// For a match, the byte column (from 1) of the first match in the line.
    pub column: Option<u64>,
    /// The text was cut.
    pub truncated: bool,
}

/// A file with matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFile {
    /// The path from the root of the repository.
    pub path: String,
    /// The lines returned, in file order (matches and context).
    pub lines: Vec<SearchLine>,
    /// How many of them are matches.
    pub matches: usize,
}

/// Why a search ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchStop {
    /// Every file was searched.
    Complete,
    /// `max_matches` was reached and more matches exist.
    Matches,
    /// `max_files` was reached and more files with matches exist.
    Files,
    /// `max_bytes` was reached.
    Bytes,
    /// The time budget ran out.
    Time,
}

/// The result of [`RepoStorage::search_code`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    /// The revision searched.
    pub revision: rev::Revision,
    /// The files with matches, in path order.
    pub files: Vec<SearchFile>,
    /// Matching lines in `files`.
    pub matches: usize,
    /// Binary files that contain the pattern; they are not shown.
    pub binary_files: Vec<String>,
    /// Why the search ended.
    pub stopped: SearchStop,
    /// Where to continue; set when `stopped` is not [`SearchStop::Complete`] and something was returned
    /// (after a time stop without any result there is no position: narrow the search instead).
    pub next: Option<SearchPosition>,
}

impl RepoStorage {
    /// Searches the files of the tree of a revision for a pattern (the library's `grep`).
    ///
    /// Files come in path order. Binary files are not searched line by line (a NUL byte in the first 8,000
    /// bytes); the ones that match are listed in `binary_files`. Submodules and symbolic links are not
    /// searched. The search stops at the first cap or at `budget` and says why (see [`SearchStop`]).
    /// Resuming with `after_position` searches the files before the position again (the library has no
    /// way to start in the middle), so a deep resume costs time but not result size.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::InvalidPath`] for
    /// `under`, [`GitError::InvalidPattern`] for a pattern that does not compile, [`GitError::InvalidPathFilter`] for a
    /// glob that does not,
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`] (the hard deadline of the call),
    /// [`GitError::Closed`].
    pub async fn search_code(
        &self,
        id: impl Into<RepoKey>,
        request: SearchCode,
        deadline: impl Into<Deadline>,
    ) -> Result<SearchResult, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "search_code",
                deadline,
                move |repo, cancel| search(repo, cancel, &request),
            )
            .await
    }
}

/// Escapes the characters that are magic in a pathspec glob.
fn literal_dir(dir: &str) -> String {
    format!(":(top,literal){dir}")
}

/// `pattern` as a pathspec of the `glob` kind below `under`; a pattern without `/` is searched at any depth.
fn glob_spec(exclude: bool, under: &str, pattern: &str) -> String {
    let pattern = pattern.trim_start_matches("./");
    let anchored = pattern.starts_with('/') || pattern.contains('/');
    let pattern = pattern.trim_start_matches('/');
    let mut path = String::new();
    if !under.is_empty() {
        path.push_str(&escape_glob(under));
        path.push('/');
    }
    if !anchored {
        path.push_str("**/");
    }
    path.push_str(pattern);
    let magic = if exclude { "top,glob,exclude" } else { "top,glob" };
    format!(":({magic}){path}")
}

fn escape_glob(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn cut(text: &[u8], max: usize) -> (String, bool) {
    if text.len() <= max {
        return (lossy(text), false);
    }
    let mut end = max;
    // Do not cut inside a UTF-8 sequence.
    while end > 0 && (text[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    (lossy(&text[..end]), true)
}

fn search(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &SearchCode,
) -> Result<SearchResult, GitError> {
    let started = Instant::now();
    let revision = rev::resolve(repo, &request.rev)?;
    let under = crate::code::split_path(&request.under)?.join("/");
    if request.pattern.is_empty() {
        return Err(GitError::InvalidPattern("empty pattern".into()));
    }

    let mut options = ferabido::GrepOptions::new()
        .syntax(match request.mode {
            SearchMode::Regex => ferabido::PatternSyntax::Perl,
            SearchMode::Fixed => ferabido::PatternSyntax::Fixed,
        })
        .pattern(request.pattern.as_str())
        .ignore_case(!request.case_sensitive)
        .word(request.whole_word)
        .source(ferabido::GrepSource::Tree(revision.commit.to_hex().into()))
        .before_context(request.before)
        .after_context(request.after)
        .cancel(cancel.clone());
    if request.after_position.is_none() {
        // A resume must see the matches before the position too, so no per-file cap there.
        // One more than the cap, so a file with more matches than fit shows it.
        options = options.max_count(request.max_matches.max(1).saturating_add(1));
    }
    if request.include.is_empty() {
        options = options.path(if under.is_empty() {
            ":(top)".to_owned()
        } else {
            literal_dir(&under)
        });
    } else {
        for glob in &request.include {
            options = options.path(glob_spec(false, &under, glob));
        }
    }
    for glob in &request.exclude {
        options = options.path(glob_spec(true, &under, glob));
    }
    let files = match repo.grep(options) {
        Ok(files) => files,
        // The library names the pathspecs (ours all start with `:(top`) in `argument` when one of them
        // is wrong; a bad glob is reported as an invalid path filter.
        Err(ferabido::Error::InvalidArgument { argument, .. }) if argument.starts_with(":(top") => {
            return Err(GitError::InvalidPathFilter);
        }
        Err(ferabido::Error::InvalidArgument { message, .. }) => {
            return Err(GitError::InvalidPattern(message));
        }
        Err(e) => return Err(e.into()),
    };

    let max_matches = request.max_matches.max(1);
    let max_files = request.max_files.max(1);
    let (resume_path, resume_line) = match &request.after_position {
        Some(p) => (Some(p.path.as_bytes()), p.line),
        None => (None, 0),
    };
    let mut out: Vec<SearchFile> = Vec::new();
    let mut binary_files = Vec::new();
    let mut matches = 0usize;
    let mut bytes = 0usize;
    let mut stopped = SearchStop::Complete;
    let mut next: Option<SearchPosition> = None;

    'files: for file in files {
        check_cancel(cancel)?;
        let file = file?;
        let path_bytes: &[u8] = file.path();
        // Full paths in byte order are the order of the walk (a directory sorts as `name/`).
        if let Some(resume) = resume_path
            && path_bytes < resume
        {
            continue;
        }
        let skip_to = if resume_path == Some(path_bytes) {
            resume_line
        } else {
            0
        };
        if skip_to == SearchPosition::FILE_DONE {
            continue;
        }
        if file.is_binary() {
            if binary_files.len() < MAX_BINARY_LISTED {
                binary_files.push(lossy(path_bytes));
            }
            continue;
        }
        if started.elapsed() >= request.budget {
            stopped = SearchStop::Time;
            break;
        }
        let path = lossy(path_bytes);
        let all: Vec<_> = file.lines().filter(|l| l.number() as u64 > skip_to).collect();
        if all.is_empty() {
            continue;
        }
        if out.len() == max_files {
            stopped = SearchStop::Files;
            break;
        }
        let mut lines: Vec<SearchLine> = Vec::new();
        let mut file_matches = 0usize;
        let mut last_match_number = 0usize;
        let mut cut_short = false;
        for line in &all {
            let is_match = !line.is_context();
            if is_match && matches + file_matches == max_matches {
                stopped = SearchStop::Matches;
                cut_short = true;
                break;
            }
            let (text, truncated) = cut(line.text(), request.max_line_bytes.max(1));
            let size = text.len();
            if bytes + size > request.max_bytes && (bytes > 0 || !lines.is_empty()) {
                stopped = SearchStop::Bytes;
                cut_short = true;
                break;
            }
            bytes += size;
            if is_match {
                file_matches += 1;
                last_match_number = line.number();
            }
            lines.push(SearchLine {
                number: line.number() as u64,
                text,
                is_match,
                column: line.column().map(|c| c as u64),
                truncated,
            });
        }
        if stopped == SearchStop::Matches {
            // Context after the last match only as far as the request asks for; the rest belongs to the
            // match that did not fit.
            while let Some(last) = lines.last() {
                if !last.is_match && last.number as usize > last_match_number + request.after {
                    bytes -= last.text.len();
                    lines.pop();
                } else {
                    break;
                }
            }
        }
        if lines.is_empty() {
            // Nothing of this file fits: the position stays at the file before.
            break 'files;
        }
        matches += file_matches;
        let last_line = lines.last().map_or(0, |l| l.number);
        next = Some(SearchPosition {
            path: path.clone(),
            line: if cut_short {
                last_line
            } else {
                SearchPosition::FILE_DONE
            },
        });
        out.push(SearchFile {
            path,
            lines,
            matches: file_matches,
        });
        if cut_short {
            break;
        }
    }
    if stopped == SearchStop::Complete {
        next = None;
    }
    Ok(SearchResult {
        revision,
        files: out,
        matches,
        binary_files,
        stopped,
        next,
    })
}

#[cfg(test)]
#[path = "grep_tests.rs"]
mod tests;
