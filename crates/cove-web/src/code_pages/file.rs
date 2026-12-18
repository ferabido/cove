//! The file view (E07.17): `/{owner}/{repo}/src/{branch|tag|commit}/{ref}/{path}` for a path that is a file.
//!
//! - **Text** is read through `code::read_file` and highlighted by `cove-markup` (cached by blob id); every
//!   line is a row with a line number that links to `#L<n>`. `#L10-L20` marks a range (the module
//!   `js/file-lines.js` extends the mark with a click and shift-click; without it `:target` marks one line).
//!   `?wrap=1` wraps long lines (no script needed).
//! - **Limits**: a text file over [`MAX_VIEW_BYTES`] or with more than [`MAX_VIEW_LINES`] lines is not
//!   rendered; the page offers the raw file and the download instead. Binary files likewise.
//! - **Media** are embedded from the raw endpoint, never inline: images and SVG as `<img>` (SVG scripts do not
//!   run in an image, and the raw response is sandboxed anyway), audio and video as `<audio>` and `<video>`, PDF
//!   as a frame of the same site. The page's policy is widened by `media-src 'self'` or `frame-src 'self'`
//!   for these pages only.
//! - **Links** show their target (with a link when it stays inside the repository), **submodules** the commit,
//!   **LFS pointers** a placeholder with the object id and size.
//! - **Permalink**: the same file at the commit id (`.../src/commit/<id>/<path>`), with the selected lines.

use std::sync::{Arc, LazyLock};

use askama::Template;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use cove_auth_web::Viewer;
use cove_core::code::{self, EntryKind, PathStat, ReadFile};
use cove_core::{Ctx, Error};
use cove_markup::{Fallback, HighlightedCode, Highlighter};

use super::raw::{Media, type_of_name};
use super::{CodeHeader, CodeTarget, RefKind, enc_path as encode_path, finish};
use crate::i18n;
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;
use crate::security;

/// Text files up to this size are rendered (512 KiB); larger ones are offered raw.
pub(crate) const MAX_VIEW_BYTES: u64 = 512 * 1024;
/// Text files with more lines than this are offered raw.
pub(crate) const MAX_VIEW_LINES: u32 = 20_000;

pub(crate) static HIGHLIGHTER: LazyLock<Highlighter> = LazyLock::new(Highlighter::default);

/// `?wrap=1` wraps long lines.
fn wants_wrap(uri: &str) -> bool {
    uri.split_once('?').is_some_and(|(_, query)| {
        query.split('&').any(|pair| {
            pair.split_once('=')
                .is_some_and(|(k, v)| k == "wrap" && !v.is_empty() && v != "0")
        })
    })
}

/// The page of a path that is a file, a symbolic link or a submodule at the revision of `target`; `stat` is
/// what `code::stat_path` said, `etag` the tag of the page (the tree route has already answered a matching
/// `If-None-Match`), `uri` the request's path and query.
pub(crate) async fn file_page(
    ctx: &Ctx,
    viewer: &Viewer,
    target: CodeTarget,
    shell: Shell,
    stat: PathStat,
    etag: &str,
    uri: &str,
) -> Response {
    let repo = target.repo.clone();
    let commit = target.revision.commit.clone();
    let commit = commit.as_str();
    let urls = Urls::new(&target);
    let file_name = target.path.rsplit('/').next().unwrap_or(&target.path).to_owned();
    let file_name = file_name.as_str();
    let mut csp_extra = None;

    let body = match stat.kind {
        EntryKind::Directory => return StatusCode::NOT_FOUND.into_response(),
        EntryKind::Submodule => Body::Submodule(stat.id.clone()),
        EntryKind::Symlink => {
            let to = stat.symlink_target.clone().unwrap_or_default();
            let link = link_inside(&target.path, &to).map(|p| urls.src(&p));
            Body::Symlink(Symlink { target: to, link })
        }
        EntryKind::File | EntryKind::Executable => {
            if let Some(lfs) = stat.lfs.as_ref().filter(|l| !l.available) {
                Body::Lfs {
                    oid: lfs.oid.clone(),
                    size: human_size(lfs.size),
                }
            } else {
                match type_of_name(file_name) {
                    Some(served) if served.media != Media::Text => {
                        let url = urls.raw.clone();
                        match served.media {
                            Media::Image | Media::Svg => Body::Image(url),
                            Media::Pdf => {
                                csp_extra = Some("frame-src 'self'");
                                Body::Pdf(url)
                            }
                            Media::Audio => {
                                csp_extra = Some("media-src 'self'");
                                Body::Audio(url)
                            }
                            Media::Video => {
                                csp_extra = Some("media-src 'self'");
                                Body::Video(url)
                            }
                            Media::Text | Media::Binary => unreachable!("filtered above"),
                        }
                    }
                    _ => match text_body(ctx, viewer, &repo, commit, &stat, file_name).await {
                        Ok(body) => body,
                        Err(error) => return repo_header::failure(&error, uri),
                    },
                }
            }
        }
    };

    let wrap = wants_wrap(uri);
    let page = FilePage {
        shell,
        repo: target.header.clone(),
        code: CodeHeader::new(&target, false),
        name: file_name.to_owned(),
        path: target.path.clone(),
        size: human_size(stat.size),
        executable: stat.kind == EntryKind::Executable,
        on_commit: target.kind == RefKind::Commit,
        wrap,
        wrap_url: format!("{}{}", urls.src_self, if wrap { "" } else { "?wrap=1" }),
        permalink: urls.permalink.clone(),
        tree_url: tree_url(&target),
        search_url: target.header.path("/search"),
        change: super::edit::ChangeLinks::of(&target).map(|links| FileChange {
            edit: links.edit(&target.path),
            rename: links.rename(&target.path),
            delete: links.delete(&target.path),
        }),
        urls,
        body,
    };
    let mut response = finish(crate::render(&page), Some(etag));
    if let Some(extra) = csp_extra
        && let Ok(value) = HeaderValue::from_str(&format!("{}; {extra}", security::content_security_policy()))
    {
        response
            .headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, value);
    }
    response
}

/// The body of a text file, or why it is not shown as text.
async fn text_body(
    ctx: &Ctx,
    viewer: &Viewer,
    repo: &cove_core::repos::RepoRef,
    commit: &str,
    stat: &PathStat,
    file_name: &str,
) -> Result<Body, Error> {
    if stat.size > MAX_VIEW_BYTES {
        return Ok(Body::TooLarge(human_size(stat.size)));
    }
    let read = ReadFile {
        repo: repo.clone(),
        rev: Some(commit.to_owned()),
        path: stat.path.clone(),
        lines: None,
        max_bytes: Some(MAX_VIEW_BYTES),
    };
    let content = match code::read_file(ctx, viewer.actor(), read).await {
        Ok(content) => content,
        Err(Error::Invalid { .. }) => return Ok(Body::Binary(human_size(stat.size))),
        Err(error) => return Err(error),
    };
    if content.kind != code::ContentKind::Text {
        return Ok(Body::Binary(human_size(stat.size)));
    }
    let text = content.text.unwrap_or_default();
    if content.truncated || content.total_lines.is_some_and(|n| n > MAX_VIEW_LINES) {
        return Ok(Body::TooLarge(human_size(stat.size)));
    }
    let id = stat.id.clone();
    let name = file_name.to_owned();
    let highlighted =
        tokio::task::spawn_blocking(move || HIGHLIGHTER.highlight(Some(&id), Some(&name), &text))
            .await
            .map_err(|_| Error::Internal)?;
    Ok(Body::Text(text_view(&highlighted)))
}

fn text_view(code: &Arc<HighlightedCode>) -> TextView {
    let lines: Vec<Line> = code
        .lines()
        .enumerate()
        .map(|(i, html)| Line {
            n: i + 1,
            html: html.to_owned(),
        })
        .collect();
    TextView {
        language: code.language().map(|l| l.name().to_owned()),
        plain_note: matches!(
            code.fallback(),
            Some(Fallback::TooLarge | Fallback::Timeout | Fallback::TooDeep)
        ),
        count: i64::try_from(lines.len()).unwrap_or(i64::MAX),
        lines,
    }
}

// ---------------------------------------------------------------------------------------------------
// Data of the template

struct Line {
    n: usize,
    /// Highlighted and escaped by the engine; safe to put into the page.
    html: String,
}

struct TextView {
    language: Option<String>,
    /// Highlighting was skipped for size or time.
    plain_note: bool,
    count: i64,
    lines: Vec<Line>,
}

struct Symlink {
    target: String,
    link: Option<String>,
}

enum Body {
    Text(TextView),
    Image(String),
    Pdf(String),
    Audio(String),
    Video(String),
    TooLarge(String),
    Binary(String),
    Symlink(Symlink),
    Submodule(String),
    Lfs { oid: String, size: String },
}

/// The links of a file page.
struct Urls {
    /// The raw file.
    raw: String,
    /// The download.
    download: String,
    /// This page (without query).
    src_self: String,
    /// The same file at the commit id.
    permalink: String,
    /// The history of the file (E07.20).
    history: String,
    /// The blame view of the file (E07.26).
    blame: String,
    /// `/{owner}/{repo}/src/{kind}/{ref}`: tree and file URLs are this plus `/path`.
    src_base: String,
}

impl Urls {
    fn new(target: &CodeTarget) -> Urls {
        let raw = target.raw_url(&target.path);
        Urls {
            download: format!("{raw}?download=1"),
            src_self: target.src_url(&target.path),
            permalink: target.url_at(RefKind::Commit, &target.revision.commit, &target.path),
            history: target.commits_url(&target.path),
            blame: target.blame_url(&target.path),
            src_base: target.ref_root_url(),
            raw,
        }
    }

    fn src(&self, path: &str) -> String {
        format!("{}/{}", self.src_base, encode_path(path))
    }
}

#[derive(Template)]
#[template(path = "pages/code/file.html")]
struct FilePage {
    shell: Shell,
    repo: RepoHeader,
    code: CodeHeader,
    name: String,
    path: String,
    size: String,
    executable: bool,
    on_commit: bool,
    wrap: bool,
    wrap_url: String,
    permalink: String,
    /// The fragment with the file tree of the side column.
    tree_url: String,
    search_url: String,
    urls: Urls,
    body: Body,
    /// The change buttons, for a viewer who may write to the branch.
    change: Option<FileChange>,
}

struct FileChange {
    edit: String,
    rename: String,
    delete: String,
}

// ---------------------------------------------------------------------------------------------------
// Helpers

/// A size for people: `812 B`, `12.3 KiB`, `4.0 MiB` (a comma as the decimal mark in German).
pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let text = format!("{value:.1} {}", UNITS[unit]);
    if i18n::lang() == "de" {
        text.replace('.', ",")
    } else {
        text
    }
}

/// The path a symbolic link at `link_path` points to, when it stays inside the repository.
fn link_inside(link_path: &str, target: &str) -> Option<String> {
    if target.starts_with('/') || target.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = link_path.split('/').collect();
    parts.pop();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The fragment with the file tree around the file of `target`.
fn tree_url(target: &CodeTarget) -> String {
    let query = serde_urlencoded::to_string([
        ("kind", target.kind.segment()),
        ("ref", target.ref_name.as_str()),
        ("path", target.path.as_str()),
    ])
    .unwrap_or_default();
    target.header.path(&format!("/-/file-tree?{query}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_targets_stay_inside() {
        assert_eq!(link_inside("a/b/link", "../c.txt").as_deref(), Some("a/c.txt"));
        assert_eq!(link_inside("link", "dir/f").as_deref(), Some("dir/f"));
        assert_eq!(link_inside("a/link", "./x").as_deref(), Some("a/x"));
        assert_eq!(link_inside("link", "../out"), None);
        assert_eq!(link_inside("a/link", "/etc/passwd"), None);
        assert_eq!(link_inside("a/link", ".."), None);
    }

    #[test]
    fn paths_are_encoded() {
        assert_eq!(encode_path("a b/ü#.rs"), "a%20b/%C3%BC%23.rs");
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(5), "5 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    }
}
