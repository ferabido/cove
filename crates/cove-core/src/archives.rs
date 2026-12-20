//! Archive downloads (E15.3): `/{owner}/{repo}/archive/{ref}.zip` and `.tar.gz`, and `git archive --remote`.
//! Developer documentation: `docs/dev/archives.md`.
//!
//! [`open_archive`] resolves a revision (a branch, a tag, a commit id) to a commit, and returns the archive
//! of that commit in one format as a stream. The bytes come from the library's archive call through
//! `cove-git` (the engine of `ferabido archive`, so they are the bytes of `git archive`), written to a file of
//! the **archive cache** and streamed from there:
//!
//! - **Cached by commit and format.** The key is the commit, the format, the prefix and the paths; the
//!   file is `cache/archives/<key>.<ext>`. A commit never changes, so an entry is never stale: a second
//!   download is the file. Two requests for the same missing archive wait for one generation.
//! - **Capped.** One archive may have at most [`ArchivePolicy::max_archive_bytes`] (default 512 MiB), the
//!   cache at most [`ArchivePolicy::max_cache_bytes`] (default 1 GiB): after a generation the files that
//!   were not used for the longest time go until the cache fits. The directory is a cache: deleting it is
//!   always safe.
//! - **Bounded work.** Generations run in parallel up to [`ArchivePolicy::parallel`] (default 4), each
//!   within [`GENERATION_TIMEOUT`].
//! - **Access** is reading the code of the repository, as for the files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use cove_git::{ArchiveFormat as GitFormat, ArchiveRequest, GitError};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::actor::Actor;
use crate::attachments::{ByteStream, ObjectReader};
use crate::code::git_error;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::repos::RepoRef;

/// How long one generation may take.
pub const GENERATION_TIMEOUT: Duration = Duration::from_secs(600);

/// The most paths one archive request names.
pub const MAX_PATHS: usize = 64;

/// The formats of an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    /// A gzip-compressed tar: `.tar.gz`.
    TarGz,
    /// A zip file: `.zip`.
    Zip,
    /// An uncompressed tar: `.tar` (`git archive --remote` only).
    Tar,
}

impl ArchiveFormat {
    /// The file extension: `tar.gz`, `zip`, `tar`.
    pub fn extension(self) -> &'static str {
        match self {
            Self::TarGz => "tar.gz",
            Self::Zip => "zip",
            Self::Tar => "tar",
        }
    }

    /// The media type of the download.
    pub fn content_type(self) -> &'static str {
        match self {
            Self::TarGz => "application/gzip",
            Self::Zip => "application/zip",
            Self::Tar => "application/x-tar",
        }
    }

    /// The format of `git archive --format=<name>` (`tar`, `tar.gz`, `tgz`, `zip`).
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "tar.gz" | "tgz" => Some(Self::TarGz),
            "zip" => Some(Self::Zip),
            "tar" => Some(Self::Tar),
            _ => None,
        }
    }

    /// Splits `v1.0.zip` into `("v1.0", Zip)`: the last part of an archive URL. `None` when the name does
    /// not end in `.zip`, `.tar.gz` or `.tar`.
    pub fn split_name(file: &str) -> Option<(&str, Self)> {
        [Self::TarGz, Self::Zip, Self::Tar]
            .into_iter()
            .find_map(|format| {
                file.strip_suffix(&format!(".{}", format.extension()))
                    .filter(|stem| !stem.is_empty())
                    .map(|stem| (stem, format))
            })
    }

    fn git(self, level: u32) -> GitFormat {
        match self {
            Self::TarGz => GitFormat::TarGz { level },
            Self::Zip => GitFormat::Zip { level },
            Self::Tar => GitFormat::Tar,
        }
    }
}

/// The size caps and the place of the archive cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivePolicy {
    /// The cache directory; empty: `cache/archives/` of the data directory.
    pub directory: PathBuf,
    /// The largest archive, in bytes. A larger one is refused with the conflict
    /// [`codes::ARCHIVE_TOO_LARGE`].
    pub max_archive_bytes: u64,
    /// The largest total size of the cache, in bytes.
    pub max_cache_bytes: u64,
    /// How many archives are generated at the same time.
    pub parallel: usize,
    /// The compression level of `.tar.gz` and `.zip` (0 to 9).
    pub level: u32,
}

impl Default for ArchivePolicy {
    fn default() -> Self {
        Self {
            directory: PathBuf::new(),
            max_archive_bytes: 512 * 1024 * 1024,
            max_cache_bytes: 1024 * 1024 * 1024,
            parallel: 4,
            level: 6,
        }
    }
}

/// The state of the archive cache in the context.
pub(crate) struct ArchiveState {
    policy: ArchivePolicy,
    permits: tokio::sync::Semaphore,
    in_flight: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl ArchiveState {
    pub(crate) fn new(policy: ArchivePolicy) -> Self {
        let permits = tokio::sync::Semaphore::new(policy.parallel.max(1));
        Self {
            policy,
            permits,
            in_flight: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn policy(&self) -> &ArchivePolicy {
        &self.policy
    }

    fn lock_for(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(map.entry(key.to_owned()).or_default())
    }

    fn release(&self, key: &str) {
        let mut map = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(key).is_some_and(|lock| Arc::strong_count(lock) <= 2) {
            map.remove(key);
        }
    }
}

/// How the entries of an archive are named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prefix {
    /// `{repository}-{revision}/` as a download from the web does (slashes of the revision become `-`).
    Named,
    /// This prefix (`git archive --prefix`), or none.
    Exactly(Option<String>),
}

/// Input of [`open_archive`].
#[derive(Clone, Debug)]
pub struct GetArchive {
    /// The repository.
    pub repo: RepoRef,
    /// The revision: a branch, a tag, a commit id; `HEAD` is the default branch.
    pub revision: String,
    /// The format.
    pub format: ArchiveFormat,
    /// How the entries are named.
    pub prefix: Prefix,
    /// Only these paths (`git archive <tree-ish> -- <path>...`); empty: everything.
    pub paths: Vec<String>,
}

impl GetArchive {
    /// The archive a download link gives: the whole tree under `{repository}-{revision}/`.
    pub fn download(repo: impl Into<RepoRef>, revision: impl Into<String>, format: ArchiveFormat) -> Self {
        Self {
            repo: repo.into(),
            revision: revision.into(),
            format,
            prefix: Prefix::Named,
            paths: Vec::new(),
        }
    }
}

/// An archive, ready to stream.
pub struct ArchiveDownload {
    /// The commit that was archived (hexadecimal).
    pub commit: String,
    /// The format.
    pub format: ArchiveFormat,
    /// The size in bytes.
    pub size: u64,
    /// Served from the cache (false: generated for this call).
    pub cached: bool,
    /// The suggested file name: `{repository}-{revision}.{ext}`.
    pub file_name: String,
    reader: ObjectReader,
}

impl ArchiveDownload {
    /// The content as a stream of chunks.
    pub fn into_stream(self) -> ByteStream {
        ByteStream::new(self.reader)
    }

    /// The content as a reader.
    pub fn into_reader(self) -> ObjectReader {
        self.reader
    }
}

impl std::fmt::Debug for ArchiveDownload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveDownload")
            .field("commit", &self.commit)
            .field("format", &self.format)
            .field("size", &self.size)
            .field("cached", &self.cached)
            .finish_non_exhaustive()
    }
}

/// The path of the archive of `revision` of `full_name` (`owner/repo`) on the instance, for links:
/// `/{owner}/{repo}/archive/{revision}.zip`.
pub fn archive_path(full_name: &str, revision: &str, format: ArchiveFormat) -> String {
    format!("/{full_name}/archive/{revision}.{}", format.extension())
}

fn safe_part(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn io_error(error: std::io::Error) -> Error {
    tracing::error!(%error, "an archive cache operation failed");
    Error::Internal
}

/// Opens the archive of a revision. The actor needs read access to the code of the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the repository; `Invalid` on
/// `revision` (`unknown`, `invalid`, `ambiguous`) and `paths` (`unknown` for a path that matches nothing,
/// `invalid`, `too_long`); `Conflict` [`codes::ARCHIVE_TOO_LARGE`]; `DeadlineExceeded`.
pub async fn open_archive(ctx: &Ctx, actor: &Actor, input: GetArchive) -> Result<ArchiveDownload, Error> {
    let granted = crate::code::authorize(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let revision = crate::code::revision_of(Some(&input.revision))?;
    let revision = if revision == "HEAD" {
        granted.row().default_branch.clone()
    } else {
        revision
    };
    if input.paths.len() > MAX_PATHS {
        return Err(Error::invalid("paths", codes::TOO_LONG));
    }
    if input
        .paths
        .iter()
        .any(|p| p.is_empty() || p.len() > 1024 || p.contains('\0'))
    {
        return Err(Error::invalid("paths", codes::INVALID));
    }
    let resolved = ctx
        .repos()
        .resolve_revision(repo.get(), &revision, library_deadline(crate::code::GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(repo, "resolve an archive revision", e))?;
    let commit = resolved.commit.to_hex();
    let repo_name = granted.row().name.clone();
    let prefix = match &input.prefix {
        Prefix::Named => Some(format!("{}-{}/", safe_part(&repo_name), safe_part(&revision))),
        Prefix::Exactly(prefix) => prefix.clone().filter(|p| !p.is_empty()),
    };
    let level = ctx.files().archives().policy().level;
    let mut hasher = Sha256::new();
    for part in [
        commit.as_str(),
        input.format.extension(),
        prefix.as_deref().unwrap_or(""),
        &level.to_string(),
        if ctx.files().lfs().policy.archive_include {
            "lfs"
        } else {
            ""
        },
    ] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    for path in &input.paths {
        hasher.update(path.as_bytes());
        hasher.update([0]);
    }
    let key: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let state = ctx.files().archives();
    let file = state
        .policy()
        .directory
        .join(format!("{key}.{}", input.format.extension()));
    let file_name = format!(
        "{}-{}.{}",
        safe_part(&repo_name),
        safe_part(&revision),
        input.format.extension()
    );

    let mut cached = true;
    if !touch(&file).await {
        let lock = state.lock_for(&key);
        let _one = lock.lock().await;
        if !touch(&file).await {
            cached = false;
            let permit = state.permits.acquire().await.map_err(|_| Error::Internal)?;
            let result = generate(ctx, repo, &revision, &input, prefix, &file).await;
            drop(permit);
            if let Err(error) = result {
                drop(_one);
                state.release(&key);
                return Err(error);
            }
            evict(&state.policy().directory, state.policy().max_cache_bytes, &file).await;
        }
        drop(_one);
        state.release(&key);
    }
    let handle = tokio::fs::File::open(&file).await.map_err(io_error)?;
    let size = handle.metadata().await.map_err(io_error)?.len();
    Ok(ArchiveDownload {
        commit,
        format: input.format,
        size,
        cached,
        file_name,
        reader: Box::new(handle),
    })
}

/// Marks a cache file as used now; false when there is none.
async fn touch(path: &Path) -> bool {
    match tokio::fs::OpenOptions::new().append(true).open(path).await {
        Ok(file) => {
            let _ = file.set_modified(SystemTime::now()).await;
            true
        }
        Err(_) => false,
    }
}

async fn generate(
    ctx: &Ctx,
    repo: crate::RepoId,
    revision: &str,
    input: &GetArchive,
    prefix: Option<String>,
    file: &Path,
) -> Result<(), Error> {
    let policy = ctx.files().archives().policy();
    if let Some(dir) = file.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
    }
    let part = file.with_extension(format!("{}.part", input.format.extension()));
    let written = ctx
        .repos()
        .archive_to_file(
            repo.get(),
            ArchiveRequest {
                revision: revision.to_owned(),
                format: input.format.git(policy.level),
                prefix,
                paths: input.paths.clone(),
                destination: part.clone(),
                max_bytes: policy.max_archive_bytes,
            },
            library_deadline(GENERATION_TIMEOUT),
        )
        .await;
    match written {
        Ok(_) => {
            // The content of LFS files in place of their pointers (E19.5), for the tar formats.
            if matches!(input.format, ArchiveFormat::Tar | ArchiveFormat::TarGz) {
                crate::lfs::include_in_tar(
                    ctx,
                    repo,
                    &part,
                    matches!(input.format, ArchiveFormat::TarGz),
                    policy.level,
                )
                .await?;
            }
            tokio::fs::rename(&part, file).await.map_err(io_error)
        }
        Err(GitError::TooLarge) => Err(Error::conflict(codes::ARCHIVE_TOO_LARGE)),
        Err(GitError::PathNotFound) => Err(Error::invalid("paths", codes::UNKNOWN)),
        Err(error) => {
            let _ = tokio::fs::remove_file(&part).await;
            Err(git_error(repo, "write an archive", error))
        }
    }
}

/// Removes the least recently used files until the cache fits `max` bytes. `keep` stays. A failure is
/// logged: the cache then stays larger for a while.
async fn evict(dir: &Path, max: u64, keep: &Path) {
    let result: std::io::Result<()> = async {
        let mut entries = Vec::new();
        let mut total = 0_u64;
        let mut read = tokio::fs::read_dir(dir).await?;
        while let Some(entry) = read.next_entry().await? {
            let meta = entry.metadata().await?;
            if !meta.is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "part") {
                // A generation in progress (or abandoned a long while ago).
                if meta.modified()?.elapsed().unwrap_or_default() > Duration::from_secs(24 * 3600) {
                    let _ = tokio::fs::remove_file(&path).await;
                }
                continue;
            }
            total += meta.len();
            entries.push((meta.modified()?, meta.len(), path));
        }
        if total <= max {
            return Ok(());
        }
        entries.sort();
        for (_, size, path) in entries {
            if total <= max {
                break;
            }
            if path == keep {
                continue;
            }
            if tokio::fs::remove_file(&path).await.is_ok() {
                total = total.saturating_sub(size);
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "cannot trim the archive cache");
    }
}

/// Reads the `argument` lines of a `git archive --remote` request (what the client sends to
/// `git-upload-archive`): `--format=<tar|zip|tar.gz|tgz>`, `--prefix=<p>`, `-0`..`-9` (ignored: the server
/// decides the compression), then the tree-ish and optional paths. Everything else is refused with the
/// text to show the client. `repo` is the repository.
pub fn parse_remote_arguments(repo: RepoRef, arguments: &[String]) -> Result<GetArchive, String> {
    let mut format = ArchiveFormat::Tar;
    let mut prefix = None;
    let mut rest = Vec::new();
    let mut options = true;
    for argument in arguments {
        if options && argument == "--" {
            options = false;
        } else if options && argument.starts_with('-') && argument.len() > 1 {
            if let Some(name) = argument.strip_prefix("--format=") {
                format =
                    ArchiveFormat::parse(name).ok_or_else(|| format!("Unknown archive format '{name}'"))?;
            } else if let Some(value) = argument.strip_prefix("--prefix=") {
                if value.len() > 1024 || value.contains('\0') || value.contains("..") {
                    return Err("Invalid prefix".to_owned());
                }
                prefix = Some(value.to_owned());
            } else if argument.len() == 2 && argument.as_bytes()[1].is_ascii_digit() {
                // Compression level: the instance decides.
            } else {
                return Err(format!("Unsupported option '{argument}'"));
            }
        } else {
            rest.push(argument.clone());
        }
    }
    let mut rest = rest.into_iter();
    let revision = rest.next().ok_or_else(|| "No tree-ish given".to_owned())?;
    Ok(GetArchive {
        repo,
        revision,
        format,
        prefix: Prefix::Exactly(prefix),
        paths: rest.collect(),
    })
}
