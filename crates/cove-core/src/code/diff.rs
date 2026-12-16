//! Diffs and comparisons (E07.4): one structured diff model for every interface.
//!
//! [`get_diff`] shows what a commit changed (against its first parent, or another parent, or the empty
//! tree for a root commit); [`compare`] shows what lies between two revisions, with the two-dot form
//! (`base..head` as a diff of the two trees) or the three-dot form (what `head` did since the merge base),
//! plus the commits of `head` that `base` lacks. Both return a [`Diff`]:
//!
//! - **statistics first**: [`DiffTotals`] (files per status, lines added and removed, binary files) over
//!   the whole diff, counted within a time budget (`counted_files` tells when it ran out);
//! - **files** as a [`Page`] in path order, each with its status, modes, ids, line counts, rename or copy
//!   source with similarity, a binary marker and, on request, **hunks** with their lines and, with
//!   [`DiffDetail::IntraLine`], the changed parts of paired lines;
//! - **limits with cursors**: a page ends after `files` files or `max_lines` diff lines. The cursor is the
//!   position of the first file (and hunk) not returned, so a file with hundreds of hunks is paged by
//!   hunks. A hunk of more than 1,000 lines is cut (`truncated`). A cursor is tied to the two commits (a
//!   branch that moves between pages does not change the diff being read) and to the options of the first
//!   request.
//!
//! Content is read for the files of the returned page only: a 5,000-file diff is never loaded at once.

use cove_git::code as git;
use serde::{Deserialize, Serialize};

use super::history::count_for;
use super::{
    Commit, GIT_TIMEOUT, ListCommits, ResolvedRevision, authorize, git_error, list_commits_for, path_of,
    revision_of,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes as base_codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;

/// The default and the largest number of files in a page.
pub const DEFAULT_DIFF_FILES: u32 = 50;
/// See [`DEFAULT_DIFF_FILES`].
pub const MAX_DIFF_FILES: u32 = 300;
/// The default and the largest number of diff lines in a page.
pub const DEFAULT_DIFF_LINES: u32 = 2000;
/// See [`DEFAULT_DIFF_LINES`].
pub const MAX_DIFF_LINES: u32 = 20_000;
/// A hunk with more lines is cut.
pub const MAX_HUNK_LINES: usize = 1000;
/// The most lines of context.
pub const MAX_CONTEXT: u32 = 25;
/// The most paths a diff may be limited to.
const MAX_PATHS: usize = 20;
/// How long counting the totals may take.
const TOTALS_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
/// The default and the largest number of commits a comparison lists on its first page.
pub const DEFAULT_COMPARE_COMMITS: u32 = 20;
/// See [`DEFAULT_COMPARE_COMMITS`].
pub const MAX_COMPARE_COMMITS: u32 = 100;
const DIFF_LIST: &str = "diff";

/// How much of each file is returned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffDetail {
    /// Status, modes, ids and line counts only ("statistics before patches").
    #[default]
    Stats,
    /// And the hunks with their lines.
    Hunks,
    /// And the changed parts of paired lines.
    IntraLine,
}

/// How white space is treated when lines are compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whitespace {
    /// Every difference counts.
    #[default]
    Exact,
    /// Ignore all white space.
    IgnoreAll,
    /// Ignore changes in the amount of white space.
    IgnoreChange,
    /// Ignore white space at the end of lines.
    IgnoreAtEol,
}

/// What to show of a diff and which page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffView {
    /// Only files below these paths (at most 20; files or directories, taken literally).
    pub paths: Vec<String>,
    /// Detect renames.
    pub renames: bool,
    /// Detect copies (more expensive).
    pub copies: bool,
    /// White space handling.
    pub whitespace: Whitespace,
    /// Ignore changes whose lines are all blank.
    pub ignore_blank_lines: bool,
    /// Lines of context around changes (3 when absent, at most 25).
    pub context: Option<u32>,
    /// How much of each file.
    pub detail: DiffDetail,
    /// Files per page (50 when absent, at most 300).
    pub files: Option<u32>,
    /// Diff lines per page (2,000 when absent, at most 20,000).
    pub max_lines: Option<u32>,
    /// Count the totals over the whole diff.
    pub totals: bool,
    /// The next page: the cursor of the previous one.
    pub cursor: Option<Cursor>,
}

impl Default for DiffView {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            renames: true,
            copies: false,
            whitespace: Whitespace::Exact,
            ignore_blank_lines: false,
            context: None,
            detail: DiffDetail::Stats,
            files: None,
            max_lines: None,
            totals: true,
            cursor: None,
        }
    }
}

/// How a path changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// New.
    Added,
    /// Gone.
    Deleted,
    /// Content or mode changed.
    Modified,
    /// A file became a link or a submodule or the reverse.
    TypeChanged,
    /// Moved.
    Renamed,
    /// Copied.
    Copied,
}

/// What a line of a hunk is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    /// On both sides.
    Context,
    /// Only on the new side.
    Addition,
    /// Only on the old side.
    Deletion,
    /// "\ No newline at end of file" for the line before.
    NoNewline,
}

/// One line of a hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DiffLine {
    /// What it is.
    pub kind: LineKind,
    /// The text without sign and line end.
    pub text: String,
    /// With [`DiffDetail::IntraLine`]: the changed parts, `(start, end)` in characters of `text`, half open.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<(usize, usize)>,
}

/// A hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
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
    /// The function name shown after the `@@` line.
    pub heading: String,
    /// The lines.
    pub lines: Vec<DiffLine>,
    /// The hunk has more lines than are returned ([`MAX_HUNK_LINES`]).
    pub truncated: bool,
}

/// One changed file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DiffFile {
    /// The path on the new side (the old path of a deleted file).
    pub path: String,
    /// The path on the old side of a renamed or copied file.
    pub old_path: Option<String>,
    /// How it changed.
    pub status: FileStatus,
    /// The similarity of a renamed or copied file, percent.
    pub similarity: Option<u32>,
    /// The mode on the old side (`100644`, `100755`, `120000`, `160000`); absent for a new file.
    pub old_mode: Option<String>,
    /// The mode on the new side; absent for a deleted file.
    pub new_mode: Option<String>,
    /// The blob on the old side (hex).
    pub old_id: Option<String>,
    /// The blob on the new side (hex).
    pub new_id: Option<String>,
    /// A binary file: no line counts and no hunks.
    pub binary: bool,
    /// Lines added.
    pub insertions: Option<usize>,
    /// Lines removed.
    pub deletions: Option<usize>,
    /// The hunks of this page; absent with [`DiffDetail::Stats`].
    pub hunks: Option<Vec<DiffHunk>>,
    /// The number of hunks of the file, when hunks were read.
    pub hunk_count: Option<usize>,
    /// The first hunk of this page (non-zero when the page continues a file).
    pub first_hunk: usize,
    /// More hunks of this file follow on the next page.
    pub hunks_truncated: bool,
}

impl From<git::DiffFile> for DiffFile {
    fn from(f: git::DiffFile) -> Self {
        Self {
            path: f.path,
            old_path: f.old_path,
            status: match f.status {
                git::FileStatus::Added => FileStatus::Added,
                git::FileStatus::Deleted => FileStatus::Deleted,
                git::FileStatus::Modified => FileStatus::Modified,
                git::FileStatus::TypeChanged => FileStatus::TypeChanged,
                git::FileStatus::Renamed => FileStatus::Renamed,
                git::FileStatus::Copied => FileStatus::Copied,
            },
            similarity: f.similarity,
            old_mode: f.old_mode,
            new_mode: f.new_mode,
            old_id: f.old_id.map(|id| id.to_hex()),
            new_id: f.new_id.map(|id| id.to_hex()),
            binary: f.binary,
            insertions: f.insertions,
            deletions: f.deletions,
            hunks: f.hunks.map(|hunks| {
                hunks
                    .into_iter()
                    .map(|h| DiffHunk {
                        index: h.index,
                        old_start: h.old_start,
                        old_lines: h.old_lines,
                        new_start: h.new_start,
                        new_lines: h.new_lines,
                        heading: h.heading,
                        truncated: h.truncated,
                        lines: h
                            .lines
                            .into_iter()
                            .map(|l| DiffLine {
                                kind: match l.kind {
                                    git::LineKind::Context => LineKind::Context,
                                    git::LineKind::Addition => LineKind::Addition,
                                    git::LineKind::Deletion => LineKind::Deletion,
                                    git::LineKind::NoNewline => LineKind::NoNewline,
                                },
                                text: l.text,
                                changes: l.changes,
                            })
                            .collect(),
                    })
                    .collect()
            }),
            hunk_count: f.hunk_count,
            first_hunk: f.first_hunk,
            hunks_truncated: f.hunks_truncated,
        }
    }
}

/// The statistics of a whole diff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DiffTotals {
    /// Files with a change.
    pub files: usize,
    /// New files.
    pub added: usize,
    /// Deleted files.
    pub deleted: usize,
    /// Modified files.
    pub modified: usize,
    /// Renamed files.
    pub renamed: usize,
    /// Copied files.
    pub copied: usize,
    /// Files whose type changed.
    pub type_changed: usize,
    /// Lines added over the files counted.
    pub insertions: usize,
    /// Lines removed over the files counted.
    pub deletions: usize,
    /// Binary files among those counted.
    pub binary_files: usize,
    /// The number of files the line counts cover; less than `files` when counting ran out of time.
    pub counted_files: usize,
    /// Every file is covered.
    pub complete: bool,
}

impl From<git::DiffTotals> for DiffTotals {
    fn from(t: git::DiffTotals) -> Self {
        Self {
            complete: t.counted_files == t.files,
            files: t.files,
            added: t.added,
            deleted: t.deleted,
            modified: t.modified,
            renamed: t.renamed,
            copied: t.copied,
            type_changed: t.type_changed,
            insertions: t.insertions,
            deletions: t.deletions,
            binary_files: t.binary_files,
            counted_files: t.counted_files,
        }
    }
}

impl DiffFile {
    /// The unified diff text of one file of the model, the way `git diff` prints it (modes, renames, `---` and
    /// `+++` lines and hunks); binary files get the `Binary files ... differ` line.
    pub fn write_patch(&self, out: &mut String) {
        use std::fmt::Write as _;
        let old_path = self.old_path.as_deref().unwrap_or(&self.path);
        let _ = writeln!(out, "diff --git a/{old_path} b/{}", self.path);
        match self.status {
            FileStatus::Added => {
                let _ = writeln!(
                    out,
                    "new file mode {}",
                    self.new_mode.as_deref().unwrap_or("100644")
                );
            }
            FileStatus::Deleted => {
                let _ = writeln!(
                    out,
                    "deleted file mode {}",
                    self.old_mode.as_deref().unwrap_or("100644")
                );
            }
            _ => {
                if let (Some(old), Some(new)) = (&self.old_mode, &self.new_mode)
                    && old != new
                {
                    let _ = writeln!(out, "old mode {old}");
                    let _ = writeln!(out, "new mode {new}");
                }
            }
        }
        if matches!(self.status, FileStatus::Renamed | FileStatus::Copied) {
            let verb = if self.status == FileStatus::Renamed {
                "rename"
            } else {
                "copy"
            };
            let _ = writeln!(out, "similarity index {}%", self.similarity.unwrap_or(100));
            let _ = writeln!(out, "{verb} from {old_path}");
            let _ = writeln!(out, "{verb} to {}", self.path);
        }
        let abbrev = |id: &Option<String>| {
            id.as_deref()
                .map_or("0000000".to_owned(), |i| i[..7.min(i.len())].to_owned())
        };
        if self.old_id != self.new_id {
            let mode = if self.status == FileStatus::Added || self.status == FileStatus::Deleted {
                String::new()
            } else {
                format!(" {}", self.new_mode.as_deref().unwrap_or("100644"))
            };
            let _ = writeln!(
                out,
                "index {}..{}{mode}",
                abbrev(&self.old_id),
                abbrev(&self.new_id)
            );
        }
        if self.binary {
            let _ = writeln!(out, "Binary files a/{old_path} and b/{} differ", self.path);
            return;
        }
        let Some(hunks) = &self.hunks else { return };
        if hunks.is_empty() {
            return;
        }
        if self.status == FileStatus::Added {
            let _ = writeln!(out, "--- /dev/null");
        } else {
            let _ = writeln!(out, "--- a/{old_path}");
        }
        if self.status == FileStatus::Deleted {
            let _ = writeln!(out, "+++ /dev/null");
        } else {
            let _ = writeln!(out, "+++ b/{}", self.path);
        }
        let range = |start: u32, lines: u32| {
            if lines == 1 {
                start.to_string()
            } else {
                format!("{start},{lines}")
            }
        };
        for hunk in hunks {
            let heading = if hunk.heading.is_empty() {
                String::new()
            } else {
                format!(" {}", hunk.heading)
            };
            let _ = writeln!(
                out,
                "@@ -{} +{} @@{heading}",
                range(hunk.old_start, hunk.old_lines),
                range(hunk.new_start, hunk.new_lines)
            );
            for line in &hunk.lines {
                match line.kind {
                    LineKind::Context => {
                        let _ = writeln!(out, " {}", line.text);
                    }
                    LineKind::Addition => {
                        let _ = writeln!(out, "+{}", line.text);
                    }
                    LineKind::Deletion => {
                        let _ = writeln!(out, "-{}", line.text);
                    }
                    LineKind::NoNewline => {
                        let _ = writeln!(out, "\\ No newline at end of file");
                    }
                }
            }
        }
    }
}

/// A page of a diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Diff {
    /// The commit of the old side (hex); absent for the empty tree (a root commit).
    pub old: Option<String>,
    /// The commit of the new side (hex).
    pub new: String,
    /// The merge base (hex) of a three-dot comparison.
    pub merge_base: Option<String>,
    /// The statistics of the whole diff, when asked for.
    pub totals: Option<DiffTotals>,
    /// The files of this page, in path order; the cursor continues after the last file or inside it.
    pub files: Page<DiffFile>,
    /// Inexact rename detection was skipped for lack of a limit: this many files would have had to be
    /// compared.
    pub rename_limit_needed: Option<usize>,
}

/// What the cursor of a diff holds.
#[derive(Serialize, Deserialize)]
struct DiffCursor {
    /// Fingerprint of the options of the first request.
    f: String,
    /// The new commit.
    n: String,
    /// The old commit; absent for the empty tree.
    o: Option<String>,
    /// The merge base, to report it again.
    m: Option<String>,
    /// The base commit of a comparison (the old side of a three-dot comparison is the merge base).
    b: Option<String>,
    /// The position.
    p: String,
    h: usize,
}

fn fingerprint(repo: i64, view: &DiffView, paths: &[String], extra: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let text = format!(
        "{repo}\0{}\0{}\0{}\0{:?}\0{:?}\0{}\0{:?}\0{:?}\0{}\0{extra}",
        paths.join("\n"),
        view.renames,
        view.copies,
        view.whitespace,
        view.context,
        view.ignore_blank_lines,
        view.detail,
        view.files,
        view.max_lines.unwrap_or(0),
    );
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn is_object_name(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Where a diff page starts: the sides and the position.
struct Sides {
    old: git::DiffBase,
    new: String,
    merge_base: Option<String>,
    base_commit: Option<String>,
    after: Option<git::DiffPosition>,
}

async fn page(
    ctx: &Ctx,
    id: crate::RepoId,
    view: &DiffView,
    paths: Vec<String>,
    print: String,
    sides: Sides,
) -> Result<Diff, Error> {
    let base_commit = sides.base_commit.clone();
    let files = view.files.unwrap_or(DEFAULT_DIFF_FILES).clamp(1, MAX_DIFF_FILES) as usize;
    let max_lines = view
        .max_lines
        .unwrap_or(DEFAULT_DIFF_LINES)
        .clamp(1, MAX_DIFF_LINES) as usize;
    let context = view.context.unwrap_or(3).min(MAX_CONTEXT) as usize;
    let result = ctx
        .repos()
        .diff(
            id.get(),
            git::DiffRequest {
                old: sides.old,
                new: sides.new,
                paths,
                renames: view.renames,
                copies: view.copies,
                whitespace: match view.whitespace {
                    Whitespace::Exact => git::Whitespace::Exact,
                    Whitespace::IgnoreAll => git::Whitespace::IgnoreAll,
                    Whitespace::IgnoreChange => git::Whitespace::IgnoreChange,
                    Whitespace::IgnoreAtEol => git::Whitespace::IgnoreAtEol,
                },
                ignore_blank_lines: view.ignore_blank_lines,
                context,
                detail: match view.detail {
                    DiffDetail::Stats => git::DiffDetail::Stats,
                    DiffDetail::Hunks => git::DiffDetail::Hunks,
                    DiffDetail::IntraLine => git::DiffDetail::IntraLine,
                },
                after: sides.after,
                files,
                max_lines,
                max_hunk_lines: MAX_HUNK_LINES,
                totals: view.totals,
                totals_budget: TOTALS_BUDGET,
            },
            library_deadline(GIT_TIMEOUT + TOTALS_BUDGET),
        )
        .await
        .map_err(|e| match e {
            cove_git::GitError::NoMergeBase => Error::invalid("base", super::codes::NO_MERGE_BASE),
            other => git_error(id, "compute a diff", other),
        })?;
    let merge_base = result.merge_base.map(|m| m.to_hex()).or(sides.merge_base);
    let next_cursor = result.next.map(|next| {
        Cursor::encode(
            DIFF_LIST,
            &DiffCursor {
                f: print.clone(),
                n: result.new.to_hex(),
                o: result.old.map(|o| o.to_hex()),
                m: merge_base.clone(),
                b: base_commit.clone(),
                p: next.path,
                h: next.hunk,
            },
        )
    });
    Ok(Diff {
        old: result.old.map(|o| o.to_hex()),
        new: result.new.to_hex(),
        merge_base,
        totals: result.totals.map(Into::into),
        files: Page {
            items: result.files.into_iter().map(Into::into).collect(),
            next_cursor,
        },
        rename_limit_needed: result.rename_limit_needed,
    })
}

fn paths_of(view: &DiffView) -> Result<Vec<String>, Error> {
    if view.paths.len() > MAX_PATHS {
        return Err(Error::invalid("paths", base_codes::TOO_LONG));
    }
    let mut paths = Vec::new();
    for path in &view.paths {
        let path = path_of(path).map_err(|_| Error::invalid("paths", base_codes::INVALID))?;
        if !path.is_empty() {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// The cursor of `view`, checked against the fingerprint of the request.
fn resume_of(view: &DiffView, print: &str) -> Result<Option<DiffCursor>, Error> {
    let Some(cursor) = &view.cursor else {
        return Ok(None);
    };
    let c: DiffCursor = cursor.decode(DIFF_LIST)?;
    let valid = c.f == print
        && is_object_name(&c.n)
        && c.o.as_deref().is_none_or(is_object_name)
        && c.m.as_deref().is_none_or(is_object_name)
        && c.p.len() <= 8192;
    if valid {
        Ok(Some(c))
    } else {
        Err(Error::invalid("cursor", base_codes::INVALID))
    }
}

/// Input of [`get_diff`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetDiff {
    /// The repository.
    pub repo: RepoRef,
    /// The commit (or branch, tag): `HEAD` when absent.
    pub rev: Option<String>,
    /// Which parent to compare with (0, the first, when absent). A root commit compares with the empty
    /// tree.
    pub parent: Option<usize>,
    /// What to show and which page.
    pub view: DiffView,
}

/// What a commit changed. See the module documentation for the shape of the answer.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision` (`unknown`, `ambiguous`),
/// `parent` (`out_of_range`), `paths`, `cursor`; `DeadlineExceeded`.
pub async fn get_diff(ctx: &Ctx, actor: &Actor, input: GetDiff) -> Result<Diff, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let rev = revision_of(input.rev.as_deref())?;
    let paths = paths_of(&input.view)?;
    let parent = input.parent.unwrap_or(0);
    let print = fingerprint(id.get(), &input.view, &paths, &format!("commit:{rev}:{parent}"));
    let sides = match resume_of(&input.view, &print)? {
        Some(c) => Sides {
            old: match &c.o {
                Some(o) => git::DiffBase::Revision(o.clone()),
                None => git::DiffBase::Parent(0),
            },
            new: c.n,
            merge_base: c.m,
            base_commit: None,
            after: Some(git::DiffPosition { path: c.p, hunk: c.h }),
        },
        None => {
            let resolved = ctx
                .repos()
                .resolve_revision(id.get(), &rev, library_deadline(GIT_TIMEOUT))
                .await
                .map_err(|e| git_error(id, "resolve a revision", e))?;
            Sides {
                old: git::DiffBase::Parent(parent),
                new: resolved.commit.to_hex(),
                merge_base: None,
                base_commit: None,
                after: None,
            }
        }
    };
    // The revision is resolved above: an unknown revision from the diff is the parent.
    page(ctx, id, &input.view, paths, print, sides)
        .await
        .map_err(|e| match e {
            Error::Invalid { ref fields } if fields.iter().any(|f| f.field == "revision") => {
                Error::invalid("parent", base_codes::OUT_OF_RANGE)
            }
            other => other,
        })
}

/// How a comparison looks at the two sides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareMode {
    /// `base..head`: the difference between the two trees, as `git diff base head`.
    TwoDot,
    /// `base...head`: what `head` changed since the merge base of the two, as `git diff base...head`.
    #[default]
    ThreeDot,
}

/// Input of [`compare`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compare {
    /// The repository.
    pub repo: RepoRef,
    /// The base revision.
    pub base: String,
    /// The head revision; `HEAD` when absent.
    pub head: Option<String>,
    /// Two-dot or three-dot semantics.
    pub mode: CompareMode,
    /// What to show of the diff and which page of it.
    pub view: DiffView,
    /// Commits listed on the first page (20 when absent, at most 100); `list_commits` with `rev: head`
    /// and `exclude: [base]` pages through the rest.
    pub commits: Option<u32>,
    /// Count `ahead` and `behind` (each walks the commits that differ; unknown when it takes too long).
    pub with_counts: bool,
}

/// The result of [`compare`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Comparison {
    /// The base, resolved.
    pub base: ResolvedRevision,
    /// The head, resolved.
    pub head: ResolvedRevision,
    /// Two-dot or three-dot.
    pub mode: CompareMode,
    /// The merge base of the two (hex), when they have one.
    pub merge_base: Option<String>,
    /// Commits of `head` that `base` lacks, when asked for.
    pub ahead: Option<u64>,
    /// Commits of `base` that `head` lacks, when asked for.
    pub behind: Option<u64>,
    /// The first commits of `head` that `base` lacks, newest first (empty on later diff pages).
    pub commits: Page<Commit>,
    /// The diff: `base` against `head` (two-dot) or the merge base against `head` (three-dot).
    pub diff: Diff,
}

async fn resolve_side(
    ctx: &Ctx,
    id: crate::RepoId,
    field: &'static str,
    spec: &str,
) -> Result<git::Revision, Error> {
    ctx.repos()
        .resolve_revision(id.get(), spec, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| match e {
            cove_git::GitError::RevisionNotFound => Error::invalid(field, base_codes::UNKNOWN),
            cove_git::GitError::AmbiguousRevision => Error::invalid(field, super::codes::AMBIGUOUS),
            other => git_error(id, "resolve a revision", other),
        })
}

/// Compares two revisions: the diff, the commits of `head` that `base` lacks and, on request, how far
/// apart they are. Later pages of the diff (`view.cursor`) keep the commits they started from; the commit
/// list is only on the first page.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `base`, `head` (`unknown`,
/// `ambiguous`, `too_long`), `base` (`no_merge_base` for a three-dot comparison of unrelated histories),
/// `paths`, `cursor`; `DeadlineExceeded`.
pub async fn compare(ctx: &Ctx, actor: &Actor, input: Compare) -> Result<Comparison, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let base_spec =
        revision_of(Some(&input.base)).map_err(|_| Error::invalid("base", base_codes::INVALID))?;
    let head_spec =
        revision_of(input.head.as_deref()).map_err(|_| Error::invalid("head", base_codes::INVALID))?;
    let paths = paths_of(&input.view)?;
    let print = fingerprint(
        id.get(),
        &input.view,
        &paths,
        &format!("compare:{base_spec}:{head_spec}:{:?}", input.mode),
    );
    let resume = resume_of(&input.view, &print)?;
    // The sides as the first page saw them: a moved branch must not change a diff being read.
    let (base_rev, head_rev) = match &resume {
        Some(c) => (
            resolve_side(ctx, id, "base", c.b.as_deref().unwrap_or(&base_spec)).await?,
            resolve_side(ctx, id, "head", &c.n).await?,
        ),
        None => (
            resolve_side(ctx, id, "base", &base_spec).await?,
            resolve_side(ctx, id, "head", &head_spec).await?,
        ),
    };
    let (base_commit, head_commit) = (base_rev.commit.to_hex(), head_rev.commit.to_hex());
    let sides = match resume {
        Some(c) => Sides {
            old: git::DiffBase::Revision(c.o.clone().unwrap_or_else(|| base_commit.clone())),
            new: c.n,
            merge_base: c.m,
            base_commit: Some(base_commit.clone()),
            after: Some(git::DiffPosition { path: c.p, hunk: c.h }),
        },
        None => Sides {
            old: match input.mode {
                CompareMode::TwoDot => git::DiffBase::Revision(base_commit.clone()),
                CompareMode::ThreeDot => git::DiffBase::MergeBase(base_commit.clone()),
            },
            new: head_commit.clone(),
            merge_base: None,
            base_commit: Some(base_commit.clone()),
            after: None,
        },
    };
    let first_page = input.view.cursor.is_none();
    let diff = page(ctx, id, &input.view, paths, print, sides).await?;

    let mut commits = Page {
        items: Vec::new(),
        next_cursor: None,
    };
    let (mut ahead, mut behind) = (None, None);
    let mut merge_base = diff.merge_base.clone();
    if first_page {
        let limit = input
            .commits
            .unwrap_or(DEFAULT_COMPARE_COMMITS)
            .clamp(0, MAX_COMPARE_COMMITS);
        if limit > 0 {
            let list = list_commits_for(
                ctx,
                id,
                ListCommits {
                    repo: input.repo.clone(),
                    rev: Some(head_spec.clone()),
                    exclude: vec![base_spec.clone()],
                    path: None,
                    follow: false,
                    author: None,
                    message: None,
                    first_parent: false,
                    with_total: false,
                    page: PageRequest::first().with_limit(limit),
                },
            )
            .await?;
            commits = list.commits;
        }
        if input.with_counts {
            ahead = count_for(ctx, id, &head_commit, std::slice::from_ref(&base_commit), None)
                .await?
                .map(|t| t.count);
            behind = count_for(ctx, id, &base_commit, std::slice::from_ref(&head_commit), None)
                .await?
                .map(|t| t.count);
        }
        if merge_base.is_none() {
            merge_base = ctx
                .repos()
                .merge_base_of(
                    id.get(),
                    &base_commit,
                    &head_commit,
                    library_deadline(GIT_TIMEOUT),
                )
                .await
                .map_err(|e| git_error(id, "find the merge base", e))?
                .map(|m| m.to_hex());
        }
    }
    Ok(Comparison {
        base: base_rev.into(),
        head: head_rev.into(),
        mode: input.mode,
        merge_base,
        ahead,
        behind,
        commits,
        diff,
    })
}
