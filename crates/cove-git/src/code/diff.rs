//! Diffs between two commits (E07.4): the one structured model behind commit diffs and comparisons.
//!
//! A diff is computed **file list first**: the changed paths (with renames and copies detected) come from
//! comparing the two trees, which reads no file content. Content is read and diffed only for the files of
//! the page that is returned: a diff of 5,000 files is a list of 5,000 small entries in memory and the
//! patches of at most one page. Totals (lines added and removed over all files) are counted file by file
//! within a time budget and reported as incomplete when the budget runs out.
//!
//! Pages are keyset pages: the position is the new path of the first file not returned yet and, inside a
//! file, the index of the first hunk not returned. A page ends when it has `files` files or `max_lines`
//! diff lines, whichever comes first (a page always holds at least one file and one hunk, so paging makes
//! progress). A hunk longer than `max_hunk_lines` lines is cut and marked.

use std::time::{Duration, Instant};

use crate::code::{check_cancel, lossy, rev, split_path};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// What the old side of the diff is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffBase {
    /// The commit this revision names (`git diff <base> <new>`, the two-dot form).
    Revision(String),
    /// The merge base of this revision and the new side (`git diff <base>...<new>`, the three-dot form).
    MergeBase(String),
    /// The `n`-th parent (0-based) of the new commit; a root commit compares with the empty tree.
    Parent(usize),
}

/// How much of each file is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffDetail {
    /// Status, modes, ids and line counts only.
    Stats,
    /// And the hunks with their lines.
    Hunks,
    /// And, for lines changed within a hunk, the changed parts (see [`DiffLine::changes`]).
    IntraLine,
}

/// How white space is treated when lines are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Whitespace {
    /// Every difference counts.
    #[default]
    Exact,
    /// Ignore all white space (`-w`).
    IgnoreAll,
    /// Ignore changes in the amount of white space (`-b`).
    IgnoreChange,
    /// Ignore white space at the end of a line.
    IgnoreAtEol,
}

/// Where a page continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPosition {
    /// The new path of the first file not returned (or the file that continues).
    pub path: String,
    /// The index of the first hunk of that file not returned yet.
    pub hunk: usize,
}

/// A request for [`RepoStorage::diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRequest {
    /// The old side.
    pub old: DiffBase,
    /// The new side: a revision.
    pub new: String,
    /// Only files below these paths (taken literally).
    pub paths: Vec<String>,
    /// Detect renames.
    pub renames: bool,
    /// Detect copies (more expensive).
    pub copies: bool,
    /// White space handling.
    pub whitespace: Whitespace,
    /// Ignore changes whose lines are all blank.
    pub ignore_blank_lines: bool,
    /// Lines of context around changes.
    pub context: usize,
    /// How much of each file to return.
    pub detail: DiffDetail,
    /// Continue here.
    pub after: Option<DiffPosition>,
    /// At most this many files in the page (at least 1).
    pub files: usize,
    /// At most this many diff lines in the page (at least 1; a page has one hunk at least).
    pub max_lines: usize,
    /// A hunk with more lines is cut.
    pub max_hunk_lines: usize,
    /// Count the totals of the whole diff.
    pub totals: bool,
    /// How long counting the totals may take.
    pub totals_budget: Duration,
}

/// How a path changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileStatus {
    /// New.
    Added,
    /// Gone.
    Deleted,
    /// Content or mode changed.
    Modified,
    /// A file became a link or a submodule or the reverse.
    TypeChanged,
    /// Moved (and maybe changed).
    Renamed,
    /// Copied (and maybe changed).
    Copied,
}

/// What a line of a hunk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// On both sides.
    Context,
    /// Only on the new side.
    Addition,
    /// Only on the old side.
    Deletion,
    /// The marker "\ No newline at end of file" for the line before.
    NoNewline,
}

/// One line of a hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    /// What it is.
    pub kind: LineKind,
    /// The text without the sign and the line end (lossy UTF-8).
    pub text: String,
    /// With [`DiffDetail::IntraLine`], for a changed line that pairs with a line on the other side: the
    /// changed parts as `(start, end)` in characters of `text`, half open.
    pub changes: Vec<(usize, usize)>,
}

/// A hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    /// The index of the hunk in its file (0-based).
    pub index: usize,
    /// The first line of the old side (1-based; 0 when empty).
    pub old_start: u32,
    /// The number of lines of the old side.
    pub old_lines: u32,
    /// The first line of the new side.
    pub new_start: u32,
    /// The number of lines of the new side.
    pub new_lines: u32,
    /// The function name the diff shows after the `@@` line.
    pub heading: String,
    /// The lines (cut at `max_hunk_lines`).
    pub lines: Vec<DiffLine>,
    /// The hunk has more lines than are returned.
    pub truncated: bool,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile {
    /// The path on the new side (for a deleted file, its old path).
    pub path: String,
    /// The path on the old side for a rename or copy.
    pub old_path: Option<String>,
    /// How it changed.
    pub status: FileStatus,
    /// How similar a renamed or copied file is, percent.
    pub similarity: Option<u32>,
    /// The mode on the old side, as git prints it (`100644`); `None` for an added file.
    pub old_mode: Option<String>,
    /// The mode on the new side; `None` for a deleted file.
    pub new_mode: Option<String>,
    /// The blob on the old side.
    pub old_id: Option<ObjectId>,
    /// The blob on the new side.
    pub new_id: Option<ObjectId>,
    /// The file is binary: no line counts, no hunks.
    pub binary: bool,
    /// Lines added; `None` for a binary file.
    pub insertions: Option<usize>,
    /// Lines removed; `None` for a binary file.
    pub deletions: Option<usize>,
    /// The hunks returned; `None` with [`DiffDetail::Stats`].
    pub hunks: Option<Vec<DiffHunk>>,
    /// The number of hunks of the file (known when hunks were read).
    pub hunk_count: Option<usize>,
    /// The first hunk returned (non-zero when the page continues a file).
    pub first_hunk: usize,
    /// More hunks follow on the next page.
    pub hunks_truncated: bool,
}

/// The totals of a diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffTotals {
    /// Files with a change.
    pub files: usize,
    /// Per status.
    pub added: usize,
    /// Deleted files.
    pub deleted: usize,
    /// Modified files.
    pub modified: usize,
    /// Renamed files.
    pub renamed: usize,
    /// Copied files.
    pub copied: usize,
    /// Files with a changed type.
    pub type_changed: usize,
    /// Lines added over the files counted.
    pub insertions: usize,
    /// Lines removed over the files counted.
    pub deletions: usize,
    /// Binary files among those counted.
    pub binary_files: usize,
    /// How many files the line counts cover; less than `files` when the time budget ran out.
    pub counted_files: usize,
}

/// A page of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffResult {
    /// The commit of the old side; `None` for the empty tree.
    pub old: Option<ObjectId>,
    /// The commit of the new side.
    pub new: ObjectId,
    /// The merge base, for [`DiffBase::MergeBase`].
    pub merge_base: Option<ObjectId>,
    /// The totals, when asked for.
    pub totals: Option<DiffTotals>,
    /// The files of the page.
    pub files: Vec<DiffFile>,
    /// Where the next page continues.
    pub next: Option<DiffPosition>,
    /// Inexact rename detection was skipped: this many files would have had to be compared (raise
    /// the limit of the library, or narrow the paths).
    pub rename_limit_needed: Option<usize>,
}

fn mode_text(mode: Option<ferabido::EntryMode>) -> Option<String> {
    mode.map(|m| format!("{:06o}", m.bits()))
}

fn status_of(status: ferabido::DiffStatus) -> FileStatus {
    match status {
        ferabido::DiffStatus::Added => FileStatus::Added,
        ferabido::DiffStatus::Deleted => FileStatus::Deleted,
        ferabido::DiffStatus::TypeChanged => FileStatus::TypeChanged,
        ferabido::DiffStatus::Renamed => FileStatus::Renamed,
        ferabido::DiffStatus::Copied => FileStatus::Copied,
        _ => FileStatus::Modified,
    }
}

/// The path an entry is listed and paged under.
fn entry_path(entry: &ferabido::DiffEntry) -> String {
    match entry.status() {
        ferabido::DiffStatus::Deleted => lossy(entry.old_path()),
        _ => lossy(entry.new_path()),
    }
}

/// The old side of a diff: its commit, its tree and the merge base.
type OldSide = (
    Option<ferabido::ObjectId>,
    Option<ferabido::ObjectId>,
    Option<ferabido::ObjectId>,
);

fn base_of(repo: &ferabido::Repository, new: &rev::Revision, old: &DiffBase) -> Result<OldSide, GitError> {
    match old {
        DiffBase::Revision(spec) => {
            let r = rev::resolve(repo, spec)?;
            Ok((Some(r.commit.0), Some(r.tree.0), None))
        }
        DiffBase::MergeBase(spec) => {
            let r = rev::resolve(repo, spec)?;
            match repo.merge_base(&r.commit.0, &new.commit.0)? {
                Some(base) => {
                    let tree = repo.find_commit(&base)?.tree;
                    Ok((Some(base), Some(tree), Some(base)))
                }
                None => Err(GitError::NoMergeBase),
            }
        }
        DiffBase::Parent(index) => {
            let commit = repo.find_commit(&new.commit.0)?;
            match commit.parents.get(*index) {
                Some(parent) => {
                    let tree = repo.find_commit(parent)?.tree;
                    Ok((Some(*parent), Some(tree), None))
                }
                None if commit.parents.is_empty() && *index == 0 => Ok((None, None, None)),
                None => Err(GitError::RevisionNotFound),
            }
        }
    }
}

fn diff_page(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &DiffRequest,
) -> Result<DiffResult, GitError> {
    let new = rev::resolve(repo, &request.new)?;
    let (old_commit, old_tree, merge_base) = base_of(repo, &new, &request.old)?;
    let mut options = ferabido::DiffOptions::tree_to_tree(old_tree, Some(new.tree.0))
        .renames(request.renames || request.copies)
        .copies(request.copies)
        .context_lines(request.context)
        .ignore_blank_lines(request.ignore_blank_lines)
        .cancel(cancel.clone());
    match request.whitespace {
        Whitespace::Exact => {}
        Whitespace::IgnoreAll => options = options.ignore_all_space(true),
        Whitespace::IgnoreChange => options = options.ignore_whitespace_change(true),
        Whitespace::IgnoreAtEol => options = options.ignore_space_at_eol(true),
    }
    if !request.paths.is_empty() {
        let mut specs = Vec::new();
        for path in &request.paths {
            split_path(path)?;
            specs.push(format!(":(literal){}", path.trim_matches('/')));
        }
        options = options.pathspec(specs);
    }
    let diff = repo.diff(options)?;
    let entries: Vec<&ferabido::DiffEntry> = diff.entries().collect();
    let ignoring = request.whitespace != Whitespace::Exact || request.ignore_blank_lines;

    let totals = if request.totals {
        Some(totals_of(&diff, &entries, cancel, request.totals_budget)?)
    } else {
        None
    };

    let start = match &request.after {
        Some(after) => entries
            .iter()
            .position(|e| entry_path(e) == after.path)
            .ok_or(GitError::InvalidCursor)?,
        None => 0,
    };
    let mut skip_hunks = request.after.as_ref().map_or(0, |a| a.hunk);

    let files_limit = request.files.max(1);
    let mut lines_left = request.max_lines.max(1);
    let mut files: Vec<DiffFile> = Vec::new();
    let mut next = None;
    let mut index = start;
    while index < entries.len() {
        check_cancel(cancel)?;
        let entry = entries[index];
        if files.len() == files_limit || (lines_left == 0 && !files.is_empty()) {
            next = Some(DiffPosition {
                path: entry_path(entry),
                hunk: 0,
            });
            break;
        }
        let mut file = file_of(entry);
        let first = std::mem::take(&mut skip_hunks);
        match request.detail {
            DiffDetail::Stats => {
                match diff.file_stats(entry)? {
                    Some(stats) => {
                        file.binary = stats.binary;
                        if !stats.binary {
                            file.insertions = Some(stats.insertions);
                            file.deletions = Some(stats.deletions);
                        }
                    }
                    None if ignoring => {
                        index += 1;
                        continue;
                    }
                    None => {}
                }
                index += 1;
                files.push(file);
            }
            DiffDetail::Hunks | DiffDetail::IntraLine => {
                let patch = diff.patch(entry)?;
                if ignoring && patch.as_bytes().is_empty() {
                    index += 1;
                    continue;
                }
                file.binary = patch.is_binary();
                let mut returned = Vec::new();
                let mut total = 0usize;
                let (mut added, mut removed) = (0usize, 0usize);
                let mut stopped_at = None;
                if !file.binary {
                    for (i, hunk) in patch.hunks().enumerate() {
                        total += 1;
                        let mut lines: Vec<DiffLine> = Vec::new();
                        let mut cut = false;
                        for line in hunk.lines() {
                            let kind = match line.origin {
                                ferabido::LineOrigin::Addition => {
                                    added += 1;
                                    LineKind::Addition
                                }
                                ferabido::LineOrigin::Deletion => {
                                    removed += 1;
                                    LineKind::Deletion
                                }
                                ferabido::LineOrigin::NoNewlineAtEnd => LineKind::NoNewline,
                                _ => LineKind::Context,
                            };
                            if i < first || stopped_at.is_some() {
                                continue;
                            }
                            if lines.len() >= request.max_hunk_lines.max(1) {
                                cut = true;
                                continue;
                            }
                            lines.push(DiffLine {
                                kind,
                                text: lossy(line.content),
                                changes: Vec::new(),
                            });
                        }
                        if i < first || stopped_at.is_some() {
                            continue;
                        }
                        // Every page has a hunk; later hunks must fit what is left.
                        if (!returned.is_empty() || !files.is_empty()) && lines.len() > lines_left {
                            stopped_at = Some(i);
                            continue;
                        }
                        lines_left = lines_left.saturating_sub(lines.len());
                        if request.detail == DiffDetail::IntraLine {
                            mark_changes(&mut lines);
                        }
                        returned.push(DiffHunk {
                            index: i,
                            old_start: hunk.old_start(),
                            old_lines: hunk.old_lines(),
                            new_start: hunk.new_start(),
                            new_lines: hunk.new_lines(),
                            heading: lossy(hunk.heading()),
                            lines,
                            truncated: cut,
                        });
                    }
                    file.insertions = Some(added);
                    file.deletions = Some(removed);
                }
                file.first_hunk = first;
                file.hunk_count = Some(total);
                if let Some(at) = stopped_at {
                    next = Some(DiffPosition {
                        path: entry_path(entry),
                        hunk: at,
                    });
                    if returned.is_empty() {
                        // Nothing of the file fits: it starts the next page.
                        break;
                    }
                    file.hunks_truncated = true;
                    file.hunks = Some(returned);
                    files.push(file);
                    break;
                }
                file.hunks = Some(returned);
                index += 1;
                files.push(file);
            }
        }
    }
    Ok(DiffResult {
        old: old_commit.map(ObjectId::from_ferabido),
        new: new.commit,
        merge_base: merge_base.map(ObjectId::from_ferabido),
        totals,
        files,
        next,
        rename_limit_needed: diff.rename_limit_needed(),
    })
}

fn file_of(entry: &ferabido::DiffEntry) -> DiffFile {
    let status = status_of(entry.status());
    let renamed = matches!(status, FileStatus::Renamed | FileStatus::Copied);
    DiffFile {
        path: entry_path(entry),
        old_path: renamed.then(|| lossy(entry.old_path())),
        status,
        similarity: entry.similarity(),
        old_mode: mode_text(entry.old_mode()),
        new_mode: mode_text(entry.new_mode()),
        old_id: entry.old_id().map(ObjectId::from_ferabido),
        new_id: entry.new_id().map(ObjectId::from_ferabido),
        binary: false,
        insertions: None,
        deletions: None,
        hunks: None,
        hunk_count: None,
        first_hunk: 0,
        hunks_truncated: false,
    }
}

fn totals_of(
    diff: &ferabido::Diff<'_>,
    entries: &[&ferabido::DiffEntry],
    cancel: &ferabido::Cancel,
    budget: Duration,
) -> Result<DiffTotals, GitError> {
    let mut totals = DiffTotals::default();
    let started = Instant::now();
    let mut out_of_time = false;
    for entry in entries {
        check_cancel(cancel)?;
        if !out_of_time && started.elapsed() > budget {
            out_of_time = true;
        }
        let stats = if out_of_time {
            None
        } else {
            diff.file_stats(entry)?
        };
        if !out_of_time && stats.is_none() {
            // Every difference of the file is ignored by the white space options: it is not a change.
            continue;
        }
        totals.files += 1;
        match status_of(entry.status()) {
            FileStatus::Added => totals.added += 1,
            FileStatus::Deleted => totals.deleted += 1,
            FileStatus::Modified => totals.modified += 1,
            FileStatus::Renamed => totals.renamed += 1,
            FileStatus::Copied => totals.copied += 1,
            FileStatus::TypeChanged => totals.type_changed += 1,
        }
        if let Some(stats) = stats {
            totals.counted_files += 1;
            if stats.binary {
                totals.binary_files += 1;
            } else {
                totals.insertions += stats.insertions;
                totals.deletions += stats.deletions;
            }
        }
    }
    Ok(totals)
}

/// Marks the changed parts of lines that pair up: within a block of deletions followed by additions the
/// i-th deleted line pairs with the i-th added line. The changed part of a pair is what lies between the
/// text both lines start with and the text both end with (in characters). A pair that shares less than
/// a quarter of the shorter line is a rewrite and is not marked.
fn mark_changes(lines: &mut [DiffLine]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != LineKind::Deletion {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Deletion {
            i += 1;
        }
        let add_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Addition {
            i += 1;
        }
        let pairs = (add_start - del_start).min(i - add_start);
        for p in 0..pairs {
            let (d, a) = (del_start + p, add_start + p);
            let (old, new) = (
                lines[d].text.chars().collect::<Vec<_>>(),
                lines[a].text.chars().collect::<Vec<_>>(),
            );
            let prefix = old.iter().zip(&new).take_while(|(x, y)| x == y).count();
            let suffix = old[prefix..]
                .iter()
                .rev()
                .zip(new[prefix..].iter().rev())
                .take_while(|(x, y)| x == y)
                .count();
            let shorter = old.len().min(new.len());
            if shorter == 0 || (prefix + suffix) * 4 < shorter {
                continue;
            }
            if prefix < old.len() - suffix {
                lines[d].changes.push((prefix, old.len() - suffix));
            }
            if prefix < new.len() - suffix {
                lines[a].changes.push((prefix, new.len() - suffix));
            }
        }
    }
}

impl RepoStorage {
    /// One page of the diff between two commits (see the module documentation).
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::NoMergeBase`] (the
    /// three-dot form of unrelated histories), [`GitError::InvalidPath`], [`GitError::InvalidCursor`] (the
    /// position names no file of this diff), [`GitError::NotFound`], [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn diff(
        &self,
        id: impl Into<RepoKey>,
        request: DiffRequest,
        deadline: impl Into<Deadline>,
    ) -> Result<DiffResult, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "diff", deadline, move |repo, cancel| {
                diff_page(repo, cancel, &request)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: LineKind, text: &str) -> DiffLine {
        DiffLine {
            kind,
            text: text.to_owned(),
            changes: Vec::new(),
        }
    }

    #[test]
    fn changed_parts_are_marked_for_paired_lines() {
        let mut lines = vec![
            line(LineKind::Context, "ctx"),
            line(LineKind::Deletion, "let total = a + b;"),
            line(LineKind::Deletion, "unrelated line one"),
            line(LineKind::Addition, "let total = a + c;"),
            line(LineKind::Addition, "completely new text!"),
            line(LineKind::Addition, "extra"),
        ];
        mark_changes(&mut lines);
        assert_eq!(lines[1].changes, [(16, 17)]);
        assert_eq!(lines[3].changes, [(16, 17)]);
        assert!(lines[2].changes.is_empty(), "a rewrite is not marked");
        assert!(lines[4].changes.is_empty());
        assert!(lines[5].changes.is_empty(), "an unpaired line is not marked");
        assert!(lines[0].changes.is_empty());
    }

    #[test]
    fn characters_not_bytes_are_counted() {
        let mut lines = vec![
            line(LineKind::Deletion, "größe = 1"),
            line(LineKind::Addition, "größe = 22"),
        ];
        mark_changes(&mut lines);
        assert_eq!(lines[0].changes, [(8, 9)]);
        assert_eq!(lines[1].changes, [(8, 10)]);
    }
}
