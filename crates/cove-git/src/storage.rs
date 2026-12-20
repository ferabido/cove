//! Where the forge keeps its repositories, and the typed operations of the forge on them (E05.1,
//! docs/dev/git.md "Repository storage").
//!
//! [`RepoStorage`] knows the two directories of the data directory that hold repositories: `repos/`
//! (live repositories, by id, see [`repo_path`]) and `trash/` (deleted ones until a job empties it).
//! Every operation takes a repository id, never a path: no user input reaches the file system. The
//! operations run through the [`GitExecutor`] (bounded blocking pool, deadline, cancellation) and take
//! and return types of this crate only; callers never see an `ferabido` type.
//!
//! A trash entry is named `<unix milliseconds of the deletion>-<id>.git`, so [`RepoStorage::purge_trash`]
//! needs nothing but the directory to know what may go.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::executor::{Deadline, GitExecutor};
use crate::{GitError, RepoKey, repo_path};

/// The hash algorithm of a repository's object names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ObjectFormat {
    /// SHA-1, 40 hex digits (git's default).
    #[default]
    Sha1,
    /// SHA-256, 64 hex digits.
    Sha256,
}

impl ObjectFormat {
    fn to_ferabido(self) -> ferabido::HashKind {
        match self {
            ObjectFormat::Sha1 => ferabido::HashKind::Sha1,
            ObjectFormat::Sha256 => ferabido::HashKind::Sha256,
        }
    }

    pub(crate) fn from_ferabido(kind: ferabido::HashKind) -> ObjectFormat {
        match kind {
            ferabido::HashKind::Sha256 => ObjectFormat::Sha256,
            _ => ObjectFormat::Sha1,
        }
    }
}

/// How [`RepoStorage::init`] creates a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitRepository {
    /// The hash algorithm of object names.
    pub object_format: ObjectFormat,
    /// The branch `HEAD` points at (short name, `main`). The caller validates it; the library refuses
    /// an invalid name too.
    pub default_branch: String,
}

/// What [`RepoStorage::facts`] reads from a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepoFacts {
    /// No references yet (nothing was pushed).
    pub empty: bool,
    /// The branch `HEAD` points at (short name); `None` when `HEAD` is detached.
    pub head_branch: Option<String>,
    /// `HEAD` points at a branch that does not exist (yet): an empty repository, or one whose default
    /// branch was deleted.
    pub head_unborn: bool,
    /// Bytes of the object storage: loose objects by their disk space plus packs and their indexes
    /// (`git count-objects -v`).
    pub size_bytes: u64,
    /// The hash algorithm of object names.
    pub object_format: ObjectFormat,
}

/// What [`RepoStorage::read_default_branch_files`] reads from the tip of the default branch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadFiles {
    /// Paths of single files (`.github/ISSUE_TEMPLATE.md`); a missing one is skipped.
    pub files: Vec<String>,
    /// Paths of directories whose direct file entries are read (`.github/ISSUE_TEMPLATE`), in name order; a
    /// missing one is skipped, subdirectories are not entered.
    pub dirs: Vec<String>,
    /// Files larger than this many bytes are skipped.
    pub max_file_bytes: u64,
    /// At most this many entries of one directory are read.
    pub max_dir_entries: usize,
}

/// A file read from a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    /// The path from the root of the repository, `/`-separated.
    pub path: String,
    /// The content.
    pub data: Vec<u8>,
}

/// The answer of [`RepoStorage::read_default_branch_files`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DefaultBranchFiles {
    /// The short name of the default branch; `None` when `HEAD` is detached.
    pub branch: Option<String>,
    /// The files: the single ones in the order asked, then those of each directory in name order. Empty
    /// for a repository without commits.
    pub files: Vec<TreeFile>,
}

/// A repository directory in the trash, from [`RepoStorage::trash`]; give it to
/// [`RepoStorage::restore`] to undo the move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    path: PathBuf,
}

impl TrashEntry {
    /// The name of the entry in the trash directory (`<unix ms>-<id>.git`), for logs.
    #[must_use]
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// What [`RepoStorage::purge_trash`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct PurgeReport {
    /// Entries removed: deleted before the cut-off.
    pub removed: u64,
    /// Entries kept: deleted at or after the cut-off, or not named by the server (left alone).
    pub kept: u64,
    /// Entries that should have gone but could not be removed (logged; the next run tries again).
    pub failed: u64,
}

/// The repository directories of an instance and the typed operations on them. Cheap to clone; clones
/// share the executor.
#[derive(Clone)]
pub struct RepoStorage {
    git: GitExecutor,
    repos_dir: PathBuf,
    trash_dir: PathBuf,
    /// Signs the commits this storage creates (E20.6); see [`RepoStorage::with_signer`].
    pub(crate) signer: Option<crate::signature::SignFn>,
}

impl fmt::Debug for RepoStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepoStorage")
            .field("repos_dir", &self.repos_dir)
            .field("trash_dir", &self.trash_dir)
            .field("git", &self.git)
            .finish()
    }
}

impl RepoStorage {
    /// Repositories below `repos_dir` (`<data>/repos`) and `trash_dir` (`<data>/trash`), operated through
    /// `git`. The directories are created when they are first needed.
    #[must_use]
    pub fn new(
        git: GitExecutor,
        repos_dir: impl Into<PathBuf>,
        trash_dir: impl Into<PathBuf>,
    ) -> RepoStorage {
        RepoStorage {
            git,
            repos_dir: repos_dir.into(),
            trash_dir: trash_dir.into(),
            signer: None,
        }
    }

    /// The executor the operations run on (for its counters and for closing it at shutdown).
    #[must_use]
    pub fn executor(&self) -> &GitExecutor {
        &self.git
    }

    /// The directory of live repositories.
    #[must_use]
    pub fn repos_dir(&self) -> &Path {
        &self.repos_dir
    }

    /// The trash directory.
    #[must_use]
    pub fn trash_dir(&self) -> &Path {
        &self.trash_dir
    }

    /// Whether a directory exists at the place of repository `id` (for checks and tests).
    #[must_use]
    pub fn exists(&self, id: impl Into<RepoKey>) -> bool {
        self.path(id.into()).symlink_metadata().is_ok()
    }

    pub(crate) fn path(&self, key: RepoKey) -> PathBuf {
        repo_path(&self.repos_dir, key)
    }

    /// Serves a fetch (`git-upload-pack`) of repository `id` on the serving lane: the advertisement of
    /// `GET info/refs` or one round of `POST git-upload-pack` (see [`crate::serve`]). Returns when the
    /// first bytes of the answer exist, with the rest as a stream; dropping the response cancels the work.
    ///
    /// # Errors
    /// [`GitError::NotFound`] (no repository), [`GitError::Busy`], [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`], [`GitError::Library`] for a request the library refuses.
    pub async fn upload_pack(
        &self,
        id: impl Into<RepoKey>,
        request: crate::serve::UploadRequest,
        deadline: impl Into<Deadline>,
    ) -> Result<crate::serve::UploadResponse, GitError> {
        let key = id.into();
        let path = self.path(key);
        let cache = Arc::clone(self.git.cache_arc());
        let crate::serve::UploadRequest {
            git_protocol,
            kind,
            body,
            gzip,
        } = request;
        let protocol = ferabido::serve::Protocol::from_git_protocol(git_protocol.as_deref());
        self.git
            .lane()
            .serve(
                "upload_pack",
                Some(key),
                deadline.into(),
                body,
                gzip,
                move |input, output, cancel| {
                    let repo = cache.get(key, &path)?;
                    let mut options = ferabido::serve::UploadPackOptions::default();
                    options.protocol = protocol;
                    // Over SSH the library's defaults are right: stateful, advertisement included.
                    options.stateless_rpc = kind != crate::serve::UploadKind::Stateful;
                    if kind == crate::serve::UploadKind::Advertise {
                        options.advertise_refs = true;
                        if protocol != ferabido::serve::Protocol::V2 {
                            output.write_all(crate::serve::SERVICE_HEADER)?;
                        }
                    }
                    ferabido::serve::upload_pack(&repo, &options, input, output, cancel)?;
                    Ok(())
                },
            )
            .await
    }

    /// Serves a push (`git-receive-pack`) to repository `id` on the serving lane, like
    /// [`upload_pack`](Self::upload_pack): the advertisement of `GET info/refs?service=git-receive-pack` or
    /// one `POST git-receive-pack`. The pack goes to a quarantine first; `hooks` decide before anything is
    /// stored permanently and are told afterwards. A push the hooks or the library refuse is answered in
    /// the protocol's own report, not as an error of this call. The size limit is the executor's
    /// ([`ExecutorOptions::max_push_bytes`](crate::ExecutorOptions::max_push_bytes)).
    ///
    /// # Errors
    /// As [`upload_pack`](Self::upload_pack).
    pub async fn receive_pack(
        &self,
        id: impl Into<RepoKey>,
        request: crate::serve::UploadRequest,
        hooks: Arc<dyn crate::receive::PushHooks>,
        deadline: impl Into<Deadline>,
    ) -> Result<crate::serve::UploadResponse, GitError> {
        let key = id.into();
        let path = self.path(key);
        let cache = Arc::clone(self.git.cache_arc());
        let crate::serve::UploadRequest {
            git_protocol,
            kind,
            body,
            gzip,
        } = request;
        let protocol = ferabido::serve::Protocol::from_git_protocol(git_protocol.as_deref());
        // A little more than the pack may carry (the commands, the push options): the library's own limit
        // answers first, with a message the client can read.
        let max_body = match self.git.max_push_bytes() {
            0 => u64::MAX,
            n => n.saturating_add(crate::serve::PUSH_BODY_SLACK),
        };
        self.git
            .lane()
            .serve_limited(
                "receive_pack",
                Some(key),
                deadline.into(),
                body,
                gzip,
                max_body,
                move |input, output, cancel| {
                    let repo = cache.get(key, &path)?;
                    let mut options = ferabido::serve::ReceivePackOptions::default();
                    options.protocol = protocol;
                    // Over SSH the library's defaults are right: stateful, advertisement included.
                    options.stateless_rpc = kind != crate::serve::UploadKind::Stateful;
                    if kind == crate::serve::UploadKind::Advertise {
                        options.advertise_refs = true;
                        output.write_all(crate::serve::RECEIVE_SERVICE_HEADER)?;
                    }
                    let adapter = crate::receive::Adapter {
                        hooks,
                        repo: Arc::clone(&repo),
                    };
                    ferabido::serve::receive_pack(&repo, &options, &adapter, input, output, cancel)?;
                    Ok(())
                },
            )
            .await
    }

    /// Creates the bare repository of `id` with `options`: isolated from the machine's git
    /// configuration, no template, `HEAD` on the default branch, references as files.
    ///
    /// Something already at the repository's place is a leftover of a creation that never committed
    /// (ids of committed repositories are never reused): it is moved to the trash first, so the new
    /// repository never adopts old content.
    ///
    /// # Errors
    /// [`GitError::Init`] when the repository cannot be created, [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn init(
        &self,
        id: impl Into<RepoKey>,
        options: InitRepository,
        deadline: impl Into<Deadline>,
    ) -> Result<(), GitError> {
        let key = id.into();
        let path = self.path(key);
        let trash_dir = self.trash_dir.clone();
        // A handle of an earlier repository at this place must not answer for the new one.
        self.git.evict(key);
        self.git
            .run("init", deadline, move |_cancel| {
                if path.symlink_metadata().is_ok() {
                    let entry = move_to_trash(&path, &trash_dir, key, SystemTime::now())?;
                    tracing::warn!(
                        repo = key.0,
                        trash = %entry.name(),
                        "moved a leftover directory to the trash"
                    );
                }
                let init = ferabido::InitOptions::new()
                    .bare(true)
                    .initial_branch(&options.default_branch)
                    .object_format(options.object_format.to_ferabido())
                    .ref_format(ferabido::RefFormat::Files)
                    .open_options(ferabido::OpenOptions::isolated());
                ferabido::Repository::init(&path, init).map_err(|e| GitError::Init(e.to_string()))?;
                Ok(())
            })
            .await
    }

    /// [`init`](Self::init), but only when nothing is at the place of repository `id` yet; an existing
    /// repository is left as it is. Returns whether it was created. For repositories that appear on first
    /// use (the wiki, E17.1), where a leftover must never be trashed because it may hold pages.
    ///
    /// # Errors
    /// As [`init`](Self::init).
    pub async fn init_if_missing(
        &self,
        id: impl Into<RepoKey>,
        options: InitRepository,
        deadline: impl Into<Deadline>,
    ) -> Result<bool, GitError> {
        let key = id.into();
        if self.exists(key) {
            return Ok(false);
        }
        self.init(key, options, deadline).await?;
        Ok(true)
    }

    /// Reads the facts of repository `id`: emptiness, the branch of `HEAD`, the size of the object
    /// storage and the object format.
    ///
    /// # Errors
    /// [`GitError::NotFound`] when there is no repository, [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`], [`GitError::Library`].
    pub async fn facts(
        &self,
        id: impl Into<RepoKey>,
        deadline: impl Into<Deadline>,
    ) -> Result<RepoFacts, GitError> {
        let key = id.into();
        self.git
            .with_repo(key, self.path(key), "facts", deadline, |repo, _cancel| {
                let head = repo.head()?;
                let head_branch = head.shorthand().map(|name| name.to_string());
                let head_unborn = matches!(head, ferabido::Head::Branch { id: None, .. });
                let empty = repo.references("refs/")?.next().is_none();
                let counts = repo.count_objects()?;
                Ok(RepoFacts {
                    empty,
                    head_branch,
                    head_unborn,
                    size_bytes: counts.loose_size.saturating_add(counts.pack_size),
                    object_format: ObjectFormat::from_ferabido(repo.object_format()),
                })
            })
            .await
    }

    /// Reads files from the tip of the default branch (`HEAD`) of repository `id`: the single files and the
    /// direct file entries of the directories named in `what`, without a work tree. For things the forge
    /// reads from the repository itself, such as the issue templates (E10.14). A repository without commits
    /// answers no files; links, submodules and files over the limit are skipped.
    ///
    /// # Errors
    /// [`GitError::NotFound`] when there is no repository, [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`], [`GitError::Library`].
    pub async fn read_default_branch_files(
        &self,
        id: impl Into<RepoKey>,
        what: ReadFiles,
        deadline: impl Into<Deadline>,
    ) -> Result<DefaultBranchFiles, GitError> {
        let key = id.into();
        self.git
            .with_repo(
                key,
                self.path(key),
                "read_files",
                deadline,
                move |repo, cancel| {
                    let head = repo.head()?;
                    let branch = head.shorthand().map(|name| name.to_string());
                    let tip = match repo.rev_parse("HEAD") {
                        Ok(id) => id,
                        Err(ferabido::Error::RevisionNotFound { .. }) => {
                            return Ok(DefaultBranchFiles {
                                branch,
                                files: Vec::new(),
                            });
                        }
                        Err(e) => return Err(e.into()),
                    };
                    let root = repo.find_tree(&repo.find_commit(&tip)?.tree)?;
                    let mut files = Vec::new();
                    for path in &what.files {
                        if cancel.is_cancelled() {
                            return Err(GitError::Cancelled);
                        }
                        if let Some(entry) = walk(repo, &root, path)?
                            && entry.mode.is_file()
                            && let Some(data) = read_blob(repo, &entry.id, what.max_file_bytes)?
                        {
                            files.push(TreeFile {
                                path: path.clone(),
                                data,
                            });
                        }
                    }
                    for dir in &what.dirs {
                        if cancel.is_cancelled() {
                            return Err(GitError::Cancelled);
                        }
                        let Some(entry) = walk(repo, &root, dir)? else {
                            continue;
                        };
                        if !entry.mode.is_tree() {
                            continue;
                        }
                        let tree = repo.find_tree(&entry.id)?;
                        let mut names: Vec<(String, ferabido::ObjectId)> = tree
                            .iter()
                            .filter(|e| e.mode.is_file())
                            .map(|e| {
                                (
                                    String::from_utf8_lossy(AsRef::<[u8]>::as_ref(e.name)).into_owned(),
                                    e.id,
                                )
                            })
                            .collect();
                        names.sort();
                        for (name, blob) in names.into_iter().take(what.max_dir_entries) {
                            if cancel.is_cancelled() {
                                return Err(GitError::Cancelled);
                            }
                            if let Some(data) = read_blob(repo, &blob, what.max_file_bytes)? {
                                files.push(TreeFile {
                                    path: format!("{dir}/{name}"),
                                    data,
                                });
                            }
                        }
                    }
                    Ok(DefaultBranchFiles { branch, files })
                },
            )
            .await
    }

    /// Points `HEAD` of repository `id` at branch `branch` (short name). In a repository without
    /// references any name is accepted (the branch is born with the first push); otherwise the branch
    /// must exist.
    ///
    /// # Errors
    /// [`GitError::NoSuchBranch`] when the repository has references but not this branch,
    /// [`GitError::Reference`] for a name the library refuses, [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn set_default_branch(
        &self,
        id: impl Into<RepoKey>,
        branch: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<(), GitError> {
        let key = id.into();
        let name = format!("refs/heads/{branch}");
        self.git
            .with_repo(
                key,
                self.path(key),
                "set_default_branch",
                deadline,
                move |repo, _cancel| {
                    let reference = |e: ferabido::Error| GitError::Reference(e.to_string());
                    let has_references = repo.references("refs/")?.next().is_some();
                    if has_references && repo.find_reference(&name).map_err(reference)?.is_none() {
                        return Err(GitError::NoSuchBranch);
                    }
                    repo.transaction()
                        .symbolic("HEAD", &name)
                        .message("default branch")
                        .commit()
                        .map_err(reference)
                },
            )
            .await
    }

    /// Moves the directory of repository `id` to the trash as deleted at `deleted_at`, after
    /// forgetting its cached handle. `Ok(None)` when there is no directory.
    ///
    /// # Errors
    /// [`GitError::Library`] when the directory cannot be moved, [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn trash(
        &self,
        id: impl Into<RepoKey>,
        deleted_at: SystemTime,
        deadline: impl Into<Deadline>,
    ) -> Result<Option<TrashEntry>, GitError> {
        let key = id.into();
        let path = self.path(key);
        let trash_dir = self.trash_dir.clone();
        self.git.evict(key);
        self.git
            .run("trash", deadline, move |_cancel| {
                if path.symlink_metadata().is_err() {
                    return Ok(None);
                }
                move_to_trash(&path, &trash_dir, key, deleted_at).map(Some)
            })
            .await
    }

    /// Moves a trash entry back to the place of repository `id` (undoes [`RepoStorage::trash`] when the
    /// deletion did not commit).
    ///
    /// # Errors
    /// [`GitError::Library`] when the entry cannot be moved (for example because something is at the
    /// repository's place again), [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn restore(
        &self,
        id: impl Into<RepoKey>,
        entry: TrashEntry,
        deadline: impl Into<Deadline>,
    ) -> Result<(), GitError> {
        let key = id.into();
        let path = self.path(key);
        self.git.evict(key);
        self.git
            .run("restore", deadline, move |_cancel| {
                if path.symlink_metadata().is_ok() {
                    return Err(GitError::Library(format!(
                        "cannot restore {}: the repository's place is taken",
                        entry.path.display()
                    )));
                }
                std::fs::rename(&entry.path, &path)
                    .map_err(|e| GitError::Library(format!("cannot restore {}: {e}", entry.path.display())))
            })
            .await
    }

    /// Removes the trash entries deleted before `older_than`. Entries the server did not name are left
    /// alone; an entry that cannot be removed is logged and counted as failed. Stops at the deadline
    /// between entries (what is removed stays removed; the next run continues).
    ///
    /// # Errors
    /// [`GitError::Library`] when the trash directory cannot be read, [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn purge_trash(
        &self,
        older_than: SystemTime,
        deadline: impl Into<Deadline>,
    ) -> Result<PurgeReport, GitError> {
        let trash_dir = self.trash_dir.clone();
        let cutoff = unix_millis(older_than);
        self.git
            .run("purge_trash", deadline, move |cancel| {
                let mut report = PurgeReport::default();
                let entries = match std::fs::read_dir(&trash_dir) {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(report),
                    Err(e) => {
                        return Err(GitError::Library(format!(
                            "cannot read {}: {e}",
                            trash_dir.display()
                        )));
                    }
                };
                for entry in entries {
                    if cancel.is_cancelled() {
                        return Err(GitError::Cancelled);
                    }
                    let entry = entry.map_err(|e| GitError::Library(e.to_string()))?;
                    let name = entry.file_name();
                    let Some(deleted) = name.to_str().and_then(parse_entry_millis) else {
                        tracing::warn!(entry = ?name, "unknown entry in the trash directory, left alone");
                        report.kept += 1;
                        continue;
                    };
                    if deleted >= cutoff {
                        report.kept += 1;
                        continue;
                    }
                    let path = entry.path();
                    let removed = if path.is_dir() {
                        std::fs::remove_dir_all(&path)
                    } else {
                        std::fs::remove_file(&path)
                    };
                    match removed {
                        Ok(()) => report.removed += 1,
                        Err(e) => {
                            tracing::warn!(entry = ?name, error = %e, "cannot remove a trash entry");
                            report.failed += 1;
                        }
                    }
                }
                Ok(report)
            })
            .await
    }
}

/// Milliseconds since the unix epoch (0 before it).
fn unix_millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The deletion time of a trash entry named `<unix ms>-<id>.git` (or `<unix ms>-<id>-<n>.git`).
fn parse_entry_millis(name: &str) -> Option<i64> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let (millis, rest) = name.split_once('-')?;
    let rest = rest.strip_suffix(".git")?;
    let rest = rest.strip_suffix(".wiki").unwrap_or(rest);
    let (id, counter) = rest.split_once('-').unwrap_or((rest, "0"));
    if !(digits(millis) && digits(id) && digits(counter)) {
        return None;
    }
    millis.parse().ok()
}

/// Renames `path` to `<trash_dir>/<unix ms>-<id>.git`, with a counter when the name is taken.
pub(crate) fn move_to_trash(
    path: &Path,
    trash_dir: &Path,
    key: RepoKey,
    at: SystemTime,
) -> Result<TrashEntry, GitError> {
    let fail = |what: &str, e: std::io::Error| GitError::Library(format!("cannot {what}: {e}"));
    std::fs::create_dir_all(trash_dir).map_err(|e| fail("create the trash directory", e))?;
    let stamp = unix_millis(at);
    for n in 0u32..1000 {
        let kind = if key.is_wiki() { ".wiki" } else { "" };
        let id = key.0.abs();
        let name = if n == 0 {
            format!("{stamp}-{id}{kind}.git")
        } else {
            format!("{stamp}-{id}-{n}{kind}.git")
        };
        let target = trash_dir.join(name);
        if target.symlink_metadata().is_ok() {
            continue;
        }
        std::fs::rename(path, &target).map_err(|e| fail("move a repository to the trash", e))?;
        return Ok(TrashEntry { path: target });
    }
    Err(GitError::Library(format!(
        "cannot move a repository to the trash: too many entries for {stamp}-{}",
        key.0
    )))
}

/// The entry at `path` (`/`-separated, no empty parts) below `root`.
fn walk(
    repo: &ferabido::Repository,
    root: &ferabido::Tree,
    path: &str,
) -> Result<Option<OwnedEntry>, GitError> {
    let mut parts = path.split('/').peekable();
    let mut tree = root.clone();
    while let Some(part) = parts.next() {
        let Some(entry) = tree.get(part) else {
            return Ok(None);
        };
        let found = OwnedEntry {
            mode: entry.mode,
            id: entry.id,
        };
        if parts.peek().is_none() {
            return Ok(Some(found));
        }
        if !found.mode.is_tree() {
            return Ok(None);
        }
        tree = repo.find_tree(&found.id)?;
    }
    Ok(None)
}

struct OwnedEntry {
    mode: ferabido::EntryMode,
    id: ferabido::ObjectId,
}

/// The content of a blob, or `None` when it is larger than `max` bytes.
fn read_blob(
    repo: &ferabido::Repository,
    id: &ferabido::ObjectId,
    max: u64,
) -> Result<Option<Vec<u8>>, GitError> {
    let mut reader = repo.blob_reader(id)?;
    if reader.size() > max {
        return Ok(None);
    }
    let mut data = Vec::with_capacity(usize::try_from(reader.size()).unwrap_or(0));
    std::io::Read::read_to_end(&mut reader, &mut data)?;
    Ok(Some(data))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn trash_entry_names_parse() {
        assert_eq!(
            parse_entry_millis("1797163200000-42.git"),
            Some(1_797_163_200_000)
        );
        assert_eq!(
            parse_entry_millis("1797163200000-42-3.git"),
            Some(1_797_163_200_000)
        );
        assert_eq!(
            parse_entry_millis("1797163200000-42.wiki.git"),
            Some(1_797_163_200_000)
        );
        assert_eq!(
            parse_entry_millis("1797163200000-42-1.wiki.git"),
            Some(1_797_163_200_000)
        );
        for bad in [
            "",
            "x-1.git",
            "1-.git",
            "1-x.git",
            "1-4-x.git",
            "1797163200000-42",
            "notes.txt",
            "-1.git",
        ] {
            assert_eq!(parse_entry_millis(bad), None, "{bad}");
        }
    }

    #[test]
    fn times_before_the_epoch_are_zero() {
        assert_eq!(unix_millis(UNIX_EPOCH), 0);
        assert_eq!(unix_millis(UNIX_EPOCH + Duration::from_millis(1500)), 1500);
        assert_eq!(unix_millis(UNIX_EPOCH - Duration::from_secs(1)), 0);
    }
}
