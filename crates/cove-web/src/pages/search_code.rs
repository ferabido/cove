//! Code search on the web (E16.3).
//!
//! - The code tab of `/search` (when the instance indexes code, E16.2) lists the files of the index across
//!   all repositories the viewer may read, with the matching lines and the match marked.
//! - `/{owner}/{repo}/search` searches one repository live (`code::search_code`, a grep over the tree): text
//!   or regular expression, case, whole word, a directory, a file glob. The service has a time budget and
//!   size caps; a search that stops early says why and offers the next page (`next_cursor`), so a big
//!   repository is read in pieces instead of blocking the page.
//!
//! Hits are plain data (`Part`s of text, marked or not); the template escapes them, no HTML is built here.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::Ctx;
use cove_core::Error;
use cove_core::code::{self, SearchCode, SearchMode, SearchStatus};
use cove_core::search::CodeHit;
use serde::Deserialize;

use super::profile::url;
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::code_pages::{RefKind, request_uri, src_link};
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/search", get(repository_page))
}

/// A piece of a line: text, marked when it is a match.
pub(super) struct Part {
    pub(super) text: String,
    pub(super) mark: bool,
}

pub(super) struct LineHit {
    pub(super) number: u64,
    pub(super) href: String,
    pub(super) parts: Vec<Part>,
    /// A context line (no match).
    pub(super) context: bool,
}

pub(super) struct FileHit {
    pub(super) href: String,
    /// `owner/name`; empty on the page of one repository.
    pub(super) repository: String,
    pub(super) path: String,
    pub(super) language: String,
    pub(super) matching: i64,
    pub(super) lines: Vec<LineHit>,
}

/// Splits `text` at the byte ranges (sorted, half open); a range that does not fall on character boundaries
/// is clamped to them.
pub(super) fn parts(text: &str, ranges: &[(usize, usize)]) -> Vec<Part> {
    let mut out = Vec::new();
    let mut at = 0;
    let clamp = |mut i: usize| {
        i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    for &(start, end) in ranges {
        let (start, end) = (clamp(start), clamp(end));
        if start < at || end <= start {
            continue;
        }
        if start > at {
            out.push(Part {
                text: text[at..start].to_owned(),
                mark: false,
            });
        }
        out.push(Part {
            text: text[start..end].to_owned(),
            mark: true,
        });
        at = end;
    }
    if at < text.len() || out.is_empty() {
        out.push(Part {
            text: text[at..].to_owned(),
            mark: false,
        });
    }
    out
}

/// The byte ranges of the case-insensitive (ASCII) occurrences of `needle` in `text`.
fn occurrences(text: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let haystack = text.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    haystack
        .match_indices(&needle)
        .map(|(start, found)| (start, start + found.len()))
        .collect()
}

/// A file of the index as the page shows it.
pub(super) fn index_hit(hit: &CodeHit) -> FileHit {
    let owner = &hit.repository.owner;
    let name = &hit.repository.name;
    let href = src_link(owner, name, RefKind::Branch, &hit.branch, &hit.path);
    FileHit {
        lines: hit
            .lines
            .iter()
            .map(|line| LineHit {
                number: line.number,
                href: format!("{href}#L{}", line.number),
                parts: parts(&line.text, &line.ranges),
                context: false,
            })
            .collect(),
        href,
        repository: format!("{owner}/{name}"),
        path: hit.path.clone(),
        language: hit.language.clone(),
        matching: i64::try_from(hit.matching_lines).unwrap_or(i64::MAX),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RepoQuery {
    q: String,
    /// A directory.
    path: String,
    /// A file name glob.
    glob: String,
    regex: String,
    case: String,
    word: String,
    cursor: String,
}

#[derive(Template)]
#[template(path = "pages/search/repository.html")]
struct RepositoryPage {
    shell: Shell,
    repo: RepoHeader,
    q: String,
    path: String,
    glob: String,
    regex: bool,
    case: bool,
    word: bool,
    searched: bool,
    files: Vec<FileHit>,
    matches: i64,
    binary: i64,
    error: Option<String>,
    /// Why the search stopped early, when it did.
    note: Option<String>,
    next_url: Option<String>,
    first_url: Option<String>,
}

fn flag(value: &str) -> bool {
    matches!(value, "1" | "on" | "true")
}

async fn repository_page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<RepoQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let q = query.q.trim().to_owned();
    let mut page = RepositoryPage {
        shell: Shell::new(&ctx, &viewer, &uri, "").await,
        q: q.clone(),
        path: query.path.trim().to_owned(),
        glob: query.glob.trim().to_owned(),
        regex: flag(&query.regex),
        case: flag(&query.case),
        word: flag(&query.word),
        searched: !q.is_empty(),
        files: Vec::new(),
        matches: 0,
        binary: 0,
        error: None,
        note: None,
        next_url: None,
        first_url: None,
        repo: header.clone(),
    };
    if q.is_empty() {
        return render(&page);
    }
    let input = SearchCode {
        repo: header.repo_ref(),
        rev: None,
        query: q.clone(),
        mode: if page.regex {
            SearchMode::Regex
        } else {
            SearchMode::Fixed
        },
        case_sensitive: page.case,
        whole_word: page.word,
        under: (!page.path.is_empty()).then(|| page.path.clone()),
        include: if page.glob.is_empty() {
            Vec::new()
        } else {
            vec![page.glob.clone()]
        },
        exclude: Vec::new(),
        context: Some(1),
        max_matches: Some(50),
        max_files: Some(25),
        max_bytes: None,
        cursor: query
            .cursor
            .parse()
            .ok()
            .filter(|c: &cove_core::Cursor| !c.as_str().is_empty()),
    };
    let found = code::search_code(&ctx, viewer.actor(), input).await;
    match found {
        Ok(results) => {
            let branch = header.default_branch.clone();
            let kind = RefKind::Branch;
            let plain = (!page.regex).then_some(q.as_str());
            page.files = results
                .files
                .iter()
                .map(|file| {
                    let href = src_link(&header.owner, &header.name, kind, &branch, &file.path);
                    FileHit {
                        lines: file
                            .lines
                            .iter()
                            .map(|line| LineHit {
                                number: line.line,
                                href: format!("{href}#L{}", line.line),
                                parts: if line.is_match {
                                    match plain {
                                        Some(text) => parts(&line.text, &occurrences(&line.text, text)),
                                        None => parts(&line.text, &first_match(line)),
                                    }
                                } else {
                                    parts(&line.text, &[])
                                },
                                context: !line.is_match,
                            })
                            .collect(),
                        href,
                        repository: String::new(),
                        path: file.path.clone(),
                        language: String::new(),
                        matching: i64::try_from(file.matches).unwrap_or(i64::MAX),
                    }
                })
                .collect();
            page.matches = i64::try_from(results.matches).unwrap_or(i64::MAX);
            page.binary = i64::try_from(results.binary_files.len()).unwrap_or(i64::MAX);
            page.note = match results.status {
                SearchStatus::Complete => None,
                SearchStatus::TimeBudget => Some(i18n::t("search.repo_time").into_owned()),
                _ => Some(i18n::t("search.repo_more").into_owned()),
            };
            page.next_url = results
                .next_cursor
                .as_ref()
                .map(|c| repo_url(&header, &page, Some(c.as_str())));
            if !query.cursor.is_empty() {
                page.first_url = Some(repo_url(&header, &page, None));
            }
        }
        Err(Error::Invalid { .. }) => page.error = Some(i18n::t("search.repo_invalid").into_owned()),
        Err(Error::DeadlineExceeded) => page.error = Some(i18n::t("search.repo_slow").into_owned()),
        Err(other) => return repo_header::failure(&other, &uri),
    }
    render(&page)
}

/// Marks the first match of a regular expression hit: the service gives its column only.
fn first_match(line: &code::SearchLine) -> Vec<(usize, usize)> {
    match line.column {
        Some(column) if column >= 1 => {
            let start = usize::try_from(column - 1).unwrap_or(0);
            // The length is unknown: mark to the end of the word.
            let rest = line.text.get(start..).unwrap_or("");
            let len = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len())
                .max(rest.chars().next().map_or(0, char::len_utf8));
            vec![(start, start + len)]
        }
        _ => Vec::new(),
    }
}

fn repo_url(header: &RepoHeader, page: &RepositoryPage, cursor: Option<&str>) -> String {
    url(
        &header.path("/search"),
        &[
            ("q", &page.q),
            ("path", &page.path),
            ("glob", &page.glob),
            ("regex", if page.regex { "1" } else { "" }),
            ("case", if page.case { "1" } else { "" }),
            ("word", if page.word { "1" } else { "" }),
            ("cursor", cursor.unwrap_or("")),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(parts: &[Part]) -> String {
        parts
            .iter()
            .map(|p| {
                if p.mark {
                    format!("[{}]", p.text)
                } else {
                    p.text.clone()
                }
            })
            .collect()
    }

    #[test]
    fn matches_are_marked_and_odd_ranges_stay_inside_characters() {
        assert_eq!(text(&parts("a widget b", &[(2, 8)])), "a [widget] b");
        assert_eq!(text(&parts("plain", &[])), "plain");
        assert_eq!(text(&parts("", &[])), "");
        // Overlaps and empty ranges are skipped; a range inside a character is moved to its edge.
        assert_eq!(text(&parts("abcdef", &[(1, 3), (2, 4), (5, 5)])), "a[bc]def");
        assert_eq!(text(&parts("a\u{e9}b", &[(2, 3)])), "a[\u{e9}]b");
        assert_eq!(text(&parts("xx", &[(1, 99)])), "x[x]");
    }

    #[test]
    fn plain_occurrences_ignore_the_case() {
        assert_eq!(occurrences("Widget widget", "WIDGET"), [(0, 6), (7, 13)]);
        assert!(occurrences("abc", "").is_empty());
    }
}
