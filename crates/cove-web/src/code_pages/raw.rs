//! The raw and media endpoints (E07.18): `/{owner}/{repo}/raw/{branch|tag|commit}/{ref}/{path}`.
//!
//! The bytes of a file at a revision, streamed from the library with flat memory (`code::read_raw`), as
//! **user content**: the response is never a page of this site.
//!
//! - The content type comes from the file name and, for names the table does not know, from the first
//!   bytes (a few image and document signatures, then "text or not"). HTML, XML, scripts, style sheets and
//!   Markdown are served as `text/plain`, so a browser shows the source and never runs or renders it; SVG
//!   is `image/svg+xml` and is only meant for `<img>` (the response carries a sandboxing policy without
//!   scripts, see [`crate::security::user_content_response`]). `X-Content-Type-Options: nosniff` always.
//! - `Content-Disposition` is `inline` for text, images, PDF, audio and video and `attachment` for
//!   everything else; `?download=1` forces `attachment`.
//! - `ETag` is the blob id: `If-None-Match` answers `304`. `Range` (one range) answers `206`, an
//!   unsatisfiable one `416`; `If-Range` with the ETag is honoured.
//! - A reference name may contain slashes: the longest prefix of the rest of the URL that names a branch
//!   (or tag) is the reference ([`locate`]).

use std::pin::Pin;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{self, PathStat, RawStream, ReadRaw, ResolvedRevision, RevisionKind};
use cove_core::repos::RepoRef;
use cove_core::{Actor, Ctx, Error};
use futures_core::Stream;
use serde::Deserialize;

use super::RefKind;
use crate::pages::repo_header;
use crate::security;

/// How many bytes of a file are looked at to tell text from binary and to recognise signatures.
const SNIFF_BYTES: u64 = 8000;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/raw/{*rest}", get(raw))
        // Gitea's name for the same bytes: a Git LFS pointer is answered with the object it names.
        .route("/{owner}/{repo}/media/{*rest}", get(media))
        // The same files under the prefix a separate content host serves (`security.user_content_host`).
        .route(
            &format!(
                "{}{{owner}}/{{repo}}/raw/{{*rest}}",
                security::USER_CONTENT_PREFIX
            ),
            get(raw),
        )
}

// ---------------------------------------------------------------------------------------------------
// References

/// The revision a name of `kind` means for the service.
fn spec(kind: RefKind, name: &str) -> String {
    match kind {
        RefKind::Branch => format!("refs/heads/{name}"),
        RefKind::Tag => format!("refs/tags/{name}"),
        RefKind::Commit => name.to_owned(),
    }
}

/// A reference and a path found in the rest of a URL.
#[derive(Debug)]
pub(crate) struct Located {
    /// The revision the name resolved to.
    pub(crate) revision: ResolvedRevision,
    /// The path inside the repository (may be empty only when `allow_empty_path`).
    pub(crate) path: String,
}

/// Splits `rest` (`feature/x/src/lib.rs`) into a reference of `kind` and a path: the longest prefix that
/// names a reference wins. `Ok(None)`: no prefix names one. Other errors (no access, deadline) are
/// returned.
pub(crate) async fn locate(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    kind: RefKind,
    rest: &str,
    allow_empty_path: bool,
) -> Result<Option<Located>, Error> {
    let segments: Vec<&str> = rest.split('/').collect();
    if segments
        .iter()
        .take(segments.len().saturating_sub(1))
        .any(|s| s.is_empty())
    {
        return Ok(None);
    }
    let segments: Vec<&str> = segments.into_iter().filter(|s| !s.is_empty()).collect();
    let min_path = usize::from(!allow_empty_path);
    if segments.len() < 1 + min_path {
        return Ok(None);
    }
    let longest = match kind {
        RefKind::Commit => 1,
        _ => (segments.len().saturating_sub(min_path)).min(super::MAX_REF_SEGMENTS),
    };
    for count in (1..=longest).rev() {
        if count + min_path > segments.len() {
            continue;
        }
        let name = segments[..count].join("/");
        if kind == RefKind::Commit && !is_commit_name(&name) {
            return Ok(None);
        }
        match code::resolve_revision(ctx, actor, repo.clone(), Some(&spec(kind, &name))).await {
            Ok(revision) => {
                if kind == RefKind::Commit && revision.kind != RevisionKind::Commit {
                    return Ok(None);
                }
                return Ok(Some(Located {
                    revision,

                    path: segments[count..].join("/"),
                }));
            }
            Err(Error::Invalid { .. }) => continue,
            Err(other) => return Err(other),
        }
    }
    Ok(None)
}

/// An abbreviated or full object id: 7 to 64 hexadecimal digits.
fn is_commit_name(name: &str) -> bool {
    (7..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_hexdigit())
}

// ---------------------------------------------------------------------------------------------------
// Content types

/// What a file is for display purposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Media {
    Image,
    Svg,
    Pdf,
    Audio,
    Video,
    Text,
    Binary,
}

/// The type a file is served as, and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Served {
    pub(crate) mime: String,
    pub(crate) media: Media,
}

/// The type for a file name, if the extension tells.
pub(crate) fn type_of_name(file_name: &str) -> Option<Served> {
    let (_, ext) = file_name.rsplit_once('.')?;
    let (mime, media) = match ext.to_ascii_lowercase().as_str() {
        "png" => ("image/png", Media::Image),
        "apng" => ("image/apng", Media::Image),
        "jpg" | "jpeg" | "jpe" => ("image/jpeg", Media::Image),
        "gif" => ("image/gif", Media::Image),
        "webp" => ("image/webp", Media::Image),
        "avif" => ("image/avif", Media::Image),
        "bmp" => ("image/bmp", Media::Image),
        "ico" => ("image/x-icon", Media::Image),
        "svg" => ("image/svg+xml", Media::Svg),
        "pdf" => ("application/pdf", Media::Pdf),
        "mp3" => ("audio/mpeg", Media::Audio),
        "ogg" | "oga" | "opus" => ("audio/ogg", Media::Audio),
        "wav" => ("audio/wav", Media::Audio),
        "flac" => ("audio/flac", Media::Audio),
        "m4a" => ("audio/mp4", Media::Audio),
        "aac" => ("audio/aac", Media::Audio),
        "mp4" | "m4v" => ("video/mp4", Media::Video),
        "webm" => ("video/webm", Media::Video),
        "ogv" => ("video/ogg", Media::Video),
        "mov" => ("video/quicktime", Media::Video),
        _ => return None,
    };
    Some(Served {
        mime: mime.to_owned(),
        media,
    })
}

/// The type from the first bytes: a few signatures, then text (`text/plain`, with the charset a byte order
/// mark tells) or binary (`application/octet-stream`).
pub(crate) fn type_of_bytes(head: &[u8]) -> Served {
    let served = |mime: &str, media| Served {
        mime: mime.to_owned(),
        media,
    };
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return served("image/png", Media::Image);
    }
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return served("image/jpeg", Media::Image);
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return served("image/gif", Media::Image);
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return served("image/webp", Media::Image);
    }
    if head.starts_with(b"%PDF-") {
        return served("application/pdf", Media::Pdf);
    }
    if head.starts_with(&[0xFF, 0xFE]) {
        return served("text/plain; charset=utf-16le", Media::Text);
    }
    if head.starts_with(&[0xFE, 0xFF]) {
        return served("text/plain; charset=utf-16be", Media::Text);
    }
    if head.contains(&0) {
        return served("application/octet-stream", Media::Binary);
    }
    // A prefix may end inside a character; more than a few invalid bytes is not text.
    let invalid = match std::str::from_utf8(head) {
        Ok(_) => 0,
        Err(e) if e.error_len().is_none() => 0,
        Err(_) => String::from_utf8_lossy(head).matches('\u{FFFD}').count(),
    };
    if invalid * 10 > head.len() {
        served("application/octet-stream", Media::Binary)
    } else {
        served("text/plain; charset=utf-8", Media::Text)
    }
}

/// The type of a file from its name, or from `head` for names the table does not know.
#[cfg(test)]
pub(crate) fn served_as(file_name: &str, head: &[u8]) -> Served {
    type_of_name(file_name).unwrap_or_else(|| type_of_bytes(head))
}

// ---------------------------------------------------------------------------------------------------
// Conditional and range requests

/// Whether an `If-None-Match` value matches `etag` (weak comparison; `*` matches anything).
fn none_match(value: &str, etag: &str) -> bool {
    value
        .split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag)
}

/// The part of a file a request asks for.
#[derive(Debug, PartialEq, Eq)]
enum Wanted {
    /// The whole file.
    Full,
    /// `start..=end` (both inside the file).
    Part { start: u64, end: u64 },
    /// A range the file cannot satisfy.
    Unsatisfiable,
}

/// Reads a `Range` header for a file of `size` bytes. Only one `bytes` range is honoured; anything else
/// that is not a well-formed single range means the whole file (a server may ignore `Range`).
fn parse_range(value: Option<&str>, size: u64) -> Wanted {
    let Some(spec) = value.and_then(|v| v.trim().strip_prefix("bytes=")) else {
        return Wanted::Full;
    };
    if spec.contains(',') {
        return Wanted::Full;
    }
    let Some((from, to)) = spec.trim().split_once('-') else {
        return Wanted::Full;
    };
    let (from, to) = (from.trim(), to.trim());
    if from.is_empty() {
        // The last `n` bytes.
        let Ok(n) = to.parse::<u64>() else {
            return Wanted::Full;
        };
        if n == 0 || size == 0 {
            return Wanted::Unsatisfiable;
        }
        return Wanted::Part {
            start: size.saturating_sub(n),
            end: size - 1,
        };
    }
    let Ok(start) = from.parse::<u64>() else {
        return Wanted::Full;
    };
    let end = if to.is_empty() {
        u64::MAX
    } else {
        match to.parse::<u64>() {
            Ok(end) if end >= start => end,
            _ => return Wanted::Full,
        }
    };
    if start >= size {
        return Wanted::Unsatisfiable;
    }
    Wanted::Part {
        start,
        end: end.min(size - 1),
    }
}

// ---------------------------------------------------------------------------------------------------
// The handler

#[derive(Default, Deserialize)]
struct RawQuery {
    /// `1`: save the file instead of showing it.
    #[serde(default)]
    download: Option<String>,
}

async fn media(
    state: State<Ctx>,
    viewer: Viewer,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, rest)): Path<(String, String, String)>,
    query: Query<RawQuery>,
) -> Response {
    raw(state, viewer, method, headers, Path((owner, name, rest)), query).await
}

async fn raw(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, rest)): Path<(String, String, String)>,
    Query(query): Query<RawQuery>,
) -> Response {
    let here = format!("/{owner}/{name}/raw/{rest}");
    let repo = RepoRef::name(owner, name);
    let Some((kind, rest)) = rest.split_once('/') else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(kind) = RefKind::parse(kind) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let actor = viewer.actor();
    let located = match locate(&ctx, actor, &repo, kind, rest, false).await {
        Ok(Some(located)) => located,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, &here),
    };
    let commit = located.revision.commit.clone();
    let stat = match code::stat_path(&ctx, actor, repo.clone(), Some(&commit), &located.path).await {
        Ok(stat) => stat,
        Err(Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, &here),
    };
    if !matches!(stat.kind, code::EntryKind::File | code::EntryKind::Executable) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let etag = format!("\"{}\"", stat.id);
    let header_text = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    if header_text(header::IF_NONE_MATCH).is_some_and(|v| none_match(v, &etag)) {
        return not_modified(&etag);
    }
    // `If-Range` with another validator than ours means the whole file.
    let range = match header_text(header::IF_RANGE) {
        Some(validator) if validator.trim() != etag => Wanted::Full,
        _ => parse_range(header_text(header::RANGE), stat.size),
    };
    if range == Wanted::Unsatisfiable {
        let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        if let Ok(value) = HeaderValue::from_str(&format!("bytes */{}", stat.size)) {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
        return response;
    }

    let file_name = located.path.rsplit('/').next().unwrap_or("download").to_owned();
    let served = match sniff(&ctx, actor, &repo, &commit, &located.path, &stat, &file_name).await {
        Ok(served) => served,
        Err(error) => return repo_header::failure(&error, &here),
    };
    let download = query
        .download
        .as_deref()
        .is_some_and(|v| !v.is_empty() && v != "0")
        || served.media == Media::Binary;

    let (status, offset, length) = match range {
        Wanted::Part { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        _ => (StatusCode::OK, 0, stat.size),
    };
    let body = if method == Method::HEAD || length == 0 {
        Body::empty()
    } else {
        let raw = ReadRaw {
            repo,
            rev: Some(commit),
            path: located.path.clone(),
            offset: Some(offset),
            length: Some(length),
        };
        match code::read_raw(&ctx, actor, raw).await {
            Ok(file) => Body::from_stream(file.stream),
            Err(Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
            Err(error) => return repo_header::failure(&error, &here),
        }
    };
    let mut response = security::user_content_response(&served.mime, Some(&file_name), download, body);
    if served.media == Media::Pdf {
        allow_pdf_frame(&mut response);
    }
    *response.status_mut() = status;
    let h = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, value);
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(value) =
            HeaderValue::from_str(&format!("bytes {offset}-{}/{}", offset + length - 1, stat.size))
    {
        h.insert(header::CONTENT_RANGE, value);
    }
    response
}

/// A PDF is shown by the browser's viewer, which does not work inside a sandboxed document: the PDF is
/// served without `sandbox` (it still gets `default-src 'none'`, `nosniff`, and may only be framed by this
/// site, for the preview of the file view).
fn allow_pdf_frame(response: &mut Response) {
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'self'"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
}

fn not_modified(etag: &str) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    let h = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, value);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=0, must-revalidate"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// The type to serve: by name when the table knows it, else by the first bytes of the file.
async fn sniff(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    commit: &str,
    path: &str,
    stat: &PathStat,
    file_name: &str,
) -> Result<Served, Error> {
    if let Some(served) = type_of_name(file_name) {
        return Ok(served);
    }
    if stat.size == 0 {
        return Ok(type_of_bytes(&[]));
    }
    let file = code::read_raw(
        ctx,
        actor,
        ReadRaw {
            repo: repo.clone(),
            rev: Some(commit.to_owned()),
            path: path.to_owned(),
            offset: Some(0),
            length: Some(SNIFF_BYTES),
        },
    )
    .await?;
    let head = collect(file.stream, SNIFF_BYTES as usize).await;
    Ok(type_of_bytes(&head))
}

/// The first `limit` bytes of a stream (a failed transfer ends it early).
async fn collect(mut stream: RawStream, limit: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(limit.min(SNIFF_BYTES as usize));
    while out.len() < limit {
        let next = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await;
        match next {
            Some(Ok(chunk)) => out.extend_from_slice(&chunk),
            _ => break,
        }
    }
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range(None, 10), Wanted::Full);
        assert_eq!(
            parse_range(Some("bytes=0-3"), 10),
            Wanted::Part { start: 0, end: 3 }
        );
        assert_eq!(
            parse_range(Some("bytes=4-"), 10),
            Wanted::Part { start: 4, end: 9 }
        );
        assert_eq!(
            parse_range(Some("bytes=-3"), 10),
            Wanted::Part { start: 7, end: 9 }
        );
        assert_eq!(
            parse_range(Some("bytes=-30"), 10),
            Wanted::Part { start: 0, end: 9 }
        );
        assert_eq!(
            parse_range(Some("bytes=2-99"), 10),
            Wanted::Part { start: 2, end: 9 }
        );
        assert_eq!(parse_range(Some("bytes=10-"), 10), Wanted::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 10), Wanted::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Wanted::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-1,4-5"), 10), Wanted::Full);
        assert_eq!(parse_range(Some("bytes=5-2"), 10), Wanted::Full);
        assert_eq!(parse_range(Some("items=0-1"), 10), Wanted::Full);
        assert_eq!(parse_range(Some("bytes=x-1"), 10), Wanted::Full);
    }

    #[test]
    fn etags() {
        assert!(none_match("\"a\"", "\"a\""));
        assert!(none_match("W/\"a\"", "\"a\""));
        assert!(none_match("\"b\", \"a\"", "\"a\""));
        assert!(none_match("*", "\"a\""));
        assert!(!none_match("\"b\"", "\"a\""));
    }

    #[test]
    fn types() {
        assert_eq!(served_as("a.HTML", b"<h1>").mime, "text/plain; charset=utf-8");
        assert_eq!(served_as("a.js", b"alert(1)").mime, "text/plain; charset=utf-8");
        assert_eq!(served_as("logo.svg", b"<svg/>").media, Media::Svg);
        assert_eq!(served_as("x", b"\x89PNG\r\n\x1a\nrest").mime, "image/png");
        assert_eq!(served_as("x", &[0, 1, 2]).media, Media::Binary);
        assert_eq!(served_as("x", b"").mime, "text/plain; charset=utf-8");
        assert_eq!(
            served_as("x", &[0xFF, 0xFE, b'a', 0]).mime,
            "text/plain; charset=utf-16le"
        );
    }
}
