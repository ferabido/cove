//! File content at a revision (E07.2): bounded reads and a byte stream with flat memory.

use std::io::Read;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use tokio::sync::{mpsc, oneshot};

use crate::code::{EntryKind, Located, check_cancel, locate, lossy, rev, split_path};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// The most bytes one [`RepoStorage::read_file`] call returns, whatever the caller asks for: 64 MiB.
/// Larger content is read in ranges or streamed ([`RepoStorage::stream_file`]).
pub const MAX_READ_BYTES: u64 = 64 * 1024 * 1024;

/// The size of the chunks of a stream.
const CHUNK: usize = 64 * 1024;
/// How many chunks may wait in a stream's channel (so memory stays at about 256 KiB per stream).
const CHANNEL_CHUNKS: usize = 4;
/// A symbolic link target longer than this is cut.
const MAX_LINK_TARGET: u64 = 4096;
/// A Git LFS pointer is smaller than this (1024 bytes by the specification).
const MAX_POINTER: u64 = 1024;

/// A Git LFS pointer file: the real content lives on an LFS server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LfsPointer {
    /// The SHA-256 of the real content, lower-case hex.
    pub oid: String,
    /// The size of the real content in bytes.
    pub size: u64,
}

/// Recognises a Git LFS pointer file (`version https://git-lfs.github.com/spec/v1`, `oid sha256:<hex>`,
/// `size <n>`, in this order, further `key value` lines allowed after them, under 1024 bytes).
///
/// ```
/// let pointer = b"version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n";
/// let parsed = cove_git::code::parse_lfs_pointer(pointer).unwrap();
/// assert_eq!(parsed.size, 12345);
/// assert!(cove_git::code::parse_lfs_pointer(b"hello\n").is_none());
/// ```
#[must_use]
pub fn parse_lfs_pointer(data: &[u8]) -> Option<LfsPointer> {
    if data.len() as u64 >= MAX_POINTER {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    let version = lines.next()?;
    if !version.starts_with("version ") || !version.contains("git-lfs") {
        return None;
    }
    let oid_line = lines.next()?;
    let oid = oid_line.strip_prefix("oid sha256:")?;
    if oid.len() != 64 || !oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let size = lines.next()?.strip_prefix("size ")?.parse::<u64>().ok()?;
    Some(LfsPointer {
        oid: oid.to_owned(),
        size,
    })
}

/// What a path is at a revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathInfo {
    /// The revision.
    pub revision: rev::Revision,
    /// The normalised path.
    pub path: String,
    /// What it is.
    pub kind: EntryKind,
    /// The object: a blob, a tree (directory), or for a submodule the commit of the other repository.
    pub id: ObjectId,
    /// The size in bytes of a file or symbolic link; 0 otherwise.
    pub size: u64,
    /// The target of a symbolic link (cut at 4096 bytes).
    pub symlink_target: Option<String>,
    /// Set when the file is a Git LFS pointer.
    pub lfs: Option<LfsPointer>,
}

fn info(repo: &ferabido::Repository, request_rev: &str, path: &str) -> Result<(PathInfo, Located), GitError> {
    let revision = rev::resolve(repo, request_rev)?;
    let components = split_path(path)?;
    let located = locate(repo, &revision.tree.0, &components)?;
    let kind = located.kind();
    let id = located.id();
    let mut size = 0;
    let mut symlink_target = None;
    let mut lfs = None;
    match kind {
        EntryKind::File | EntryKind::Executable | EntryKind::Symlink => {
            let mut reader = repo.blob_reader(&id)?;
            size = reader.size();
            if kind == EntryKind::Symlink {
                let mut data = Vec::new();
                (&mut reader).take(MAX_LINK_TARGET).read_to_end(&mut data)?;
                symlink_target = Some(lossy(&data));
            } else if size < MAX_POINTER {
                let mut data = Vec::new();
                reader.read_to_end(&mut data)?;
                lfs = parse_lfs_pointer(&data);
            }
        }
        EntryKind::Directory | EntryKind::Submodule => {}
    }
    Ok((
        PathInfo {
            revision,
            path: components.join("/"),
            kind,
            id: ObjectId::from_ferabido(id),
            size,
            symlink_target,
            lfs,
        },
        located,
    ))
}

/// A request for [`RepoStorage::read_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadFile {
    /// The revision.
    pub rev: String,
    /// The file.
    pub path: String,
    /// The first byte to return.
    pub offset: u64,
    /// At most this many bytes (clamped to [`MAX_READ_BYTES`]).
    pub max_bytes: u64,
}

/// Bytes of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBytes {
    /// What the path is.
    pub info: PathInfo,
    /// The first byte of `data` in the file.
    pub offset: u64,
    /// The bytes read: fewer than asked when the file ends.
    pub data: Vec<u8>,
    /// `data` reaches the end of the file.
    pub eof: bool,
}

/// Skips `n` bytes of `reader` without keeping them.
fn skip(reader: &mut impl Read, mut n: u64, cancel: &ferabido::Cancel) -> Result<(), GitError> {
    let mut sink = vec![0u8; CHUNK];
    while n > 0 {
        check_cancel(cancel)?;
        let want = usize::try_from(n.min(CHUNK as u64)).unwrap_or(CHUNK);
        let got = reader.read(&mut sink[..want])?;
        if got == 0 {
            break;
        }
        n -= got as u64;
    }
    Ok(())
}

impl RepoStorage {
    /// What `path` is at a revision of repository `id`: kind, size, symbolic link target, LFS pointer. A
    /// directory is answered too (kind [`EntryKind::Directory`]); only the object header of a file is read,
    /// except for files under 1 KiB (LFS check) and links.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::InvalidPath`],
    /// [`GitError::PathNotFound`], [`GitError::NotFound`], [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn path_info(
        &self,
        id: impl Into<RepoKey>,
        rev: &str,
        path: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<PathInfo, GitError> {
        let key = id.into();
        let (rev, path) = (rev.to_owned(), path.to_owned());
        self.executor()
            .with_repo(key, self.path(key), "path_info", deadline, move |repo, _| {
                info(repo, &rev, &path).map(|found| found.0)
            })
            .await
    }

    /// Reads up to [`ReadFile::max_bytes`] bytes of a file from [`ReadFile::offset`], in memory (at most
    /// [`MAX_READ_BYTES`]). For text with line ranges, size caps and encoding detection use the service
    /// of `cove-core`; for content of any size use [`stream_file`](Self::stream_file).
    ///
    /// # Errors
    /// As [`path_info`](Self::path_info), and [`GitError::NotAFile`] for a directory or a submodule.
    pub async fn read_file(
        &self,
        id: impl Into<RepoKey>,
        request: ReadFile,
        deadline: impl Into<Deadline>,
    ) -> Result<FileBytes, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "read_file", deadline, move |repo, cancel| {
                let (info, located) = info(repo, &request.rev, &request.path)?;
                if matches!(info.kind, EntryKind::Directory | EntryKind::Submodule) {
                    return Err(GitError::NotAFile);
                }
                let mut reader = repo.blob_reader(&located.id())?;
                skip(&mut reader, request.offset, cancel)?;
                let want = request.max_bytes.min(MAX_READ_BYTES);
                let mut data = Vec::with_capacity(usize::try_from(want.min(info.size)).unwrap_or(0));
                (&mut reader).take(want).read_to_end(&mut data)?;
                let eof = request.offset.saturating_add(data.len() as u64) >= info.size;
                Ok(FileBytes {
                    info,
                    offset: request.offset,
                    data,
                    eof,
                })
            })
            .await
    }
}

/// A request for [`RepoStorage::stream_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFile {
    /// The revision.
    pub rev: String,
    /// The file.
    pub path: String,
    /// The first byte to send.
    pub offset: u64,
    /// At most this many bytes; `None`: to the end.
    pub length: Option<u64>,
}

/// A file as a stream of chunks. Dropping it stops the library work. Memory stays flat: a few chunks of
/// 64 KiB, however large the blob.
pub struct FileStream {
    /// What the path is.
    pub info: PathInfo,
    rx: mpsc::Receiver<Result<Bytes, GitError>>,
}

impl std::fmt::Debug for FileStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileStream")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Stream for FileStream {
    /// A chunk, or the error that ended the transfer (the last item): `TimedOut` for the deadline.
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(Some(Err(e))) => {
                let kind = match e {
                    GitError::DeadlineExceeded => std::io::ErrorKind::TimedOut,
                    _ => std::io::ErrorKind::Other,
                };
                Poll::Ready(Some(Err(std::io::Error::new(kind, e.to_string()))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Sends `item` into the bounded channel without ever blocking past a cancellation: a consumer that
/// stalls does not hold the library thread beyond the deadline.
fn send(
    tx: &mpsc::Sender<Result<Bytes, GitError>>,
    mut item: Result<Bytes, GitError>,
    cancel: &ferabido::Cancel,
) -> Result<(), GitError> {
    let mut wait = Duration::from_micros(200);
    loop {
        match tx.try_send(item) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(GitError::Cancelled),
            Err(mpsc::error::TrySendError::Full(back)) => {
                check_cancel(cancel)?;
                item = back;
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(20));
            }
        }
    }
}

impl RepoStorage {
    /// Streams a file of repository `id` from [`StreamFile::offset`], without holding more than a few
    /// chunks in memory. Returns when the file is known (kind, size); the bytes follow through the
    /// stream. `deadline` covers the whole transfer: a stalled consumer or a slow client ends it with an
    /// error item. Dropping the stream cancels the read.
    ///
    /// # Errors
    /// As [`read_file`](Self::read_file); errors during the transfer arrive as the last item.
    pub async fn stream_file(
        &self,
        id: impl Into<RepoKey>,
        request: StreamFile,
        deadline: impl Into<Deadline>,
    ) -> Result<FileStream, GitError> {
        let key = id.into();
        let path = self.path(key);
        let git = self.executor().clone();
        let deadline = deadline.into();
        let (tx, rx) = mpsc::channel::<Result<Bytes, GitError>>(CHANNEL_CHUNKS);
        let (head_tx, head_rx) = oneshot::channel::<Result<PathInfo, GitError>>();
        let error_tx = tx.clone();
        tokio::spawn(async move {
            let job_tx = tx;
            let mut head_tx = Some(head_tx);
            let result = git
                .with_repo(key, path, "stream_file", deadline, move |repo, cancel| {
                    let (info, located) = match info(repo, &request.rev, &request.path) {
                        Ok(found) => found,
                        Err(e) => {
                            if let Some(head) = head_tx.take() {
                                let _ = head.send(Err(e));
                            }
                            return Ok(());
                        }
                    };
                    if matches!(info.kind, EntryKind::Directory | EntryKind::Submodule) {
                        if let Some(head) = head_tx.take() {
                            let _ = head.send(Err(GitError::NotAFile));
                        }
                        return Ok(());
                    }
                    let mut reader = repo.blob_reader(&located.id())?;
                    if let Some(head) = head_tx.take()
                        && head.send(Ok(info)).is_err()
                    {
                        return Ok(());
                    }
                    skip(&mut reader, request.offset, cancel)?;
                    let mut left = request.length.unwrap_or(u64::MAX);
                    while left > 0 {
                        check_cancel(cancel)?;
                        let want = usize::try_from(left.min(CHUNK as u64)).unwrap_or(CHUNK);
                        let mut buf = vec![0u8; want];
                        let mut filled = 0;
                        while filled < want {
                            let got = reader.read(&mut buf[filled..])?;
                            if got == 0 {
                                break;
                            }
                            filled += got;
                        }
                        if filled == 0 {
                            break;
                        }
                        buf.truncate(filled);
                        left -= filled as u64;
                        send(&job_tx, Ok(Bytes::from(buf)), cancel)?;
                        if filled < want {
                            break;
                        }
                    }
                    Ok(())
                })
                .await;
            if let Err(e) = result {
                // Before the head went out the caller gets the error from the closed oneshot below.
                let _ = error_tx.send(Err(e)).await;
            }
        });
        match head_rx.await {
            Ok(Ok(info)) => Ok(FileStream { info, rx }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                // The job ended before it answered: its error is the first item of the channel.
                let mut rx = rx;
                match rx.recv().await {
                    Some(Err(e)) => Err(e),
                    _ => Err(GitError::Closed),
                }
            }
        }
    }
}
