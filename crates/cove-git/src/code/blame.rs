//! Blame: which commit last changed each line of a file (E07.3).

use std::collections::HashMap;

use crate::code::history::{CommitHead, head_of};
use crate::code::{EntryKind, Located, check_cancel, locate, lossy, rev, split_path};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// The largest ignore-revisions file read.
const MAX_IGNORE_FILE: usize = 1024 * 1024;
/// The most revisions an ignore list may hold.
const MAX_IGNORE_REVS: usize = 10_000;

/// A request for [`RepoStorage::blame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blame {
    /// The revision whose version of the file is blamed.
    pub rev: String,
    /// The file.
    pub path: String,
    /// The first line to blame (1-based; 0: the first).
    pub start: usize,
    /// The last line to blame (1-based, inclusive; 0: to the end).
    pub end: usize,
    /// Commits (full or abbreviated ids) whose changes are looked through.
    pub ignore_revs: Vec<String>,
    /// A file *in the repository, at `rev`* that lists commits to look through, one per line (`#` starts
    /// a comment), like git's `blame.ignoreRevsFile`.
    pub ignore_revs_file: Option<String>,
    /// Ignore changes in white space.
    pub ignore_whitespace: bool,
    /// Detect lines moved within a file.
    pub detect_moves: bool,
    /// Follow only the first parent of merges.
    pub first_parent: bool,
    /// Refuse files larger than this many bytes ([`GitError::TooLarge`]).
    pub max_bytes: u64,
}

/// A run of lines from one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameHunk {
    /// The commit that last changed the lines.
    pub commit: ObjectId,
    /// The first line in the blamed version (1-based).
    pub start: usize,
    /// The number of lines.
    pub lines: usize,
    /// The first line in the commit's version of the file.
    pub orig_start: usize,
    /// The file's path in that commit (differs after a rename).
    pub orig_path: String,
    /// The commit is a root commit: the lines may be older.
    pub boundary: bool,
    /// The lines were looked through a commit of the ignore list.
    pub ignored: bool,
    /// The lines stayed with an ignored commit because no older line matched.
    pub unblamable: bool,
}

/// The result of [`RepoStorage::blame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameResult {
    /// The revision.
    pub revision: rev::Revision,
    /// The normalised path.
    pub path: String,
    /// The number of lines of the file.
    pub total_lines: usize,
    /// The first and last line returned (1-based); `None` for an empty file.
    pub range: Option<(usize, usize)>,
    /// The hunks of the range in line order (the first and last one are cut to the range).
    pub hunks: Vec<BlameHunk>,
    /// The text of the lines of the range, without line ends (lossy UTF-8).
    pub text: Vec<String>,
    /// The distinct commits of the hunks in short form.
    pub commits: Vec<CommitHead>,
    /// The number of ignored revisions that were applied.
    pub ignored_revs: usize,
}

fn parse_ignore_file(
    repo: &ferabido::Repository,
    data: &[u8],
    into: &mut Vec<ferabido::ObjectId>,
) -> Result<(), GitError> {
    for line in String::from_utf8_lossy(data).lines() {
        let token = line.split('#').next().unwrap_or("").trim();
        if token.is_empty() {
            continue;
        }
        let id = ferabido::ObjectId::from_hex(repo.object_format(), token.as_bytes())
            .map_err(|_| GitError::InvalidIgnoreRevs)?;
        into.push(id);
        if into.len() > MAX_IGNORE_REVS {
            return Err(GitError::InvalidIgnoreRevs);
        }
    }
    Ok(())
}

fn blame(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &Blame,
) -> Result<BlameResult, GitError> {
    let revision = rev::resolve(repo, &request.rev)?;
    let comps = split_path(&request.path)?;
    let (mode, id) = match locate(repo, &revision.tree.0, &comps)? {
        Located::Root(_) => return Err(GitError::NotAFile),
        Located::Entry { mode, id } => (mode, id),
    };
    if !EntryKind::of(mode).is_file() {
        return Err(GitError::NotAFile);
    }
    if repo.blob_reader(&id)?.size() > request.max_bytes {
        return Err(GitError::TooLarge);
    }
    let mut ignore: Vec<ferabido::ObjectId> = Vec::new();
    for spec in &request.ignore_revs {
        let id = rev::resolve(repo, spec).map_err(|e| match e {
            GitError::RevisionNotFound | GitError::AmbiguousRevision => GitError::InvalidIgnoreRevs,
            other => other,
        })?;
        ignore.push(id.commit.0);
    }
    if let Some(file) = &request.ignore_revs_file {
        let file_comps = split_path(file)?;
        let blob = match locate(repo, &revision.tree.0, &file_comps) {
            Ok(Located::Entry { mode, id }) if EntryKind::of(mode).is_file() => id,
            Ok(_) | Err(GitError::PathNotFound) => return Err(GitError::InvalidIgnoreRevs),
            Err(e) => return Err(e),
        };
        if repo.blob_reader(&blob)?.size() > MAX_IGNORE_FILE as u64 {
            return Err(GitError::InvalidIgnoreRevs);
        }
        parse_ignore_file(repo, repo.find_blob(&blob)?.data(), &mut ignore)?;
    }
    check_cancel(cancel)?;

    let total_lines = bstr_line_count(repo.find_blob(&id)?.data());
    if total_lines == 0 {
        return Ok(BlameResult {
            revision,
            path: comps.join("/"),
            total_lines,
            range: None,
            hunks: Vec::new(),
            text: Vec::new(),
            commits: Vec::new(),
            ignored_revs: ignore.len(),
        });
    }
    let start = request.start.max(1);
    let end = if request.end == 0 {
        total_lines
    } else {
        request.end.min(total_lines)
    };
    if start > end {
        return Err(GitError::LineRange);
    }
    let mut options = ferabido::BlameOptions::new()
        .rev(revision.commit.to_hex())
        .lines(start, end)
        .first_parent(request.first_parent)
        .ignore_whitespace(request.ignore_whitespace)
        .detect_moves(request.detect_moves)
        .cancel(cancel.clone());
    for id in &ignore {
        options = options.ignore_rev(*id);
    }
    let all = repo.blame(request.path.trim_matches('/'), options)?;

    let mut hunks = Vec::new();
    let mut text = Vec::new();
    let mut commit_ids: Vec<ferabido::ObjectId> = Vec::new();
    for line in all.lines() {
        if line.line < start {
            continue;
        }
        if line.line > end {
            break;
        }
        text.push(lossy(line.text).trim_end_matches(['\n', '\r']).to_owned());
        let hunk = line.hunk;
        match hunks.last_mut() {
            Some(BlameHunk {
                commit,
                start: s,
                lines,
                ..
            }) if *s + *lines == line.line && commit.0 == hunk.commit => *lines += 1,
            _ => {
                if !commit_ids.contains(&hunk.commit) {
                    commit_ids.push(hunk.commit);
                }
                hunks.push(BlameHunk {
                    commit: ObjectId::from_ferabido(hunk.commit),
                    start: line.line,
                    lines: 1,
                    orig_start: line.orig_line,
                    orig_path: lossy(&hunk.orig_path),
                    boundary: hunk.boundary,
                    ignored: hunk.ignored,
                    unblamable: hunk.unblamable,
                });
            }
        }
    }
    let mut cache: HashMap<ferabido::ObjectId, CommitHead> = HashMap::new();
    let mut commits = Vec::new();
    for id in commit_ids {
        if id.is_null() {
            continue;
        }
        let head = match cache.get(&id) {
            Some(head) => head.clone(),
            None => {
                let head = head_of(&repo.find_commit(&id)?);
                cache.insert(id, head.clone());
                head
            }
        };
        commits.push(head);
    }
    Ok(BlameResult {
        revision,
        path: comps.join("/"),
        total_lines,
        range: Some((start, end)),
        hunks,
        text,
        commits,
        ignored_revs: ignore.len(),
    })
}

fn bstr_line_count(content: &[u8]) -> usize {
    let newlines = content.iter().filter(|b| **b == b'\n').count();
    if content.is_empty() {
        0
    } else if content.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    }
}

impl RepoStorage {
    /// Blames a file at a revision: for each line of the range, the commit that last changed it
    /// (renames are followed; commits of an ignore list are looked through). The whole file is blamed
    /// (history is walked once) and the range cut out of it.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::PathNotFound`], [`GitError::InvalidPath`],
    /// [`GitError::NotAFile`] (a directory, link or submodule), [`GitError::TooLarge`],
    /// [`GitError::InvalidIgnoreRevs`], [`GitError::LineRange`], [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn blame(
        &self,
        id: impl Into<RepoKey>,
        request: Blame,
        deadline: impl Into<Deadline>,
    ) -> Result<BlameResult, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "blame", deadline, move |repo, cancel| {
                blame(repo, cancel, &request)
            })
            .await
    }
}
