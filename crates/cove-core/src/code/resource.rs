//! Repository content as resources (E03.11): the `cove://` URIs of the MCP resource templates, and the
//! reads behind them. The MCP layer only translates; the access check and every limit are here.
//!
//! A resource URI names a file or directory of a repository at a revision:
//!
//! ```text
//! cove://{owner}/{repo}/{ref}/{+path}{?lines,cursor}
//! ```
//!
//! `ref` is a branch, tag or commit id, percent-encoded (`feature%2Fx`; empty means `HEAD`); `path` keeps
//! its slashes; `lines=10-20` (`10-`, `10`) selects lines of a text file; `cursor` continues a directory
//! listing (the `next_cursor` of the previous page). [`resource_uri`] builds a URI,
//! [`parse_resource_uri`] takes one apart. `cove://{owner}/{repo}` is the root of a repository at `HEAD`.

use base64ct::{Base64, Encoding};
use serde::Serialize;

use super::{
    ContentKind, DirectoryEntry, EntryKind, LineRange, ListDirectory, ReadFile, ReadRaw, content,
    list_directory, read_file, read_raw, stat_path,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::{self, RepoRef, RepositoryQuery};

/// The URI scheme of repository resources.
pub const SCHEME: &str = "cove";
/// The resource template of files and directories (RFC 6570).
pub const RESOURCE_TEMPLATE: &str = "cove://{owner}/{repo}/{ref}/{+path}{?lines,cursor}";
/// The text of a file resource is cut at this many bytes (the result says so and where to go on).
pub const RESOURCE_TEXT_BYTES: u64 = 256 * 1024;
/// A binary file is returned as a blob up to this size; larger ones are refused (`too_large`).
pub const RESOURCE_BLOB_BYTES: u64 = 1024 * 1024;

/// A parsed resource URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceUri {
    /// The owner's name.
    pub owner: String,
    /// The repository's name.
    pub repo: String,
    /// The revision; `HEAD` when the URI has none.
    pub rev: String,
    /// The path, normalised; empty for the root.
    pub path: String,
    /// The line range of a file.
    pub lines: Option<LineRange>,
    /// The cursor of a directory page.
    pub cursor: Option<Cursor>,
}

const UNRESERVED: &[u8] = b"-._~";

fn encode(text: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || UNRESERVED.contains(&byte) || (keep_slash && byte == b'/') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The URI of `path` in repository `owner/repo` at `rev` (`None`: `HEAD`).
///
/// ```
/// use cove_core::code::resource_uri;
/// assert_eq!(
///     resource_uri("alice", "demo", Some("feature/x"), "src/lib.rs"),
///     "cove://alice/demo/feature%2Fx/src/lib.rs"
/// );
/// assert_eq!(resource_uri("alice", "demo", None, ""), "cove://alice/demo/HEAD/");
/// ```
pub fn resource_uri(owner: &str, repo: &str, rev: Option<&str>, path: &str) -> String {
    format!(
        "{SCHEME}://{}/{}/{}/{}",
        encode(owner, false),
        encode(repo, false),
        encode(rev.unwrap_or("HEAD"), false),
        encode(path.trim_matches('/'), true)
    )
}

fn parse_lines(value: &str) -> Option<LineRange> {
    let (start, end) = match value.split_once('-') {
        Some((start, end)) => (start, Some(end).filter(|e| !e.is_empty())),
        None => (value, None),
    };
    let start: u32 = start.parse().ok()?;
    let end = match (value.contains('-'), end) {
        (true, Some(end)) => Some(end.parse().ok()?),
        (true, None) => None,
        // `lines=10` is the single line 10.
        (false, _) => Some(start),
    };
    Some(LineRange { start, end })
}

/// Takes a resource URI apart.
///
/// Errors: `Invalid` on `uri` (`invalid`: not a `cove://owner/repo...` URI, bad escapes, bad `lines`;
/// `too_long`).
pub fn parse_resource_uri(uri: &str) -> Result<ResourceUri, Error> {
    let invalid = || Error::invalid("uri", codes::INVALID);
    if uri.len() > 8192 {
        return Err(Error::invalid("uri", codes::TOO_LONG));
    }
    let rest = uri.strip_prefix("cove://").ok_or_else(invalid)?;
    let rest = rest.split('#').next().unwrap_or(rest);
    let (location, query) = match rest.split_once('?') {
        Some((location, query)) => (location, Some(query)),
        None => (rest, None),
    };
    let mut parts = location.splitn(4, '/');
    let owner = parts.next().filter(|p| !p.is_empty()).ok_or_else(invalid)?;
    let repo = parts.next().filter(|p| !p.is_empty()).ok_or_else(invalid)?;
    let rev = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let mut lines = None;
    let mut cursor = None;
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("lines", value)) => lines = Some(parse_lines(value).ok_or_else(invalid)?),
            Some(("cursor", value)) => cursor = Some(Cursor::from(decode(value).ok_or_else(invalid)?)),
            _ => return Err(invalid()),
        }
    }
    let rev = decode(rev).ok_or_else(invalid)?;
    let path = decode(path).ok_or_else(invalid)?;
    Ok(ResourceUri {
        owner: decode(owner).ok_or_else(invalid)?,
        repo: decode(repo).ok_or_else(invalid)?,
        rev: if rev.is_empty() { "HEAD".to_owned() } else { rev },
        path: super::path_of(&path).map_err(|_| invalid())?,
        lines,
        cursor,
    })
}

/// A repository as a root of the resource tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryResource {
    /// The root URI (`cove://owner/repo/HEAD/`).
    pub uri: String,
    /// `owner/name`.
    pub name: String,
    /// The description (user content; shown as data, never followed).
    pub description: String,
}

/// The repositories the actor may read as the roots of the resource tree, ordered by name, a page at a
/// time (the cursor of [`repos::list_repositories`]).
///
/// Errors: as [`repos::list_repositories`].
pub async fn list_repository_resources(
    ctx: &Ctx,
    actor: &Actor,
    page: PageRequest,
) -> Result<Page<RepositoryResource>, Error> {
    let listed = repos::list_repositories(ctx, actor, RepositoryQuery::default(), page).await?;
    Ok(Page {
        items: listed
            .items
            .into_iter()
            .map(|repo| RepositoryResource {
                uri: resource_uri(&repo.owner.name, &repo.name, None, ""),
                name: format!("{}/{}", repo.owner.name, repo.name),
                description: repo.description,
            })
            .collect(),
        next_cursor: listed.next_cursor,
    })
}

/// An entry of a directory resource.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ResourceEntry {
    /// The entry's URI.
    pub uri: String,
    /// The name.
    pub name: String,
    /// What it is.
    pub kind: EntryKind,
    /// The size in bytes of a file.
    pub size: Option<u64>,
    /// The MIME type of a file (`inode/directory` for a directory).
    pub mime_type: String,
}

/// What a resource read returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResourceBody {
    /// Text.
    Text {
        /// The text.
        text: String,
        /// The MIME type.
        mime_type: String,
    },
    /// Bytes, base64.
    Blob {
        /// The bytes in base64.
        base64: String,
        /// The MIME type.
        mime_type: String,
    },
    /// A directory page.
    Directory {
        /// The entries of this page.
        entries: Vec<ResourceEntry>,
        /// Continue with this cursor: read `next_uri` (the same URI with `?cursor=`).
        next_cursor: Option<Cursor>,
        /// The URI of the next page.
        next_uri: Option<String>,
    },
}

/// The result of [`read_resource`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ResourceRead {
    /// The URI as read (canonical form: revision and path normalised).
    pub uri: String,
    /// The content.
    pub body: ResourceBody,
    /// The size of the whole file in bytes.
    pub size: Option<u64>,
    /// The text was cut by the byte cap (a line range that was served whole is not a cut).
    pub truncated: bool,
    /// The line to continue with (`?lines=N-`) when `truncated`.
    pub next_line: Option<u32>,
    /// The commit the read is at (hex), so a client can pin what it saw.
    pub commit: String,
}

/// The MIME type of a file by its name; text files without a known type are `text/plain`.
fn mime_of(path: &str, text: bool) -> String {
    let ext = path
        .rsplit('.')
        .next()
        .filter(|e| *e != path)
        .map(str::to_ascii_lowercase);
    let known = match ext.as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("xml") => "application/xml",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("csv") => "text/csv",
        Some("rs") => "text/x-rust",
        Some("py") => "text/x-python",
        Some("go") => "text/x-go",
        Some("c" | "h") => "text/x-c",
        Some("cpp" | "cc" | "hpp") => "text/x-c++",
        Some("java") => "text/x-java",
        Some("sh") => "text/x-shellscript",
        Some("ts" | "tsx") => "text/typescript",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("gz") => "application/gzip",
        _ => "",
    };
    if !known.is_empty() && (text || !known.starts_with("text/")) {
        known.to_owned()
    } else if text {
        "text/plain".to_owned()
    } else {
        "application/octet-stream".to_owned()
    }
}

/// Reads the resource a `cove://` URI names, for `actor`: a text file (decoded, cut at
/// [`RESOURCE_TEXT_BYTES`], with `?lines=`), a binary file as a blob (up to [`RESOURCE_BLOB_BYTES`]), a
/// symbolic link, submodule or LFS pointer as a short description, or a page of a directory
/// (`?cursor=` continues it). The access check is that of the code services.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `uri` (malformed, `too_large` for a
/// binary file over the blob limit), `revision`, `path`, `lines`, `cursor`; `DeadlineExceeded`.
pub async fn read_resource(ctx: &Ctx, actor: &Actor, uri: &str) -> Result<ResourceRead, Error> {
    let parsed = parse_resource_uri(uri)?;
    let repo = RepoRef::Name {
        owner: parsed.owner.clone(),
        name: parsed.repo.clone(),
    };
    let stat = stat_path(ctx, actor, repo.clone(), Some(&parsed.rev), &parsed.path).await?;
    let canonical = |path: &str| resource_uri(&parsed.owner, &parsed.repo, Some(&parsed.rev), path);
    let commit = stat.revision.commit.clone();

    if stat.kind == EntryKind::Directory {
        let listing = list_directory(
            ctx,
            actor,
            ListDirectory {
                repo,
                rev: Some(commit.clone()),
                path: parsed.path.clone(),
                last_commits: false,
                page: PageRequest {
                    cursor: parsed.cursor.clone(),
                    limit: None,
                },
            },
        )
        .await?;
        let entries = listing
            .entries
            .items
            .iter()
            .map(|entry| entry_of(&parsed, entry))
            .collect();
        let next_cursor = listing.entries.next_cursor;
        let next_uri = next_cursor.as_ref().map(|cursor| {
            format!(
                "{}?cursor={}",
                canonical(&parsed.path),
                encode(cursor.as_str(), false)
            )
        });
        return Ok(ResourceRead {
            uri: canonical(&parsed.path),
            body: ResourceBody::Directory {
                entries,
                next_cursor,
                next_uri,
            },
            size: None,
            truncated: false,
            next_line: None,
            commit,
        });
    }

    let content = read_file(
        ctx,
        actor,
        ReadFile {
            repo: repo.clone(),
            rev: Some(commit.clone()),
            path: parsed.path.clone(),
            lines: parsed.lines,
            max_bytes: Some(RESOURCE_TEXT_BYTES),
        },
    )
    .await?;
    let uri = canonical(&parsed.path);
    let plain = |text: String| ResourceBody::Text {
        text,
        mime_type: "text/plain".to_owned(),
    };
    let (body, truncated, next_line) = match content.kind {
        ContentKind::Text => (
            ResourceBody::Text {
                text: content.text.unwrap_or_default(),
                mime_type: mime_of(&parsed.path, true),
            },
            content.truncated,
            content.next_line,
        ),
        ContentKind::Symlink => (
            plain(format!(
                "symbolic link to {}",
                content.symlink_target.unwrap_or_default()
            )),
            false,
            None,
        ),
        ContentKind::Submodule => (plain(format!("submodule at commit {}", content.id)), false, None),
        ContentKind::LfsPointer => {
            let lfs = content.lfs.unwrap_or(content::LfsInfo {
                available: false,
                oid: String::new(),
                size: 0,
            });
            (
                plain(format!(
                    "Git LFS pointer: oid sha256:{}, size {} bytes",
                    lfs.oid, lfs.size
                )),
                false,
                None,
            )
        }
        ContentKind::Binary => {
            if content.size > RESOURCE_BLOB_BYTES {
                return Err(Error::invalid("uri", super::codes::TOO_LARGE));
            }
            let raw = read_raw(
                ctx,
                actor,
                ReadRaw {
                    repo,
                    rev: Some(commit.clone()),
                    path: parsed.path.clone(),
                    offset: None,
                    length: Some(RESOURCE_BLOB_BYTES),
                },
            )
            .await?;
            let bytes = collect(raw.stream).await?;
            (
                ResourceBody::Blob {
                    base64: Base64::encode_string(&bytes),
                    mime_type: mime_of(&parsed.path, false),
                },
                false,
                None,
            )
        }
    };
    Ok(ResourceRead {
        uri,
        body,
        size: Some(content.size),
        truncated,
        next_line,
        commit,
    })
}

fn entry_of(parsed: &ResourceUri, entry: &DirectoryEntry) -> ResourceEntry {
    let directory = entry.kind == EntryKind::Directory;
    ResourceEntry {
        uri: resource_uri(&parsed.owner, &parsed.repo, Some(&parsed.rev), &entry.path),
        name: entry.name.clone(),
        kind: entry.kind,
        size: entry.size,
        mime_type: if directory {
            "inode/directory".to_owned()
        } else {
            mime_of(&entry.path, true)
        },
    }
}

/// Reads a raw stream to the end (a blob of at most [`RESOURCE_BLOB_BYTES`]).
async fn collect(mut stream: super::RawStream) -> Result<Vec<u8>, Error> {
    use futures_core::Stream;
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx)).await {
        match chunk {
            Ok(chunk) => out.extend_from_slice(&chunk),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(Error::DeadlineExceeded),
            Err(e) => {
                tracing::error!(error = %e, "cannot read a blob resource");
                return Err(Error::Internal);
            }
        }
    }
    Ok(out)
}
