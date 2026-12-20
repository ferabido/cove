//! Git operations of the forge through the ferabido library. The only crate that depends on ferabido (E01.5).
//!
//! ferabido is synchronous; the forge is async. [`GitExecutor`] bridges the two (E06.1, docs/dev/git.md):
//! every library call runs on tokio's blocking pool behind a semaphore, with a [`Deadline`] that
//! cancels the call through an [`ferabido::Cancel`] token, and repository handles come from a [`RepoCache`]
//! keyed by repository id. [`repo_path`] is the one place that knows where a repository lives on disk.
//!
//! Handles are opened through [`ferabido::OpenOptions::isolated`]: they read neither the process environment
//! nor the machine's git configuration.
//!
//! The forge reaches repositories only through typed operations: [`RepoStorage`] (create, facts, default
//! branch, trash and purge, by repository id). They are built on the executor's `with_repo` and `run`,
//! which take closures over `ferabido` types and are therefore private to this crate: no caller outside it
//! can run a library call of its own. [`GitRepo`] is a synchronous handle API with types of this crate,
//! for code without a runtime (start-up, tests). A new operation is a typed function here.

mod archive;
mod cache;
pub mod code;
mod executor;
mod fork;
#[cfg(test)]
mod fork_tests;
mod last_commit;
mod maintenance;
mod mirror;
pub mod pulls;
pub mod receive;
pub mod serve;
pub mod signature;
mod storage;
#[cfg(feature = "test-support")]
mod testing;
#[cfg(test)]
mod tests;
pub mod write;

use std::path::{Path, PathBuf};

pub use archive::{ArchiveFormat, ArchiveRequest, ArchiveWritten};
pub use cache::{CacheStats, RepoCache};
pub use executor::{DEFAULT_MAX_PUSH_BYTES, Deadline, ExecutorOptions, ExecutorStats, GitExecutor};
pub use fork::FastForward;
pub use last_commit::{DirTrees, LastCommitEntry, LastCommits};
pub use maintenance::{
    AutoPackLimits, AutoPackReport, DiskRepository, IntegrityReport, MaintenanceReport, MaintenanceTask,
};
pub use mirror::{
    AdoptMode, ImportResult, ProgressSink, PullResult, PushResult, Remote, RemoteAuth, SshAccess, SshDialer,
    SshKeyPair, SshRequest, SshStreams, TransferProgress, is_ssh_url,
};
pub use storage::{
    DefaultBranchFiles, InitRepository, ObjectFormat, PurgeReport, ReadFiles, RepoFacts, RepoStorage,
    TrashEntry, TreeFile,
};
#[cfg(feature = "test-support")]
pub use testing::CancelProbe;

/// Errors of the git layer. The ferabido error is kept as text so its type does not leak to callers.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// The repository could not be created.
    #[error("cannot create repository: {0}")]
    Init(String),
    /// The repository could not be opened.
    #[error("cannot open repository: {0}")]
    Open(String),
    /// An object could not be written.
    #[error("cannot write object: {0}")]
    Write(String),
    /// References could not be read or updated.
    #[error("reference operation failed: {0}")]
    Reference(String),
    /// There is no repository at the path of the call: the directory is missing or holds no repository.
    #[error("repository not found")]
    NotFound,
    /// The deadline of the call passed, while it waited for a permit or while it ran. A running library
    /// call was cancelled through its [`ferabido::Cancel`] token.
    #[error("deadline exceeded")]
    DeadlineExceeded,
    /// The library call stopped because its [`ferabido::Cancel`] token was cancelled for another reason than
    /// the deadline.
    #[error("cancelled")]
    Cancelled,
    /// Too many fetches were generating packs and none finished in time: try again later.
    #[error("the server is busy")]
    Busy,
    /// The executor is closed ([`GitExecutor::close`]) or the runtime is shutting down.
    #[error("git executor closed")]
    Closed,
    /// The repository has references but not the branch an operation needs (setting the default
    /// branch).
    #[error("no such branch")]
    NoSuchBranch,
    /// A revision (branch, tag, commit id) names nothing in the repository, or nothing that leads to a
    /// commit. See [`code`].
    #[error("revision not found")]
    RevisionNotFound,
    /// An abbreviated object id matches more than one object.
    #[error("ambiguous revision")]
    AmbiguousRevision,
    /// The path does not exist at the revision (or leads through a file or a symbolic link).
    #[error("path not found")]
    PathNotFound,
    /// The path is not a valid path inside a repository (empty or `.`/`..` component, NUL byte).
    #[error("invalid path")]
    InvalidPath,
    /// The path is not a directory (an operation on a directory).
    #[error("not a directory")]
    NotADirectory,
    /// The path is not a file (an operation on file content).
    #[error("not a file")]
    NotAFile,
    /// A search pattern or glob does not compile; the text says why.
    #[error("invalid search pattern: {0}")]
    InvalidPattern(String),
    /// A glob of a path filter does not compile.
    #[error("invalid path filter")]
    InvalidPathFilter,
    /// A log cursor does not name commits of this repository (it is damaged or from another repository).
    #[error("invalid cursor")]
    InvalidCursor,
    /// A file is too large for the operation.
    #[error("too large")]
    TooLarge,
    /// An ignore-revisions list or file is unreadable or holds something that is not a commit.
    #[error("invalid ignore revisions")]
    InvalidIgnoreRevs,
    /// The two sides of a three-dot comparison have no common ancestor.
    #[error("no merge base")]
    NoMergeBase,
    /// A line range lies outside the file.
    #[error("line range out of range")]
    LineRange,
    /// A transfer with another server failed. The text is one short line without credentials.
    #[error("remote: {detail}")]
    Remote {
        /// What kind of failure it was.
        kind: RemoteFailure,
        /// The reason, for logs and for the error of a mirror.
        detail: String,
    },
    /// Any other failure of a library call, as text.
    #[error("git operation failed: {0}")]
    Library(String),
}

/// Why a transfer with another server failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RemoteFailure {
    /// The URL is not one this server transfers with (scheme, ssh without a client).
    Unsupported,
    /// The server could not be reached or the connection broke.
    Unreachable,
    /// The server refused the credentials (or asked for some).
    LoginRefused,
    /// The server answered, but not with a repository, or the transfer failed for another reason.
    Failed,
}

/// Library errors inside [`GitExecutor`] jobs: `?` on an ferabido result gives a [`GitError`].
impl From<ferabido::Error> for GitError {
    fn from(e: ferabido::Error) -> GitError {
        match e {
            ferabido::Error::Cancelled => GitError::Cancelled,
            ferabido::Error::NotARepository { .. } => GitError::NotFound,
            e => GitError::Library(e.to_string()),
        }
    }
}

/// The key of a repository in the [`RepoCache`]: the repository's database id as a plain number.
/// `cove-git` knows nothing of the database; the caller passes `id.get()`.
///
/// The wiki of repository `id` (E17.1) is a second git repository next to it; its key is the negated id
/// ([`RepoKey::wiki`], [`wiki_key`]), so every typed operation of [`RepoStorage`] works on it too and
/// the two never share a cache entry or a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoKey(pub i64);

impl RepoKey {
    /// The key of the wiki repository of repository `id`.
    #[must_use]
    pub fn wiki(id: i64) -> RepoKey {
        RepoKey(-id)
    }

    /// Whether this is the key of a wiki repository.
    #[must_use]
    pub fn is_wiki(self) -> bool {
        self.0 < 0
    }
}

/// The plain key of the wiki repository of repository `id`, for the calls that take `impl Into<RepoKey>`.
#[must_use]
pub fn wiki_key(id: i64) -> i64 {
    -id
}

impl From<i64> for RepoKey {
    fn from(id: i64) -> RepoKey {
        RepoKey(id)
    }
}

impl std::fmt::Display for RepoKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Where the repository with database id `id` lives below `repos_dir` (the `repos/` directory of the
/// data directory): `<repos_dir>/<2 hex>/<id>.git`, the two hex digits being the low byte of the id.
///
/// The path depends on the id only, never on owner or name (which users choose and change): a rename
/// never moves a directory, and no user input reaches the file system. 256 subdirectories keep each
/// directory small.
///
/// ```
/// use std::path::Path;
/// let repos = Path::new("/data/repos");
/// assert_eq!(cove_git::repo_path(repos, 1), Path::new("/data/repos/01/1.git"));
/// assert_eq!(cove_git::repo_path(repos, 300), Path::new("/data/repos/2c/300.git"));
/// ```
///
/// The wiki of a repository (E17.1) lives next to it, as `<id>.wiki.git` in the same directory:
///
/// ```
/// use std::path::Path;
/// let repos = Path::new("/data/repos");
/// assert_eq!(
///     cove_git::repo_path(repos, cove_git::RepoKey::wiki(300)),
///     Path::new("/data/repos/2c/300.wiki.git")
/// );
/// ```
#[must_use]
pub fn repo_path(repos_dir: impl AsRef<Path>, id: impl Into<RepoKey>) -> PathBuf {
    let key: RepoKey = id.into();
    let id = key.0.abs();
    let shard = id.rem_euclid(256);
    let name = if key.is_wiki() {
        format!("{id}.wiki.git")
    } else {
        format!("{id}.git")
    };
    repos_dir.as_ref().join(format!("{shard:02x}")).join(name)
}

/// Opens the repository at `path` isolated from the process: no environment, no system or user
/// configuration. A missing directory or one without a repository is [`GitError::NotFound`].
///
/// `max_push_bytes` is the instance's limit for one push (`receive.maxInputSize`; 0: none).
fn open_isolated(path: &Path, max_push_bytes: u64) -> Result<ferabido::Repository, GitError> {
    // Server policy for every repository (as Gitea sets it): partial clones are allowed, clients may send
    // push options (the hooks see them) and one push is limited in size (a readable message to the client).
    let mut options = ferabido::OpenOptions::isolated()
        .config_override("uploadpack.allowFilter", Some("true"))
        .config_override("receive.advertisePushOptions", Some("true"))
        // The AGit flow (E02.15): `refs/for/*` goes to `PushHooks::proc_receive`, never into the repository.
        .config_override("receive.procReceiveRefs", Some("refs/for"));
    if max_push_bytes > 0 {
        options = options.config_override("receive.maxInputSize", Some(&max_push_bytes.to_string()));
    }
    match options.open(path) {
        Ok(repo) => Ok(repo),
        Err(ferabido::Error::NotARepository { .. }) => Err(GitError::NotFound),
        Err(ferabido::Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Err(GitError::NotFound)
        }
        Err(e) => Err(GitError::Open(e.to_string())),
    }
}

/// An object name (a hash), shown as lower-case hex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectId(ferabido::ObjectId);

impl ObjectId {
    /// The hexadecimal form.
    #[must_use]
    pub fn to_hex(&self) -> String {
        self.0.to_hex()
    }
}

impl ObjectId {
    pub(crate) fn from_ferabido(id: ferabido::ObjectId) -> ObjectId {
        ObjectId(id)
    }
}

impl std::fmt::Display for ObjectId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// What a reference holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefTarget {
    /// An object.
    Object(ObjectId),
    /// The full name of another reference.
    Symbolic(String),
}

/// A shared handle on one repository.
#[derive(Debug)]
pub struct GitRepo {
    repo: ferabido::Repository,
}

impl GitRepo {
    /// Creates a bare repository at `path` (the directory is created when missing) and returns a handle.
    ///
    /// # Errors
    /// [`GitError::Init`] when the repository cannot be created.
    pub fn init_bare(path: impl AsRef<Path>) -> Result<GitRepo, GitError> {
        let options = ferabido::InitOptions::new()
            .bare(true)
            .open_options(ferabido::OpenOptions::isolated());
        ferabido::Repository::init(path, options)
            .map(|repo| GitRepo { repo })
            .map_err(|e| GitError::Init(e.to_string()))
    }

    /// Opens the existing repository at `path` (bare or with a work tree), isolated.
    ///
    /// # Errors
    /// [`GitError::Open`] when there is no repository or it cannot be read.
    pub fn open(path: impl AsRef<Path>) -> Result<GitRepo, GitError> {
        ferabido::OpenOptions::isolated()
            .open(path)
            .map(|repo| GitRepo { repo })
            .map_err(|e| GitError::Open(e.to_string()))
    }

    /// Stores `data` as a blob and returns its name.
    ///
    /// # Errors
    /// [`GitError::Write`] when the object cannot be written.
    pub fn write_blob(&self, data: &[u8]) -> Result<ObjectId, GitError> {
        self.repo
            .write_blob(data)
            .map(ObjectId)
            .map_err(|e| GitError::Write(e.to_string()))
    }

    /// Points the reference `name` (a full name such as `refs/tags/v1`) at `id`, creating or moving it.
    ///
    /// # Errors
    /// [`GitError::Reference`] for an invalid name, a conflict or a lock held by another writer.
    pub fn set_reference(&self, name: &str, id: ObjectId) -> Result<(), GitError> {
        self.repo
            .transaction()
            .update(name, id.0, ferabido::Expected::Any)
            .commit()
            .map_err(|e| GitError::Reference(e.to_string()))
    }

    /// Lists the references below `prefix` (`""` for all) as `(full name, target)`, sorted by name.
    ///
    /// # Errors
    /// [`GitError::Reference`] when the references cannot be read.
    pub fn references(&self, prefix: &str) -> Result<Vec<(String, RefTarget)>, GitError> {
        let refs = self
            .repo
            .references(prefix)
            .map_err(|e| GitError::Reference(e.to_string()))?;
        Ok(refs
            .map(|r| {
                let target = match r.target {
                    ferabido::Target::Object(id) => RefTarget::Object(ObjectId(id)),
                    ferabido::Target::Symbolic(name) => RefTarget::Symbolic(name.to_string()),
                    _ => RefTarget::Symbolic(String::new()),
                };
                (r.name.to_string(), target)
            })
            .collect())
    }
}

/// I/O errors inside serving jobs: a broken pipe or an interrupt is the client leaving or the request being
/// cancelled.
impl From<std::io::Error> for GitError {
    fn from(e: std::io::Error) -> GitError {
        match e.kind() {
            std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::Interrupted => GitError::Cancelled,
            _ => GitError::Library(e.to_string()),
        }
    }
}

#[cfg(test)]
mod mirror_tests;
