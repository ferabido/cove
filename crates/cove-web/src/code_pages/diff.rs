//! The diff component (E07.21, E07.23): unified and split views of the structured diff model
//! (`cove_core::code::Diff`), reused by the commit page, the compare view and, later, the pull request pages.
//!
//! # Using it
//!
//! A page parses [`DiffQuery`] (`view=split`, `w=1`, `path=`, `cursor=`, `chunk=`) into [`DiffOptions`], asks the
//! service with [`DiffOptions::service_view`] (and, for the tree of changed files, once more with
//! [`DiffOptions::stats_view`] on the first chunk), calls [`build`] and puts the [`DiffBlock`] into a field
//! `diff` of its template, which then includes `code/diff.html`. The page adds `css/code/diff.css` and
//! `js/diff.js` to its head. [`routes`] serves the fragment of the lazily expanded context.
//!
//! # What the view does
//!
//! - **Highlighting of both sides.** The lines of one hunk are rebuilt into the text of the old side (context and
//!   deleted lines) and of the new side (context and added lines); each is highlighted as a unit by
//!   `cove-markup`, cached by blob id and line range (the text of a range of a blob never changes), so a
//!   multi-line comment or string inside a hunk is coloured correctly. Highlighting happens on the blocking pool.
//! - **Intra-line changes.** The `(start, end)` marks of the service (characters of the line text) are laid over
//!   the highlighted HTML as `<mark class="diff-ch">`, closed and reopened around every tag so the markup stays
//!   well nested ([`mark_changes`]).
//! - **Lazily expandable context.** The hidden lines before, between and after hunks are *gaps*. A gap is a
//!   `<tbody id="gap-F-K">` with a link per direction to `/{owner}/{repo}/-/diff-context`; with JavaScript
//!   (`js/diff.js`) the response replaces the gap in place, without it the link opens that page, which shows the
//!   lines. A gap of at most [`GAP_ALL_MAX`] lines expands at once, a larger one by [`GAP_STEP`] lines from
//!   either side, the end of a file is unknown and expands downwards only. Lines are read from the new side
//!   (`code::read_file` at the new commit); the old line numbers follow from the offset of the hunk next to it.
//! - **Images.** A changed image (by extension) shows the old and the new version side by side, from the raw
//!   endpoint.
//! - **Collapse.** Every file is a `<details>`; the "viewed" marks of `js/diff.js` collapse it as well.
//! - **Beyond the limits.** A page of the service ends after 50 files or 2,000 diff lines; the next chunk is a
//!   link with the cursor (`#diff-chunk-N`) that `js/diff.js` loads in place (`?cursor=...&chunk=N`), so a
//!   5,000-file diff is a sequence of small pages. A file continued on the next chunk shows a note.
//! - **Whitespace toggle and view toggle** are plain links (`w=1`, `view=split`); a single file can be
//!   requested with `path=`.
//! - **Changed-files tree.** The first chunk lists up to [`TREE_FILES`] changed files as nested `<details>`
//!   with links to the file's anchor (or, for a file that is on a later chunk, to `?path=`); a list longer
//!   than that ends with a note. Works without JavaScript; `js/diff.js` adds viewed marks and `j`/`k`.
//!
//! The expansion fragment is a complete page (the runtime takes the element `#gap-F-K` from it), as the other
//! fragments of the code pages are.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{
    self, Diff, DiffDetail, DiffFile, DiffHunk, DiffView as ServiceView, FileStatus, LineKind, LineRange,
    ReadFile, Whitespace,
};
use cove_core::{Ctx, Cursor, Error};
use cove_markup::HighlightedCode;
use serde::Deserialize;

use super::file::HIGHLIGHTER;
use super::raw::{Media, type_of_name};
use super::{enc_path, finish, not_found, request_uri};
use crate::i18n;
use crate::pages::repo_header;
use crate::pages::shell::Shell;
use crate::render;

/// A gap of at most this many hidden lines expands in one step.
pub(crate) const GAP_ALL_MAX: u32 = 100;
/// A larger gap, or the unknown end of a file, expands by this many lines per click.
pub(crate) const GAP_STEP: u32 = 50;
/// The most lines one expansion request may read.
const EXPAND_MAX: u32 = 200;
/// The files the tree beside the diff lists.
pub(crate) const TREE_FILES: usize = 300;
/// A tree with at most this many files is open; a larger one shows its first level.
const TREE_OPEN_ALL: usize = 60;
/// Lines of context of a diff (the service's default; the expansion fills in the rest).
const CONTEXT: u32 = 3;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/-/diff-context", get(context_fragment))
}

// ---------------------------------------------------------------------------------------------------
// Options and links

/// The query parameters of a page that shows a diff.
#[derive(Default, Deserialize)]
pub(crate) struct DiffQuery {
    /// `split`; anything else is the unified view.
    #[serde(default)]
    pub(crate) view: String,
    /// `1`: ignore white space.
    #[serde(default)]
    pub(crate) w: String,
    /// The cursor of a later chunk.
    #[serde(default)]
    pub(crate) cursor: String,
    /// The number of the chunk (for the element ids), 0 for the first.
    #[serde(default)]
    pub(crate) chunk: String,
    /// Only this path (a file or a directory).
    #[serde(default)]
    pub(crate) path: String,
}

/// What the viewer chose, parsed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiffOptions {
    pub(crate) split: bool,
    pub(crate) ignore_ws: bool,
    pub(crate) cursor: Option<String>,
    pub(crate) chunk: u32,
    pub(crate) path: Option<String>,
}

impl DiffOptions {
    pub(crate) fn from_query(query: &DiffQuery) -> DiffOptions {
        let cursor = (!query.cursor.is_empty() && query.cursor.parse::<Cursor>().is_ok())
            .then(|| query.cursor.clone());
        DiffOptions {
            split: query.view == "split",
            ignore_ws: !query.w.is_empty() && query.w != "0",
            chunk: if cursor.is_some() {
                query.chunk.parse::<u32>().unwrap_or(1).clamp(1, 10_000)
            } else {
                0
            },
            cursor,
            path: (!query.path.is_empty() && query.path.len() <= 4096).then(|| query.path.clone()),
        }
    }

    /// The first chunk (no cursor).
    pub(crate) fn is_first(&self) -> bool {
        self.cursor.is_none()
    }

    fn whitespace(&self) -> Whitespace {
        if self.ignore_ws {
            Whitespace::IgnoreAll
        } else {
            Whitespace::Exact
        }
    }

    /// The service's view for the chunk: hunks with intra-line marks, totals on the first chunk.
    pub(crate) fn service_view(&self) -> ServiceView {
        ServiceView {
            detail: DiffDetail::IntraLine,
            whitespace: self.whitespace(),
            paths: self.path.iter().cloned().collect(),
            totals: self.cursor.is_none(),
            cursor: self.cursor.as_deref().and_then(|c| c.parse().ok()),
            ..ServiceView::default()
        }
    }

    /// The view for the tree of changed files: statistics only, 300 files, no totals.
    pub(crate) fn stats_view(&self) -> ServiceView {
        ServiceView {
            detail: DiffDetail::Stats,
            whitespace: self.whitespace(),
            paths: self.path.iter().cloned().collect(),
            totals: false,
            files: Some(TREE_FILES as u32),
            ..ServiceView::default()
        }
    }

    /// The query pairs that carry these options (not the cursor).
    fn pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = Vec::new();
        if self.split {
            pairs.push(("view", "split".to_owned()));
        }
        if self.ignore_ws {
            pairs.push(("w", "1".to_owned()));
        }
        if let Some(path) = &self.path {
            pairs.push(("path", path.clone()));
        }
        pairs
    }
}

/// The URL of the page that shows the diff, to build the links that keep its state (toggles, chunks, paths).
#[derive(Clone, Debug)]
pub(crate) struct PageUrl {
    /// The path of the page, without query.
    pub(crate) path: String,
    /// Query pairs the page needs itself (a parent number, say).
    pub(crate) extra: Vec<(&'static str, String)>,
    /// Where a line's "comment" link leads (the pull request files tab): the page URL with a query to which
    /// `&path=..&side=..&line=..` is appended. `None`: no such links.
    pub(crate) comment: Option<String>,
}

impl PageUrl {
    pub(crate) fn new(path: impl Into<String>) -> PageUrl {
        PageUrl {
            path: path.into(),
            extra: Vec::new(),
            comment: None,
        }
    }

    pub(crate) fn with_extra(mut self, key: &'static str, value: impl Into<String>) -> PageUrl {
        self.extra.push((key, value.into()));
        self
    }

    /// The base of the comment links of `path` (empty when the page has none).
    fn comment_for(&self, path: &str) -> String {
        self.comment.as_ref().map_or_else(String::new, |base| {
            format!(
                "{base}&{}",
                serde_urlencoded::to_string([("cpath", path)]).unwrap_or_default()
            )
        })
    }

    fn url(&self, pairs: &[(&str, String)]) -> String {
        let mut all: Vec<(&str, &str)> = self.extra.iter().map(|(k, v)| (*k, v.as_str())).collect();
        all.extend(pairs.iter().map(|(k, v)| (*k, v.as_str())));
        if all.is_empty() {
            self.path.clone()
        } else {
            format!(
                "{}?{}",
                self.path,
                serde_urlencoded::to_string(all).unwrap_or_default()
            )
        }
    }

    fn with_opts(&self, opts: &DiffOptions) -> String {
        self.url(&opts.pairs())
    }
}

// ---------------------------------------------------------------------------------------------------
// The view model

/// One row of the unified view.
pub(crate) struct Row {
    /// `ctx`, `add`, `del` or `nonl`.
    pub(crate) kind: &'static str,
    /// The line number on the old side; 0 for none.
    pub(crate) old: u32,
    /// The line number on the new side; 0 for none.
    pub(crate) new: u32,
    /// Highlighted and escaped HTML of the line (marks of the changed parts inside).
    pub(crate) html: String,
}

/// One side of a row of the split view.
pub(crate) struct Side {
    pub(crate) kind: &'static str,
    pub(crate) n: u32,
    pub(crate) html: String,
}

/// One row of the split view; `note` replaces both sides ("no newline at end of file").
pub(crate) struct SplitRow {
    pub(crate) left: Option<Side>,
    pub(crate) right: Option<Side>,
    pub(crate) note: bool,
}

pub(crate) struct Hunk {
    /// `@@ -1,3 +1,4 @@ heading`.
    pub(crate) header: String,
    pub(crate) rows: Vec<Row>,
    pub(crate) split: Vec<SplitRow>,
    /// The hunk was cut at the service's limit.
    pub(crate) truncated: bool,
}

/// Hidden lines between (or around) hunks and the links that load them.
pub(crate) struct Gap {
    /// The id of the `<tbody>`.
    pub(crate) id: String,
    /// The number of hidden lines; 0 when it is not known (after the last hunk).
    pub(crate) hidden: i64,
    pub(crate) all: Option<String>,
    pub(crate) up: Option<String>,
    pub(crate) down: Option<String>,
}

/// A hunk or a gap, in file order.
pub(crate) struct Section {
    pub(crate) gap: Option<Gap>,
    pub(crate) hunk: Option<Hunk>,
}

pub(crate) struct ImageCompare {
    pub(crate) old: Option<String>,
    pub(crate) new: Option<String>,
}

pub(crate) struct FileView {
    /// The anchor.
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) old_path: Option<String>,
    /// `added`, `deleted`, `modified`, `renamed`, `copied` or `typechanged`.
    pub(crate) status: &'static str,
    pub(crate) status_label: String,
    pub(crate) similarity: Option<u32>,
    pub(crate) insertions: String,
    pub(crate) deletions: String,
    pub(crate) mode_note: Option<String>,
    pub(crate) binary: bool,
    pub(crate) image: Option<ImageCompare>,
    pub(crate) sections: Vec<Section>,
    /// The file continues on the next chunk.
    pub(crate) continues: bool,
    /// This chunk continues a file of the previous one.
    pub(crate) continued: bool,
    /// The previous and the next file of the chunk, as anchors.
    pub(crate) prev: Option<String>,
    pub(crate) next: Option<String>,
    /// The base of the "comment on this line" links (`""`: none); the template appends `&side=..&line=..`.
    pub(crate) comment_url: String,
    /// Trusted HTML shown after the file's table (the review threads of a pull request).
    pub(crate) after: String,
    /// The blob of the file's new side (empty for a deleted file): what a viewed mark refers to.
    pub(crate) blob: String,
    /// The server-side viewed mark of the file (pull request files tab), when the page keeps them.
    pub(crate) viewed: Option<ViewedMark>,
}

/// A viewed mark kept on the server: the form that toggles it and its state.
pub(crate) struct ViewedMark {
    pub(crate) action: String,
    /// The file is marked and has not changed since.
    pub(crate) on: bool,
    /// The file is marked but changed since.
    pub(crate) stale: bool,
    /// Where to return after the form.
    pub(crate) back: String,
}

pub(crate) struct TotalsView {
    pub(crate) files: i64,
    pub(crate) insertions: usize,
    pub(crate) deletions: usize,
    /// The line counts cover fewer files than there are.
    pub(crate) partial: bool,
}

pub(crate) struct MoreView {
    /// `diff-chunk-N`: the element the next chunk replaces.
    pub(crate) id: String,
    pub(crate) url: String,
}

pub(crate) struct Toolbar {
    pub(crate) split: bool,
    pub(crate) ignore_ws: bool,
    pub(crate) unified_url: String,
    pub(crate) split_url: String,
    pub(crate) whitespace_url: String,
    /// `Some((path, url that shows everything))` when one path was asked for.
    pub(crate) path_filter: Option<(String, String)>,
}

/// What `code/diff.html` shows.
pub(crate) struct DiffBlock {
    pub(crate) toolbar: Toolbar,
    pub(crate) split: bool,
    pub(crate) totals: Option<TotalsView>,
    /// The chunk's element id, `diff-chunk-N`.
    pub(crate) chunk_id: String,
    pub(crate) first: bool,
    pub(crate) files: Vec<FileView>,
    pub(crate) more: Option<MoreView>,
    /// The tree of changed files (nested HTML built from escaped names); empty when there is none.
    pub(crate) tree: String,
    pub(crate) tree_count: i64,
    /// Files beyond the tree's limit.
    pub(crate) tree_more: i64,
    pub(crate) rename_limit: bool,
    pub(crate) empty: bool,
    /// How many of the files are marked viewed on the server (pull request files tab).
    pub(crate) viewed_total: i64,
}

// ---------------------------------------------------------------------------------------------------
// Building the view

/// Where the diff is, for the links of the view.
pub(crate) struct Source<'a> {
    pub(crate) owner: &'a str,
    pub(crate) name: &'a str,
    pub(crate) page: PageUrl,
}

#[derive(Clone)]
struct Env {
    owner: String,
    name: String,
    /// The new commit (full id): the gaps read their lines from it.
    commit: String,
    split: bool,
}

/// The element id of a file: stable for a path, so a link into a diff survives reloads.
pub(crate) fn file_id(path: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in path.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("diff-{hash:08x}")
}

/// Builds the view of a chunk of a diff. `stats` is the statistics-only listing of all changed files for the
/// tree (first chunk only; without it the tree lists the files of this chunk).
pub(crate) async fn build(
    source: &Source<'_>,
    diff: &Diff,
    stats: Option<&Diff>,
    opts: &DiffOptions,
) -> DiffBlock {
    let env = Env {
        owner: source.owner.to_owned(),
        name: source.name.to_owned(),
        commit: diff.new.clone(),
        split: opts.split,
    };
    let items = diff.files.items.clone();
    let bodies: Vec<Body> = {
        let env = env.clone();
        tokio::task::spawn_blocking(move || items.iter().map(|file| body_of(&env, file)).collect())
            .await
            .unwrap_or_default()
    };
    let mut files: Vec<FileView> = Vec::with_capacity(bodies.len());
    for (file, body) in diff.files.items.iter().zip(bodies) {
        files.push(file_view(source, diff, file, body));
    }
    let ids: Vec<String> = files.iter().map(|f| f.id.clone()).collect();
    for (i, file) in files.iter_mut().enumerate() {
        file.prev = i.checked_sub(1).map(|p| ids[p].clone());
        file.next = ids.get(i + 1).cloned();
    }

    let first = opts.is_first();
    let (tree, tree_count, tree_more) = if first && !files.is_empty() {
        let listing = stats.unwrap_or(diff);
        tree_of(source, opts, listing, &diff.files.items)
    } else {
        (String::new(), 0, 0)
    };
    let totals = diff.totals.as_ref().map(|t| TotalsView {
        files: i64::try_from(t.files).unwrap_or(i64::MAX),
        insertions: t.insertions,
        deletions: t.deletions,
        partial: !t.complete,
    });
    let chunk = opts.chunk;
    let more = diff.files.next_cursor.as_ref().map(|cursor| {
        let mut pairs = opts.pairs();
        pairs.push(("cursor", cursor.as_str().to_owned()));
        pairs.push(("chunk", (chunk + 1).to_string()));
        MoreView {
            id: format!("diff-chunk-{}", chunk + 1),
            url: source.page.url(&pairs),
        }
    });
    let toggle = |split: Option<bool>, ws: Option<bool>| {
        let mut o = opts.clone();
        o.cursor = None;
        o.chunk = 0;
        if let Some(split) = split {
            o.split = split;
        }
        if let Some(ws) = ws {
            o.ignore_ws = ws;
        }
        source.page.with_opts(&o)
    };
    let path_filter = opts.path.as_ref().map(|path| {
        let mut o = opts.clone();
        o.path = None;
        o.cursor = None;
        o.chunk = 0;
        (path.clone(), source.page.with_opts(&o))
    });
    DiffBlock {
        toolbar: Toolbar {
            split: opts.split,
            ignore_ws: opts.ignore_ws,
            unified_url: toggle(Some(false), None),
            split_url: toggle(Some(true), None),
            whitespace_url: toggle(None, Some(!opts.ignore_ws)),
            path_filter,
        },
        split: opts.split,
        totals,
        chunk_id: format!("diff-chunk-{chunk}"),
        first,
        empty: files.is_empty() && first,
        viewed_total: 0,
        files,
        more,
        tree,
        tree_count,
        tree_more,
        rename_limit: diff.rename_limit_needed.is_some(),
    }
}

fn status_of(status: FileStatus) -> (&'static str, &'static str) {
    match status {
        FileStatus::Added => ("added", "diff.status_added"),
        FileStatus::Deleted => ("deleted", "diff.status_deleted"),
        FileStatus::Modified => ("modified", "diff.status_modified"),
        FileStatus::TypeChanged => ("typechanged", "diff.status_typechanged"),
        FileStatus::Renamed => ("renamed", "diff.status_renamed"),
        FileStatus::Copied => ("copied", "diff.status_copied"),
    }
}

fn raw_url(source: &Source<'_>, commit: &str, path: &str) -> String {
    format!(
        "/{}/{}/raw/commit/{commit}/{}",
        source.owner,
        source.name,
        enc_path(path)
    )
}

fn file_view(source: &Source<'_>, diff: &Diff, file: &DiffFile, body: Body) -> FileView {
    let (status, label) = status_of(file.status);
    let name = file.path.rsplit('/').next().unwrap_or(&file.path);
    let image =
        matches!(type_of_name(name), Some(s) if matches!(s.media, Media::Image | Media::Svg)).then(|| {
            ImageCompare {
                old: match (&diff.old, file.status) {
                    (Some(old), s) if s != FileStatus::Added => Some(raw_url(
                        source,
                        old,
                        file.old_path.as_deref().unwrap_or(&file.path),
                    )),
                    _ => None,
                },
                new: (file.status != FileStatus::Deleted).then(|| raw_url(source, &diff.new, &file.path)),
            }
        });
    let mode_note = match (&file.old_mode, &file.new_mode) {
        (Some(old), Some(new)) if old != new => Some(format!("{old} \u{2192} {new}")),
        _ => None,
    };
    let base = file_id(&file.path);
    let continued = file.first_hunk > 0;
    FileView {
        id: if continued {
            format!("{base}-{}", file.first_hunk)
        } else {
            base
        },
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status,
        status_label: i18n::t(label).into_owned(),
        similarity: file.similarity,
        insertions: file.insertions.map(|n| n.to_string()).unwrap_or_default(),
        deletions: file.deletions.map(|n| n.to_string()).unwrap_or_default(),
        mode_note,
        binary: file.binary,
        image,
        sections: body.sections,
        continues: file.hunks_truncated,
        continued,
        prev: None,
        next: None,
        comment_url: source.page.comment_for(&file.path),
        after: String::new(),
        blob: file.new_id.clone().unwrap_or_default(),
        viewed: None,
    }
}

// ---------------------------------------------------------------------------------------------------
// Rows (pure: runs on the blocking pool)

#[derive(Default)]
struct Body {
    sections: Vec<Section>,
}

/// The first line of the old side of a hunk (`old_start` points at the line before an empty range).
fn old_first(h: &DiffHunk) -> u32 {
    if h.old_lines == 0 {
        h.old_start + 1
    } else {
        h.old_start
    }
}
fn new_first(h: &DiffHunk) -> u32 {
    if h.new_lines == 0 {
        h.new_start + 1
    } else {
        h.new_start
    }
}
/// The line after the hunk on the new side.
fn new_next(h: &DiffHunk) -> u32 {
    new_first(h) + h.new_lines
}
fn old_next(h: &DiffHunk) -> u32 {
    old_first(h) + h.old_lines
}

fn body_of(env: &Env, file: &DiffFile) -> Body {
    let Some(hunks) = &file.hunks else {
        return Body::default();
    };
    let name = file.path.rsplit('/').next().unwrap_or(&file.path).to_owned();
    let old_name = file
        .old_path
        .as_deref()
        .map_or(name.clone(), |p| p.rsplit('/').next().unwrap_or(p).to_owned());
    let both_sides = matches!(
        file.status,
        FileStatus::Modified | FileStatus::Renamed | FileStatus::Copied | FileStatus::TypeChanged
    );
    let gap_ids = file_id(&file.path);
    let mut sections = Vec::new();
    let mut gap_no = 0;
    let mut gap = |from: u32, to: u32, delta: i64| -> Option<Section> {
        let id = format!("gap-{gap_ids}-{}-{gap_no}", file.first_hunk);
        gap_no += 1;
        make_gap(env, &file.path, &id, GapSpec { from, to, delta }).map(|gap| Section {
            gap: Some(gap),
            hunk: None,
        })
    };
    let mut previous: Option<&DiffHunk> = None;
    for hunk in hunks {
        if both_sides {
            let delta_here = i64::from(old_first(hunk)) - i64::from(new_first(hunk));
            match previous {
                None if file.first_hunk == 0 && new_first(hunk) > 1 => {
                    sections.extend(gap(1, new_first(hunk) - 1, delta_here));
                }
                Some(before) if new_first(hunk) > new_next(before) => {
                    let delta = i64::from(old_next(before)) - i64::from(new_next(before));
                    sections.extend(gap(new_next(before), new_first(hunk) - 1, delta));
                }
                _ => {}
            }
        }
        sections.push(Section {
            gap: None,
            hunk: Some(hunk_view(env, hunk, &file.path, &name, &old_name, file)),
        });
        previous = Some(hunk);
    }
    if both_sides
        && !file.hunks_truncated
        && let Some(last) = previous
        && !ends_the_file(last)
    {
        let delta = i64::from(old_next(last)) - i64::from(new_next(last));
        sections.extend(gap(new_next(last), 0, delta));
    }
    Body { sections }
}

/// A hunk whose trailing context is shorter than the requested context, or that carries a "no newline"
/// marker, reaches the end of the file.
fn ends_the_file(hunk: &DiffHunk) -> bool {
    if hunk.truncated {
        return false;
    }
    if hunk.lines.last().is_some_and(|l| l.kind == LineKind::NoNewline) {
        return true;
    }
    let trailing = hunk
        .lines
        .iter()
        .rev()
        .take_while(|l| l.kind == LineKind::Context)
        .count();
    trailing < CONTEXT as usize
}

fn highlighted(key: Option<String>, name: &str, lines: &[&str]) -> Vec<String> {
    if lines.is_empty() {
        return Vec::new();
    }
    let mut text = lines.join("\n");
    text.push('\n');
    let code: Arc<HighlightedCode> = HIGHLIGHTER.highlight(key.as_deref(), Some(name), &text);
    let mut out: Vec<String> = code.lines().take(lines.len()).map(str::to_owned).collect();
    while out.len() < lines.len() {
        out.push(escape(lines[out.len()]));
    }
    out
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn hunk_view(env: &Env, hunk: &DiffHunk, _path: &str, name: &str, old_name: &str, file: &DiffFile) -> Hunk {
    let old_text: Vec<&str> = hunk
        .lines
        .iter()
        .filter(|l| matches!(l.kind, LineKind::Context | LineKind::Deletion))
        .map(|l| l.text.as_str())
        .collect();
    let new_text: Vec<&str> = hunk
        .lines
        .iter()
        .filter(|l| matches!(l.kind, LineKind::Context | LineKind::Addition))
        .map(|l| l.text.as_str())
        .collect();
    // The text of a range of a blob never changes, so blob id plus range is a sound cache key. A hunk
    // that was cut at the limit is not a range of the blob and is not cached.
    let key = |id: &Option<String>, start: u32, lines: u32| {
        (!hunk.truncated).then(|| id.as_ref().map(|id| format!("{id}:{start}:{lines}")))?
    };
    let old_html = highlighted(
        key(&file.old_id, old_first(hunk), hunk.old_lines),
        old_name,
        &old_text,
    );
    let new_html = highlighted(
        key(&file.new_id, new_first(hunk), hunk.new_lines),
        name,
        &new_text,
    );

    let mut rows: Vec<Row> = Vec::with_capacity(hunk.lines.len());
    let (mut o, mut n) = (0usize, 0usize);
    let (mut on, mut nn) = (old_first(hunk), new_first(hunk));
    for line in &hunk.lines {
        match line.kind {
            LineKind::Context => {
                let html = new_html.get(n).cloned().unwrap_or_default();
                rows.push(Row {
                    kind: "ctx",
                    old: on,
                    new: nn,
                    html,
                });
                (o, n, on, nn) = (o + 1, n + 1, on + 1, nn + 1);
            }
            LineKind::Deletion => {
                let html = mark_changes(old_html.get(o).map_or("", String::as_str), &line.changes);
                rows.push(Row {
                    kind: "del",
                    old: on,
                    new: 0,
                    html,
                });
                (o, on) = (o + 1, on + 1);
            }
            LineKind::Addition => {
                let html = mark_changes(new_html.get(n).map_or("", String::as_str), &line.changes);
                rows.push(Row {
                    kind: "add",
                    old: 0,
                    new: nn,
                    html,
                });
                (n, nn) = (n + 1, nn + 1);
            }
            LineKind::NoNewline => rows.push(Row {
                kind: "nonl",
                old: 0,
                new: 0,
                html: String::new(),
            }),
        }
    }
    let split = if env.split { split_rows(&rows) } else { Vec::new() };
    let heading = if hunk.heading.is_empty() {
        String::new()
    } else {
        format!(" {}", hunk.heading)
    };
    Hunk {
        header: format!(
            "@@ -{},{} +{},{} @@{heading}",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        ),
        rows: if env.split { Vec::new() } else { rows },
        split,
        truncated: hunk.truncated,
    }
}

/// Pairs the deleted and added lines of a block side by side; context lines are on both sides.
pub(crate) fn split_rows(rows: &[Row]) -> Vec<SplitRow> {
    let mut out = Vec::with_capacity(rows.len());
    let mut i = 0;
    while i < rows.len() {
        match rows[i].kind {
            "ctx" => {
                out.push(SplitRow {
                    left: Some(Side {
                        kind: "ctx",
                        n: rows[i].old,
                        html: rows[i].html.clone(),
                    }),
                    right: Some(Side {
                        kind: "ctx",
                        n: rows[i].new,
                        html: rows[i].html.clone(),
                    }),
                    note: false,
                });
                i += 1;
            }
            "nonl" => {
                out.push(SplitRow {
                    left: None,
                    right: None,
                    note: true,
                });
                i += 1;
            }
            _ => {
                let mut dels = Vec::new();
                let mut adds = Vec::new();
                while i < rows.len() && rows[i].kind == "del" {
                    dels.push(&rows[i]);
                    i += 1;
                }
                while i < rows.len() && rows[i].kind == "add" {
                    adds.push(&rows[i]);
                    i += 1;
                }
                for k in 0..dels.len().max(adds.len()) {
                    out.push(SplitRow {
                        left: dels.get(k).map(|r| Side {
                            kind: "del",
                            n: r.old,
                            html: r.html.clone(),
                        }),
                        right: adds.get(k).map(|r| Side {
                            kind: "add",
                            n: r.new,
                            html: r.html.clone(),
                        }),
                        note: false,
                    });
                }
            }
        }
    }
    out
}

/// Wraps the characters `ranges` (`(start, end)`, half open, counted in characters of the text) of
/// highlighted HTML in `<mark class="diff-ch">`. A mark never spans a tag: it is closed before one and opened
/// again after it, so the markup stays well nested. An entity counts as one character.
pub(crate) fn mark_changes(html: &str, ranges: &[(usize, usize)]) -> String {
    if ranges.is_empty() {
        return html.to_owned();
    }
    let wanted = |i: usize| ranges.iter().any(|&(s, e)| i >= s && i < e);
    let mut out = String::with_capacity(html.len() + 32);
    let mut open = false;
    let mut index = 0usize;
    let mut rest = html;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            let end = rest.find('>').map_or(rest.len(), |p| p + 1);
            if open {
                out.push_str("</mark>");
                open = false;
            }
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        let len = if c == '&' {
            rest.find(';')
                .filter(|&p| p <= 10)
                .map_or(c.len_utf8(), |p| p + 1)
        } else {
            c.len_utf8()
        };
        let want = wanted(index);
        if want && !open {
            out.push_str("<mark class=\"diff-ch\">");
            open = true;
        } else if !want && open {
            out.push_str("</mark>");
            open = false;
        }
        out.push_str(&rest[..len]);
        rest = &rest[len..];
        index += 1;
    }
    if open {
        out.push_str("</mark>");
    }
    out
}

// ---------------------------------------------------------------------------------------------------
// Gaps

/// Hidden lines on the new side: `from..=to` (`to` 0: up to the end of the file, which is not known) and
/// how much the old line numbers lie ahead of the new ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GapSpec {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) delta: i64,
}

fn make_gap(env: &Env, path: &str, id: &str, spec: GapSpec) -> Option<Gap> {
    if spec.to != 0 && spec.to < spec.from {
        return None;
    }
    let link = |dir: &str| {
        let pairs = [
            ("commit", env.commit.clone()),
            ("path", path.to_owned()),
            ("from", spec.from.to_string()),
            ("to", spec.to.to_string()),
            ("d", spec.delta.to_string()),
            ("dir", dir.to_owned()),
            ("view", if env.split { "split" } else { "unified" }.to_owned()),
            ("id", id.to_owned()),
        ];
        format!(
            "/{}/{}/-/diff-context?{}",
            env.owner,
            env.name,
            serde_urlencoded::to_string(pairs).unwrap_or_default()
        )
    };
    let count = if spec.to == 0 { 0 } else { spec.to + 1 - spec.from };
    let (all, up, down) = if spec.to == 0 {
        (None, None, Some(link("down")))
    } else if count <= GAP_ALL_MAX {
        (Some(link("all")), None, None)
    } else {
        (None, Some(link("up")), Some(link("down")))
    };
    Some(Gap {
        id: id.to_owned(),
        hidden: i64::from(count),
        all,
        up,
        down,
    })
}

// ---------------------------------------------------------------------------------------------------
// The tree of changed files

struct TreeFile<'a> {
    path: &'a str,
    status: &'static str,
}

#[derive(Default)]
struct Node {
    dirs: BTreeMap<String, Node>,
    files: Vec<(String, usize)>,
}

fn tree_of(
    source: &Source<'_>,
    opts: &DiffOptions,
    listing: &Diff,
    shown: &[DiffFile],
) -> (String, i64, i64) {
    let files: Vec<TreeFile<'_>> = listing
        .files
        .items
        .iter()
        .map(|f| TreeFile {
            path: &f.path,
            status: status_of(f.status).0,
        })
        .collect();
    let present: HashMap<&str, String> = shown
        .iter()
        .filter(|f| f.first_hunk == 0)
        .map(|f| (f.path.as_str(), file_id(&f.path)))
        .collect();
    let mut root = Node::default();
    for (index, file) in files.iter().enumerate() {
        let mut node = &mut root;
        let mut parts = file.path.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                node = node.dirs.entry(part.to_owned()).or_default();
            } else {
                node.files.push((part.to_owned(), index));
            }
        }
    }
    let open_all = files.len() <= TREE_OPEN_ALL;
    let mut out = String::new();
    tree_html(&root, &files, &present, source, opts, 0, open_all, &mut out);
    let more = listing
        .files
        .next_cursor
        .as_ref()
        .and_then(|_| {
            listing
                .totals
                .as_ref()
                .map(|t| t.files.saturating_sub(files.len()))
        })
        .map_or(0, |n| i64::try_from(n).unwrap_or(0));
    (out, i64::try_from(files.len()).unwrap_or(0), more)
}

#[allow(clippy::too_many_arguments, reason = "a recursive writer with its context")]
fn tree_html(
    node: &Node,
    files: &[TreeFile<'_>],
    present: &HashMap<&str, String>,
    source: &Source<'_>,
    opts: &DiffOptions,
    depth: usize,
    open_all: bool,
    out: &mut String,
) {
    out.push_str("<ul class=\"diff-tree-list\">");
    for (name, child) in &node.dirs {
        out.push_str(if open_all || depth == 0 {
            "<li><details open class=\"diff-tree-dir\"><summary>"
        } else {
            "<li><details class=\"diff-tree-dir\"><summary>"
        });
        out.push_str(&escape(name));
        out.push_str("</summary>");
        tree_html(child, files, present, source, opts, depth + 1, open_all, out);
        out.push_str("</details></li>");
    }
    for (name, index) in &node.files {
        let file = &files[*index];
        let href = match present.get(file.path) {
            Some(id) => format!("#{id}"),
            None => {
                let mut o = opts.clone();
                o.cursor = None;
                o.chunk = 0;
                o.path = Some(file.path.to_owned());
                source.page.with_opts(&o)
            }
        };
        out.push_str("<li><a class=\"diff-tree-file diff-tree-");
        out.push_str(file.status);
        out.push_str("\" href=\"");
        out.push_str(&escape(&href));
        out.push_str("\" data-path=\"");
        out.push_str(&escape(file.path));
        out.push_str("\">");
        out.push_str(&escape(name));
        out.push_str("</a></li>");
    }
    out.push_str("</ul>");
}

// ---------------------------------------------------------------------------------------------------
// The expansion fragment

#[derive(Default, Deserialize)]
struct ContextQuery {
    #[serde(default)]
    commit: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    from: u32,
    #[serde(default)]
    to: u32,
    #[serde(default)]
    d: i64,
    #[serde(default)]
    dir: String,
    #[serde(default)]
    view: String,
    #[serde(default)]
    id: String,
}

#[derive(Template)]
#[template(path = "pages/code/diff_context.html")]
struct ContextPage {
    shell: Shell,
    id: String,
    split: bool,
    rows: Vec<Row>,
    split_rows: Vec<SplitRow>,
    gap: Option<Gap>,
    back: String,
}

fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

async fn context_fragment(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(q): Query<ContextQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let valid_id = !q.id.is_empty()
        && q.id.len() <= 80
        && q.id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !is_id(&q.commit) || q.path.is_empty() || q.from == 0 || !valid_id {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if q.to != 0 && q.to < q.from {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // The lines to read.
    let (start, end) = match (q.dir.as_str(), q.to) {
        ("all", to) if to > 0 && to + 1 - q.from <= EXPAND_MAX => (q.from, to),
        ("down", 0) => (q.from, q.from.saturating_add(GAP_STEP - 1)),
        ("down", to) if to > 0 => (q.from, to.min(q.from.saturating_add(GAP_STEP - 1))),
        ("up", to) if to > 0 => ((to + 1).saturating_sub(GAP_STEP).max(q.from), to),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let content = match code::read_file(
        &ctx,
        viewer.actor(),
        ReadFile {
            repo: header.repo_ref(),
            rev: Some(q.commit.clone()),
            path: q.path.clone(),
            lines: Some(LineRange {
                start,
                end: Some(end),
            }),
            max_bytes: Some(512 * 1024),
        },
    )
    .await
    {
        Ok(content) => content,
        Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    if content.kind != code::ContentKind::Text {
        return not_found();
    }
    let text = content.text.unwrap_or_default();
    let blob = content.id.clone();
    let file_name = q.path.rsplit('/').next().unwrap_or(&q.path).to_owned();
    let lines_html = {
        let text = text.clone();
        tokio::task::spawn_blocking(move || {
            let lines: Vec<&str> = text
                .split_inclusive('\n')
                .map(|l| l.strip_suffix('\n').unwrap_or(l))
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .collect();
            highlighted(Some(format!("{blob}:{start}:{end}")), &file_name, &lines)
        })
        .await
        .unwrap_or_default()
    };
    let read = u32::try_from(lines_html.len()).unwrap_or(0);
    let rows: Vec<Row> = lines_html
        .into_iter()
        .enumerate()
        .map(|(i, html)| {
            let new = start + u32::try_from(i).unwrap_or(0);
            let old = u32::try_from(i64::from(new) + q.d).unwrap_or(0);
            Row {
                kind: "ctx",
                old,
                new,
                html,
            }
        })
        .collect();
    let split = q.view == "split";
    // What is still hidden after this step.
    let env = Env {
        owner: owner.clone(),
        name: name.clone(),
        commit: q.commit.clone(),
        split,
    };
    let remaining = match q.dir.as_str() {
        "down" => {
            let next = start + read;
            let more = if q.to == 0 {
                read == end + 1 - start
            } else {
                next <= q.to
            };
            more.then_some(GapSpec {
                from: next,
                to: q.to,
                delta: q.d,
            })
        }
        "up" => (start > q.from).then_some(GapSpec {
            from: q.from,
            to: start - 1,
            delta: q.d,
        }),
        _ => None,
    };
    let gap = remaining.and_then(|spec| make_gap(&env, &q.path, &q.id, spec));
    let split_rows = if split { split_rows(&rows) } else { Vec::new() };
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let back = format!("/{owner}/{name}/commit/{}", q.commit);
    let page = ContextPage {
        shell,
        id: q.id,
        split,
        rows: if split { Vec::new() } else { rows },
        split_rows,
        gap,
        back,
    };
    finish(render(&page), None)
}

// ---------------------------------------------------------------------------------------------------
// Patch text (`.diff` and `.patch` downloads)

/// The unified diff text of one file of the model, the way `git diff` prints it (modes, renames, `---` and
/// `+++` lines and hunks); binary files get the `Binary files ... differ` line.
pub(crate) fn patch_text(file: &DiffFile, out: &mut String) {
    use std::fmt::Write as _;
    let old_path = file.old_path.as_deref().unwrap_or(&file.path);
    let _ = writeln!(out, "diff --git a/{old_path} b/{}", file.path);
    match file.status {
        FileStatus::Added => {
            let _ = writeln!(
                out,
                "new file mode {}",
                file.new_mode.as_deref().unwrap_or("100644")
            );
        }
        FileStatus::Deleted => {
            let _ = writeln!(
                out,
                "deleted file mode {}",
                file.old_mode.as_deref().unwrap_or("100644")
            );
        }
        _ => {
            if let (Some(old), Some(new)) = (&file.old_mode, &file.new_mode)
                && old != new
            {
                let _ = writeln!(out, "old mode {old}");
                let _ = writeln!(out, "new mode {new}");
            }
        }
    }
    if matches!(file.status, FileStatus::Renamed | FileStatus::Copied) {
        let verb = if file.status == FileStatus::Renamed {
            "rename"
        } else {
            "copy"
        };
        let _ = writeln!(out, "similarity index {}%", file.similarity.unwrap_or(100));
        let _ = writeln!(out, "{verb} from {old_path}");
        let _ = writeln!(out, "{verb} to {}", file.path);
    }
    let abbrev = |id: &Option<String>| {
        id.as_deref()
            .map_or("0000000".to_owned(), |i| i[..7.min(i.len())].to_owned())
    };
    if file.old_id != file.new_id {
        let mode = if file.status == FileStatus::Added || file.status == FileStatus::Deleted {
            String::new()
        } else {
            format!(" {}", file.new_mode.as_deref().unwrap_or("100644"))
        };
        let _ = writeln!(
            out,
            "index {}..{}{mode}",
            abbrev(&file.old_id),
            abbrev(&file.new_id)
        );
    }
    if file.binary {
        let _ = writeln!(out, "Binary files a/{old_path} and b/{} differ", file.path);
        return;
    }
    let Some(hunks) = &file.hunks else { return };
    if hunks.is_empty() {
        return;
    }
    if file.status == FileStatus::Added {
        let _ = writeln!(out, "--- /dev/null");
    } else {
        let _ = writeln!(out, "--- a/{old_path}");
    }
    if file.status == FileStatus::Deleted {
        let _ = writeln!(out, "+++ /dev/null");
    } else {
        let _ = writeln!(out, "+++ b/{}", file.path);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_are_nested_around_tags_and_entities() {
        let html = "<span class=\"hl-keyword\">fn</span> a&amp;b()";
        // "fn a&b()": characters 0..2 are `fn`, 3..6 are `a&b`.
        assert_eq!(
            mark_changes(html, &[(1, 5)]),
            "<span class=\"hl-keyword\">f<mark class=\"diff-ch\">n</mark></span><mark class=\"diff-ch\"> a&amp;</mark>b()"
        );
        assert_eq!(mark_changes("abc", &[]), "abc");
        assert_eq!(
            mark_changes("abc", &[(0, 3)]),
            "<mark class=\"diff-ch\">abc</mark>"
        );
        assert_eq!(
            mark_changes("abc", &[(2, 9)]),
            "ab<mark class=\"diff-ch\">c</mark>"
        );
        assert_eq!(
            mark_changes("a<b>x</b>c", &[(0, 3)]),
            "<mark class=\"diff-ch\">a</mark><b><mark class=\"diff-ch\">x</mark></b><mark class=\"diff-ch\">c</mark>"
        );
    }

    #[test]
    fn rows_are_paired_in_the_split_view() {
        let r = |kind, old, new| Row {
            kind,
            old,
            new,
            html: String::new(),
        };
        let rows = vec![
            r("ctx", 1, 1),
            r("del", 2, 0),
            r("del", 3, 0),
            r("add", 0, 2),
            r("ctx", 4, 3),
            r("add", 0, 4),
            r("nonl", 0, 0),
        ];
        let split = split_rows(&rows);
        let shape: Vec<(Option<u32>, Option<u32>, bool)> = split
            .iter()
            .map(|s| {
                (
                    s.left.as_ref().map(|l| l.n),
                    s.right.as_ref().map(|r| r.n),
                    s.note,
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (Some(1), Some(1), false),
                (Some(2), Some(2), false),
                (Some(3), None, false),
                (Some(4), Some(3), false),
                (None, Some(4), false),
                (None, None, true),
            ]
        );
    }

    #[test]
    fn gaps_are_all_at_once_or_stepwise() {
        let env = Env {
            owner: "o".into(),
            name: "r".into(),
            commit: "a".repeat(40),
            split: false,
        };
        let small = make_gap(
            &env,
            "a b.rs",
            "g1",
            GapSpec {
                from: 4,
                to: 20,
                delta: 2,
            },
        )
        .unwrap();
        assert_eq!(small.hidden, 17);
        assert!(small.all.as_deref().unwrap().contains("dir=all"));
        assert!(small.all.as_deref().unwrap().contains("path=a+b.rs"));
        assert!(small.up.is_none() && small.down.is_none());
        let large = make_gap(
            &env,
            "x",
            "g2",
            GapSpec {
                from: 1,
                to: 500,
                delta: 0,
            },
        )
        .unwrap();
        assert!(large.all.is_none());
        assert!(large.up.as_deref().unwrap().contains("dir=up"));
        assert!(large.down.as_deref().unwrap().contains("dir=down"));
        let tail = make_gap(
            &env,
            "x",
            "g3",
            GapSpec {
                from: 30,
                to: 0,
                delta: -1,
            },
        )
        .unwrap();
        assert_eq!(tail.hidden, 0);
        assert!(tail.down.as_deref().unwrap().contains("d=-1"));
        assert!(
            make_gap(
                &env,
                "x",
                "g4",
                GapSpec {
                    from: 9,
                    to: 8,
                    delta: 0
                }
            )
            .is_none()
        );
    }

    #[test]
    fn file_ids_are_stable() {
        assert_eq!(file_id("src/main.rs"), file_id("src/main.rs"));
        assert_ne!(file_id("src/main.rs"), file_id("src/lib.rs"));
        assert!(file_id("a").starts_with("diff-"));
    }
}
