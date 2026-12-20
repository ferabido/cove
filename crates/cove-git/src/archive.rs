//! Archives of a revision (E15.3): `git archive` as a typed operation, written to a file.
//!
//! The library's archive call (the engine of `ferabido archive`, which writes the bytes of `git archive`) runs
//! on the executor's blocking pool with a deadline and a cancel token. The output goes to a file the caller
//! names, through a writer that stops at a size cap; the caller (`cove-core`) keeps the file in a cache and
//! streams it. Nothing here starts a process.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::code::rev;
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// The formats an archive can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    /// An uncompressed tar.
    Tar,
    /// A gzip-compressed tar (`level` 0 to 9).
    TarGz {
        /// The compression level.
        level: u32,
    },
    /// A zip file (`level` 0 to 9; 0 stores).
    Zip {
        /// The compression level.
        level: u32,
    },
}

impl ArchiveFormat {
    /// The file extension without the dot: `tar`, `tar.gz`, `zip`.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz { .. } => "tar.gz",
            ArchiveFormat::Zip { .. } => "zip",
        }
    }
}

/// What to archive and where to write it.
#[derive(Debug, Clone)]
pub struct ArchiveRequest {
    /// The revision: a branch, tag, commit id, `HEAD` (see [`crate::code`] for what a name may be).
    pub revision: String,
    /// The format.
    pub format: ArchiveFormat,
    /// Prepended to every path (`proj-1.0/`); `None`: none.
    pub prefix: Option<String>,
    /// Only these paths (pathspecs at the top of the tree); empty: everything.
    pub paths: Vec<String>,
    /// The file the archive is written to (created, truncated).
    pub destination: PathBuf,
    /// The most bytes the archive may have; the call fails with [`GitError::TooLarge`] when it grows beyond.
    pub max_bytes: u64,
}

/// What [`RepoStorage::archive_to_file`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveWritten {
    /// The commit the revision resolved to.
    pub commit: ObjectId,
    /// The bytes written.
    pub bytes: u64,
}

struct Capped {
    inner: BufWriter<File>,
    left: u64,
    exceeded: Arc<AtomicBool>,
}

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len() as u64;
        if len > self.left {
            self.exceeded.store(true, Ordering::SeqCst);
            return Err(io::Error::other("archive larger than the cap"));
        }
        self.left -= len;
        self.inner.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl RepoStorage {
    /// Writes the archive of `request.revision` of repository `id` to `request.destination`. The bytes are
    /// those of `git archive` (the library and `ferabido archive` run one engine); a partial file is removed
    /// when the call fails.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::PathNotFound`] (a path
    /// of `paths` matches nothing), [`GitError::TooLarge`] (beyond `max_bytes`), [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Cancelled`], [`GitError::Closed`], [`GitError::Library`].
    pub async fn archive_to_file(
        &self,
        id: impl Into<RepoKey>,
        request: ArchiveRequest,
        deadline: impl Into<Deadline>,
    ) -> Result<ArchiveWritten, GitError> {
        let key = id.into();
        let path = self.path(key);
        let destination = request.destination.clone();
        let result = self
            .executor()
            .with_repo(key, path, "archive", deadline, move |repo, cancel| {
                write_archive(repo, cancel, &request)
            })
            .await;
        if result.is_err() {
            let _ = std::fs::remove_file(&destination);
        }
        result
    }
}

fn write_archive(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &ArchiveRequest,
) -> Result<ArchiveWritten, GitError> {
    let revision = rev::resolve(repo, &request.revision)?;
    let format = match request.format {
        ArchiveFormat::Tar => ferabido::ArchiveFormat::Tar,
        ArchiveFormat::TarGz { level } => ferabido::ArchiveFormat::TarGz { level },
        ArchiveFormat::Zip { level } => ferabido::ArchiveFormat::Zip { level },
    };
    let mut options = ferabido::ArchiveOptions::new(format).cancel(cancel.clone());
    if let Some(prefix) = &request.prefix {
        options = options.prefix(prefix);
    }
    if !request.paths.is_empty() {
        options = options.paths(request.paths.iter());
    }
    let file = File::create(&request.destination)?;
    let exceeded = Arc::new(AtomicBool::new(false));
    let mut out = Capped {
        inner: BufWriter::with_capacity(256 * 1024, file),
        left: request.max_bytes,
        exceeded: Arc::clone(&exceeded),
    };
    let commit = revision.commit.0;
    let summary = repo.archive(&commit, &options, &mut out).map_err(|e| {
        if exceeded.load(Ordering::SeqCst) {
            GitError::TooLarge
        } else {
            match e {
                ferabido::Error::PathNotFound { .. } => GitError::PathNotFound,
                other => other.into(),
            }
        }
    })?;
    out.flush()?;
    Ok(ArchiveWritten {
        commit: ObjectId::from_ferabido(commit),
        bytes: summary.bytes,
    })
}
