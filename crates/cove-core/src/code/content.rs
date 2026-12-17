//! File content at a revision (E07.2): text with line ranges, size caps and encoding detection; a byte
//! stream for raw reads; links, submodules and LFS pointers reported as such.

use cove_git::code::{self as git};
use serde::Serialize;

use super::{
    EntryKind, GIT_TIMEOUT, ResolvedRevision, STREAM_TIMEOUT, authorize, codes as code_codes, git_error,
    path_of, revision_of,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::repos::RepoRef;

/// The text returned by default: 64 KiB (about 16,000 tokens).
pub const DEFAULT_TEXT_BYTES: u64 = 64 * 1024;
/// The most text one call returns: 1 MiB.
pub const MAX_TEXT_BYTES: u64 = 1024 * 1024;
/// A line range needs the file read from its start: files over this size (16 MiB) are refused with
/// `too_large` for line ranges; read them as raw bytes or without a range.
pub const MAX_LINE_SCAN_BYTES: u64 = 16 * 1024 * 1024;
/// How much of a file is looked at to tell text from binary.
const SNIFF_BYTES: usize = 8000;
/// More replacement characters than this share of the sniffed bytes: not text.
const MAX_BAD_SHARE: usize = 10;

/// How the bytes of a text file were decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextEncoding {
    /// Valid UTF-8.
    Utf8,
    /// Valid UTF-8 with a byte order mark (removed).
    Utf8Bom,
    /// UTF-16 little endian with a byte order mark.
    Utf16Le,
    /// UTF-16 big endian with a byte order mark.
    Utf16Be,
    /// Not valid UTF-8 (a legacy encoding such as Latin-1) but text by the binary heuristic: decoded with
    /// replacement characters.
    Utf8Lossy,
}

/// What a file is, as far as its content goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentKind {
    /// Text: [`FileContent::text`] is set.
    Text,
    /// Binary content (a NUL byte or mostly invalid text in the first 8,000 bytes); read it raw.
    Binary,
    /// A symbolic link: [`FileContent::symlink_target`] is set.
    Symlink,
    /// A submodule: [`FileContent::id`] is the commit in the other repository.
    Submodule,
    /// A Git LFS pointer: [`FileContent::lfs`] is set, the content lives on an LFS server.
    LfsPointer,
}

/// A Git LFS pointer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LfsInfo {
    /// The SHA-256 of the real content (hex).
    pub oid: String,
    /// The size of the real content in bytes.
    pub size: u64,
    /// This repository holds the object: the content is returned instead of the pointer (E19.4).
    pub available: bool,
}

/// What a path is at a revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PathStat {
    /// The revision.
    pub revision: ResolvedRevision,
    /// The path (normalised).
    pub path: String,
    /// What it is.
    pub kind: EntryKind,
    /// The object id (hex): a blob, a tree (directory) or, for a submodule, the other repository's commit.
    pub id: String,
    /// The size in bytes of a file or link; 0 otherwise.
    pub size: u64,
    /// The target of a symbolic link.
    pub symlink_target: Option<String>,
    /// Set when the file is a Git LFS pointer.
    pub lfs: Option<LfsInfo>,
}

impl From<git::PathInfo> for PathStat {
    fn from(info: git::PathInfo) -> Self {
        Self {
            revision: info.revision.into(),
            path: info.path,
            kind: info.kind.into(),
            id: info.id.to_hex(),
            size: info.size,
            symlink_target: info.symlink_target,
            lfs: info.lfs.map(|p| LfsInfo {
                oid: p.oid,
                size: p.size,
                available: false,
            }),
        }
    }
}

/// What `path` is at a revision: kind, size, link target, LFS pointer. Directories are answered too, so a
/// caller can decide between [`list_directory`](super::list_directory) and [`read_file`].
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision`, `path`;
/// `DeadlineExceeded`.
pub async fn stat_path(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    rev: Option<&str>,
    path: &str,
) -> Result<PathStat, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let rev = revision_of(rev)?;
    let path = path_of(path)?;
    let mut stat = ctx
        .repos()
        .path_info(id.get(), &rev, &path, library_deadline(GIT_TIMEOUT))
        .await
        .map(PathStat::from)
        .map_err(|e| git_error(id, "stat a path", e))?;
    if let Some(lfs) = stat.lfs.as_mut() {
        lfs.available = crate::lfs::holds(ctx, id, &lfs.oid, lfs.size).await?;
        if lfs.available {
            // The size of the file is the size of the content, as in a checkout.
            stat.size = lfs.size;
        }
    }
    Ok(stat)
}

/// A range of lines, 1-based and inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRange {
    /// The first line (at least 1).
    pub start: u32,
    /// The last line; absent: as many as the byte cap allows.
    pub end: Option<u32>,
}

/// Input of [`read_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadFile {
    /// The repository.
    pub repo: RepoRef,
    /// The revision; `HEAD` when absent.
    pub rev: Option<String>,
    /// The file.
    pub path: String,
    /// Return only these lines.
    pub lines: Option<LineRange>,
    /// The cap on the returned text: [`DEFAULT_TEXT_BYTES`] when absent, at most [`MAX_TEXT_BYTES`].
    pub max_bytes: Option<u64>,
}

/// A file read as text, or what it is instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FileContent {
    /// The revision it is read at.
    pub revision: ResolvedRevision,
    /// The path (normalised).
    pub path: String,
    /// What the content is.
    pub kind: ContentKind,
    /// The object id (hex).
    pub id: String,
    /// The size of the whole file in bytes.
    pub size: u64,
    /// The decoded text (`kind` is `text`); with a line range only those lines, as they are in the file
    /// (line endings kept).
    pub text: Option<String>,
    /// How the text was decoded.
    pub encoding: Option<TextEncoding>,
    /// The first line returned (1-based); 0 when no line is returned.
    pub start_line: u32,
    /// The last line returned; 0 when no line is returned.
    pub end_line: u32,
    /// The number of lines of the whole file; absent when only a prefix of a larger file was read.
    pub total_lines: Option<u32>,
    /// The text ends before the requested range or the file did (the byte cap): continue with
    /// `next_line`, or with a raw read for a file without lines.
    pub truncated: bool,
    /// The line to continue with when `truncated`.
    pub next_line: Option<u32>,
    /// The target of a symbolic link.
    pub symlink_target: Option<String>,
    /// Set for a Git LFS pointer.
    pub lfs: Option<LfsInfo>,
}

/// The result of decoding a prefix of a file.
enum Decoded {
    Text { text: String, encoding: TextEncoding },
    Binary,
}

/// Decides whether `bytes` (a whole file or a prefix of one: `complete` false) are text, and decodes
/// them. A multi-byte character cut at the end of a prefix is dropped.
fn decode(bytes: &[u8], complete: bool) -> Decoded {
    // Byte order marks.
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Decoded::Text {
            text: decode_utf16(rest, u16::from_le_bytes, complete),
            encoding: TextEncoding::Utf16Le,
        };
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Decoded::Text {
            text: decode_utf16(rest, u16::from_be_bytes, complete),
            encoding: TextEncoding::Utf16Be,
        };
    }
    let (bytes, bom) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(rest) => (rest, true),
        None => (bytes, false),
    };
    let sniff = &bytes[..bytes.len().min(SNIFF_BYTES)];
    if sniff.contains(&0) {
        return Decoded::Binary;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Decoded::Text {
            text: text.to_owned(),
            encoding: if bom {
                TextEncoding::Utf8Bom
            } else {
                TextEncoding::Utf8
            },
        },
        Err(e) if !complete && e.error_len().is_none() => Decoded::Text {
            text: String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned(),
            encoding: if bom {
                TextEncoding::Utf8Bom
            } else {
                TextEncoding::Utf8
            },
        },
        Err(_) => {
            let lossy = String::from_utf8_lossy(sniff);
            let bad = lossy.chars().filter(|c| *c == '\u{FFFD}').count();
            if bad * 100 > sniff.len() * MAX_BAD_SHARE {
                return Decoded::Binary;
            }
            Decoded::Text {
                text: String::from_utf8_lossy(bytes).into_owned(),
                encoding: TextEncoding::Utf8Lossy,
            }
        }
    }
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16, complete: bool) -> String {
    let (pairs, _odd_byte) = bytes.as_chunks::<2>();
    let mut units: Vec<u16> = pairs.iter().map(|c| unit(*c)).collect();
    // A prefix may end between the two halves of a surrogate pair.
    if !complete && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
        units.pop();
    }
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// The byte offset where each line starts (the first is 0). A final line without `\n` counts; a text that
/// ends in `\n` has no extra empty line.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' && i + 1 < text.len() {
            starts.push(i + 1);
        }
    }
    if text.is_empty() {
        starts.clear();
    }
    starts
}

fn cut_at_boundary(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn count_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Reads a file at a revision as text. Binary files are reported as such (read them with [`read_raw`]),
/// symbolic links with their target, submodules with their commit, LFS pointers with the pointer's data.
///
/// Without a line range the text is the start of the file, cut at `max_bytes` ([`DEFAULT_TEXT_BYTES`]
/// unless given, at most [`MAX_TEXT_BYTES`]) with `truncated` set. With a range the lines are counted
/// from the file's start (files up to [`MAX_LINE_SCAN_BYTES`]) and `total_lines` is known; the byte cap
/// applies to the returned lines, and `next_line` says where to go on.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision`, `path` (`unknown`,
/// `not_a_file` for a directory), `lines` (`invalid`, `out_of_range` when the range starts after the last
/// line, `too_large` for a file over [`MAX_LINE_SCAN_BYTES`]), `max_bytes` (`out_of_range`);
/// `DeadlineExceeded`.
pub async fn read_file(ctx: &Ctx, actor: &Actor, input: ReadFile) -> Result<FileContent, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let rev = revision_of(input.rev.as_deref())?;
    let path = path_of(&input.path)?;
    let cap = match input.max_bytes {
        None => DEFAULT_TEXT_BYTES,
        Some(0) => return Err(Error::invalid("max_bytes", codes::OUT_OF_RANGE)),
        Some(n) => n.min(MAX_TEXT_BYTES),
    };
    if let Some(range) = input.lines
        && (range.start == 0 || range.end.is_some_and(|end| end < range.start))
    {
        return Err(Error::invalid("lines", codes::INVALID));
    }

    let info = ctx
        .repos()
        .path_info(id.get(), &rev, &path, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(id, "stat a file", e))?;
    let mut content = FileContent {
        revision: info.revision.clone().into(),
        path: info.path.clone(),
        kind: ContentKind::Text,
        id: info.id.to_hex(),
        size: info.size,
        text: None,
        encoding: None,
        start_line: 0,
        end_line: 0,
        total_lines: None,
        truncated: false,
        next_line: None,
        symlink_target: None,
        lfs: None,
    };
    match info.kind {
        git::EntryKind::Directory => return Err(Error::invalid("path", code_codes::NOT_A_FILE)),
        git::EntryKind::Submodule => {
            content.kind = ContentKind::Submodule;
            return Ok(content);
        }
        git::EntryKind::Symlink => {
            content.kind = ContentKind::Symlink;
            content.symlink_target = info.symlink_target;
            return Ok(content);
        }
        git::EntryKind::File | git::EntryKind::Executable => {}
    }
    // A pointer whose object the repository holds is read as the file it stands for (E19.4).
    let mut size = info.size;
    let mut lfs_oid = None;
    if let Some(pointer) = info.lfs {
        let available = crate::lfs::holds(ctx, id, &pointer.oid, pointer.size).await?;
        content.lfs = Some(LfsInfo {
            oid: pointer.oid.clone(),
            size: pointer.size,
            available,
        });
        if !available {
            content.kind = ContentKind::LfsPointer;
            return Ok(content);
        }
        size = pointer.size;
        content.size = size;
        lfs_oid = Some(pointer.oid);
    }
    if size == 0 {
        content.text = Some(String::new());
        content.encoding = Some(TextEncoding::Utf8);
        content.total_lines = Some(0);
        return Ok(content);
    }

    // Look at the start first: binary files are not read further.
    let revision_commit = info.revision.commit.to_hex();
    let read = |offset: u64, max_bytes: u64| {
        let request = git::ReadFile {
            rev: revision_commit.clone(),
            path: path.clone(),
            offset,
            max_bytes,
        };
        let lfs_oid = lfs_oid.clone();
        async move {
            if let Some(oid) = lfs_oid {
                return crate::lfs::read_object_prefix(ctx, id, &oid, offset, max_bytes)
                    .await?
                    .ok_or(Error::NotFound);
            }
            ctx.repos()
                .read_file(id.get(), request, library_deadline(GIT_TIMEOUT))
                .await
                .map(|read| read.data)
                .map_err(|e| git_error(id, "read a file", e))
        }
    };
    let want_all = input.lines.is_some();
    if want_all && size > MAX_LINE_SCAN_BYTES {
        return Err(Error::invalid("lines", code_codes::TOO_LARGE));
    }
    // Files up to 1 MiB and every line range read the whole file (so the number of lines is known); a
    // larger file without a range reads a prefix with room for the cap and a cut character.
    let first_len = if want_all || size <= MAX_TEXT_BYTES {
        size.min(MAX_LINE_SCAN_BYTES)
    } else {
        size.min(cap + 4)
    };
    let head_len = first_len.min(SNIFF_BYTES as u64 * 2);
    let mut bytes = read(0, head_len).await?;
    let mut complete = bytes.len() as u64 >= size;
    if matches!(decode(&bytes, complete), Decoded::Binary) {
        content.kind = ContentKind::Binary;
        return Ok(content);
    }
    if (bytes.len() as u64) < first_len {
        bytes = read(0, first_len).await?;
        complete = bytes.len() as u64 >= size;
    }
    let Decoded::Text { text, encoding } = decode(&bytes, complete) else {
        content.kind = ContentKind::Binary;
        return Ok(content);
    };
    content.encoding = Some(encoding);

    let starts = line_starts(&text);
    if complete {
        content.total_lines = Some(count_u32(starts.len()));
    }
    let (first, last_wanted) = match input.lines {
        Some(range) => (range.start as usize - 1, range.end.map(|e| e as usize)),
        None => (0, None),
    };
    if first >= starts.len() && !(first == 0 && starts.is_empty()) {
        return Err(Error::invalid("lines", codes::OUT_OF_RANGE));
    }
    let end_limit = last_wanted.map_or(starts.len(), |e| e.min(starts.len()));
    let line_end = |i: usize| starts.get(i + 1).copied().unwrap_or(text.len());
    let from = starts.get(first).copied().unwrap_or(0);
    // Take whole lines while they fit the byte cap.
    let cap = usize::try_from(cap).unwrap_or(usize::MAX);
    let mut upto = from;
    let mut taken = 0usize;
    for i in first..end_limit {
        let end = line_end(i);
        if end - from > cap {
            break;
        }
        upto = end;
        taken += 1;
    }
    // One line longer than the cap: cut it.
    let mut partial = false;
    if taken == 0 && first < end_limit {
        upto = from + cut_at_boundary(&text[from..line_end(first)], cap).len();
        taken = 1;
        partial = true;
    }
    let truncated = partial || first + taken < end_limit || !complete;
    content.text = Some(text[from..upto].to_owned());
    if taken > 0 {
        content.start_line = count_u32(first + 1);
        content.end_line = count_u32(first + taken);
    }
    content.truncated = truncated;
    if truncated && !partial && first + taken < starts.len() {
        content.next_line = Some(count_u32(first + taken + 1));
    }
    Ok(content)
}

/// Input of [`read_raw`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadRaw {
    /// The repository.
    pub repo: RepoRef,
    /// The revision; `HEAD` when absent.
    pub rev: Option<String>,
    /// The file.
    pub path: String,
    /// The first byte; absent: 0.
    pub offset: Option<u64>,
    /// How many bytes at most; absent: to the end.
    pub length: Option<u64>,
}

/// The bytes of a file in chunks: from the repository, or, for a Git LFS pointer whose object the
/// repository holds, from the object store.
pub type RawStream =
    std::pin::Pin<Box<dyn futures_core::Stream<Item = std::io::Result<bytes::Bytes>> + Send>>;

/// The chunks of an object as [`bytes::Bytes`].
struct ObjectChunks(crate::attachments::ByteStream);

impl futures_core::Stream for ObjectChunks {
    type Item = std::io::Result<bytes::Bytes>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.0)
            .poll_next(cx)
            .map(|item| item.map(|chunk| chunk.map(bytes::Bytes::from)))
    }
}

/// A file as a stream of bytes, with what is known about it.
#[non_exhaustive]
pub struct RawFile {
    /// What the path is: revision, kind, size, id.
    pub stat: PathStat,
    /// The first byte of the stream within the file.
    pub offset: u64,
    /// The number of bytes the stream delivers.
    pub length: u64,
    /// The bytes in chunks of at most 64 KiB; memory stays flat however large the blob. Dropping it stops
    /// the read. The last item is an `io::Error` when the transfer failed (kind `TimedOut` for the
    /// deadline).
    pub stream: RawStream,
}

impl std::fmt::Debug for RawFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawFile")
            .field("stat", &self.stat)
            .field("offset", &self.offset)
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

/// Streams the bytes of a file at a revision (a range with `offset` and `length`). The deadline of the
/// call covers the whole transfer, up to one hour.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision`, `path` (`unknown`,
/// `not_a_file` for a directory, a link or a submodule), `offset` (`out_of_range` past the end);
/// `DeadlineExceeded`.
pub async fn read_raw(ctx: &Ctx, actor: &Actor, input: ReadRaw) -> Result<RawFile, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let rev = revision_of(input.rev.as_deref())?;
    let path = path_of(&input.path)?;
    let offset = input.offset.unwrap_or(0);
    // A pointer whose object the repository holds is served as the object (E19.4).
    let probe = ctx
        .repos()
        .path_info(id.get(), &rev, &path, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(id, "stat a path", e))?;
    if let Some(pointer) = &probe.lfs
        && crate::lfs::holds(ctx, id, &pointer.oid, pointer.size).await?
    {
        let size = pointer.size;
        if offset > size {
            return Err(Error::invalid("offset", codes::OUT_OF_RANGE));
        }
        let length = input.length.unwrap_or(u64::MAX).min(size - offset);
        let reader = crate::lfs::open_range(ctx, id, &pointer.oid, offset, length)
            .await?
            .ok_or(Error::NotFound)?;
        let mut stat = PathStat::from(probe.clone());
        stat.size = size;
        if let Some(lfs) = stat.lfs.as_mut() {
            lfs.available = true;
        }
        return Ok(RawFile {
            stat,
            offset,
            length,
            stream: Box::pin(ObjectChunks(crate::attachments::ByteStream::new(reader))),
        });
    }
    let stream = ctx
        .repos()
        .stream_file(
            id.get(),
            git::StreamFile {
                rev,
                path,
                offset,
                length: input.length,
            },
            library_deadline(STREAM_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(id, "stream a file", e))?;
    let size = stream.info.size;
    if matches!(stream.info.kind, git::EntryKind::Symlink) {
        return Err(Error::invalid("path", code_codes::NOT_A_FILE));
    }
    if offset > size {
        return Err(Error::invalid("offset", codes::OUT_OF_RANGE));
    }
    let length = input.length.unwrap_or(u64::MAX).min(size - offset);
    Ok(RawFile {
        stat: PathStat::from(stream.info.clone()),
        offset,
        length,
        stream: Box::pin(stream),
    })
}
