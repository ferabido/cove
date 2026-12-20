//! Forks and object pools (E05.15, E05.16, E11.14; docs/dev/forks.md).
//!
//! A fork network has one **object pool**, a bare repository at `pools/<network id>.git`. Every fork is
//! created as a clone that borrows its objects from the pool (`objects/info/alternates`), so a fork
//! costs no object storage: what the pool has is not copied. The pool only ever grows: nothing in this
//! crate runs `gc` or `prune` on it, so a garbage collection in any member can never remove an object
//! another member borrows. Before a fork is made, the pool takes over the tips of the repository that is
//! forked (`refs/network/<id>/heads|tags`, fetched in-process), which also gives the clone the "haves" it
//! needs to leave out what the pool holds.
//!
//! Objects between repositories move through the library's transfer code over an **in-process
//! connector** (`ferabido::Connector`): the source repository is served by `ferabido::serve::upload_pack` on a
//! thread connected through a bounded in-memory pipe. No child process is started; local paths and
//! `file://` URLs would start `git-upload-pack`.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// A fetch URL for the in-process connector; the host and path are never contacted or read.
const LOCAL_URL: &str = "ssh://cove.invalid/repository.git";

/// Chunks of an in-memory pipe that may wait for the reader (bounds the memory of a large transfer).
const PIPE_CHUNKS: usize = 64;

pub(crate) struct PipeReader {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

pub(crate) struct PipeWriter {
    tx: SyncSender<Vec<u8>>,
}

pub(crate) fn pipe() -> (PipeReader, PipeWriter) {
    let (tx, rx) = sync_channel(PIPE_CHUNKS);
    (
        PipeReader {
            rx,
            buf: Vec::new(),
            pos: 0,
        },
        PipeWriter { tx },
    )
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.buf.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for PipeWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tx
            .send(data.to_vec())
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Serves the repository at `path` (whatever URL is asked for) on a thread of this process.
struct LocalServer {
    path: PathBuf,
    cancel: ferabido::Cancel,
}

impl ferabido::Connector for LocalServer {
    fn connect(&self, request: &ferabido::ConnectRequest) -> io::Result<ferabido::Streams> {
        if request.service != ferabido::RemoteService::UploadPack {
            return Err(io::Error::other("only fetching is served"));
        }
        let repo = ferabido::OpenOptions::isolated()
            .open(&self.path)
            .map_err(io::Error::other)?;
        let protocol = ferabido::serve::Protocol::from_git_protocol(request.git_protocol.as_deref());
        let cancel = self.cancel.clone();
        let (client_in, server_out) = pipe();
        let (server_in, client_out) = pipe();
        std::thread::Builder::new()
            .name("cove-local-upload-pack".to_owned())
            .spawn(move || {
                let mut options = ferabido::serve::UploadPackOptions::default();
                options.protocol = protocol;
                // The client hanging up early ends the call with an error nobody is waiting for.
                let _ = ferabido::serve::upload_pack(&repo, &options, server_in, server_out, &cancel);
            })?;
        Ok(ferabido::Streams::new(client_in, client_out))
    }
}

fn fetch_options(source: &Path, cancel: &ferabido::Cancel) -> ferabido::FetchOptions {
    ferabido::FetchOptions::new()
        .tags(ferabido::TagFetch::None)
        .write_fetch_head(false)
        .cancel(cancel.clone())
        .connector(Arc::new(LocalServer {
            path: source.to_path_buf(),
            cancel: cancel.clone(),
        }))
}

/// Fetches `refspecs` of the repository at `source` into `repo` in-process. A refused reference or a
/// reference the source lacks is an error.
fn fetch_from(
    repo: &ferabido::Repository,
    source: &Path,
    cancel: &ferabido::Cancel,
    refspecs: &[String],
) -> Result<(), GitError> {
    let mut options = fetch_options(source, cancel);
    for spec in refspecs {
        options = options.refspec(spec.clone());
    }
    let outcome = repo.fetch(LOCAL_URL, options)?;
    if outcome.has_errors() {
        let text = outcome
            .errors
            .first()
            .cloned()
            .unwrap_or_else(|| "a reference was refused".to_owned());
        return Err(GitError::Library(format!(
            "cannot fetch from a repository: {text}"
        )));
    }
    Ok(())
}

fn read_branch(repo: &ferabido::Repository, branch: &str) -> Result<Option<ferabido::ObjectId>, GitError> {
    match repo.find_reference(format!("refs/heads/{branch}")) {
        Ok(found) => Ok(found.and_then(|r| r.id)),
        Err(ferabido::Error::InvalidRefName { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// What [`RepoStorage::fast_forward_from`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FastForward {
    /// The branch already has everything the source branch has.
    UpToDate {
        /// The tip of the branch.
        tip: ObjectId,
    },
    /// The branch moved to the source branch's tip (or was created there).
    Moved {
        /// The old tip; `None` when the branch did not exist.
        old: Option<ObjectId>,
        /// The new tip.
        new: ObjectId,
        /// The commits the branch gained.
        commits: u64,
    },
    /// Both branches have commits the other lacks; nothing moved.
    Diverged {
        /// Commits only the branch has.
        ahead: u64,
        /// Commits only the source branch has.
        behind: u64,
    },
}

impl RepoStorage {
    /// The directory of the object pools, `pools/` next to `repos/` in the data directory.
    #[must_use]
    pub fn pools_dir(&self) -> PathBuf {
        self.repos_dir()
            .parent()
            .map_or_else(|| PathBuf::from("pools"), |p| p.join("pools"))
    }

    fn pool_path(&self, network: i64) -> PathBuf {
        self.pools_dir().join(format!("{network}.git"))
    }

    /// Whether the pool of `network` exists on disk (for checks and tests).
    #[must_use]
    pub fn pool_exists(&self, network: i64) -> bool {
        self.pool_path(network).symlink_metadata().is_ok()
    }

    /// The bytes of the pool's object storage (`0` when there is none).
    ///
    /// # Errors
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`], [`GitError::Library`].
    pub async fn pool_size(&self, network: i64, deadline: impl Into<Deadline>) -> Result<u64, GitError> {
        let path = self.pool_path(network);
        self.executor()
            .run("pool_size", deadline, move |_| {
                if path.symlink_metadata().is_err() {
                    return Ok(0);
                }
                let repo = ferabido::OpenOptions::isolated().open(&path)?;
                let counts = repo.count_objects()?;
                Ok(counts.loose_size.saturating_add(counts.pack_size))
            })
            .await
    }

    /// Makes repository `source` (member `tag` of the network) a member of the pool of `network`: creates
    /// the pool when it is not there and fetches the tips of `source` into it
    /// (`refs/network/<tag>/heads|tags`). Idempotent; the pool only grows.
    ///
    /// # Errors
    /// [`GitError::NotFound`] (no such repository), [`GitError::Library`], [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn pool_take_in(
        &self,
        network: i64,
        source: impl Into<RepoKey>,
        tag: i64,
        deadline: impl Into<Deadline>,
    ) -> Result<(), GitError> {
        let key = source.into();
        let source_path = self.path(key);
        let pool = self.pool_path(network);
        self.executor()
            .run("pool_take_in", deadline, move |cancel| {
                take_in(&pool, &source_path, tag, cancel)
            })
            .await
    }

    /// Creates repository `fork` as a fork of `parent`: the pool of `network` takes in the tips of
    /// `parent`, then the fork is cloned bare from `parent` borrowing from the pool, so only objects the
    /// pool lacks (none, right after the pool took the parent in) are stored in the fork. Branches and
    /// tags are taken over, `HEAD` follows the parent's. The fork gets no remote.
    ///
    /// # Errors
    /// [`GitError::NotFound`] (the parent), [`GitError::Init`] (the fork's place is taken),
    /// [`GitError::Library`], [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn create_fork(
        &self,
        network: i64,
        parent: impl Into<RepoKey>,
        parent_tag: i64,
        fork: impl Into<RepoKey>,
        deadline: impl Into<Deadline>,
    ) -> Result<(), GitError> {
        let parent = parent.into();
        let fork = fork.into();
        let parent_path = self.path(parent);
        let fork_path = self.path(fork);
        let pool = self.pool_path(network);
        let trash_dir = self.trash_dir().to_path_buf();
        self.executor().evict(fork);
        self.executor()
            .run("create_fork", deadline, move |cancel| {
                if fork_path.symlink_metadata().is_ok() {
                    crate::storage::move_to_trash(
                        &fork_path,
                        &trash_dir,
                        fork,
                        std::time::SystemTime::now(),
                    )?;
                }
                take_in(&pool, &parent_path, parent_tag, cancel)?;
                let result = clone_borrowing(&parent_path, &fork_path, &pool, cancel);
                if result.is_err() {
                    // Nothing names the half-made directory yet.
                    let _ = std::fs::remove_dir_all(&fork_path);
                }
                result
            })
            .await
    }

    /// Removes the pool of `network` (its last member is gone). Missing is fine.
    ///
    /// # Errors
    /// [`GitError::Library`], [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn remove_pool(&self, network: i64, deadline: impl Into<Deadline>) -> Result<(), GitError> {
        let path = self.pool_path(network);
        self.executor()
            .run("remove_pool", deadline, move |_| {
                match std::fs::remove_dir_all(&path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(GitError::Library(format!(
                        "cannot remove {}: {e}",
                        path.display()
                    ))),
                }
            })
            .await
    }

    /// Brings branch `branch` of repository `source` into repository `target`: the objects arrive in
    /// `target` (in-process, only what it lacks) and nothing else changes. Returns the tip of the source
    /// branch, or `None` when the source has no such branch.
    ///
    /// # Errors
    /// [`GitError::NotFound`] (either repository), [`GitError::Library`], [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn import_branch(
        &self,
        target: impl Into<RepoKey>,
        source: impl Into<RepoKey>,
        branch: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<Option<ObjectId>, GitError> {
        let (target, source) = (target.into(), source.into());
        let source_path = self.path(source);
        let branch = branch.to_owned();
        self.executor()
            .with_repo(
                target,
                self.path(target),
                "import_branch",
                deadline,
                move |repo, cancel| {
                    Ok(import(repo, &source_path, &branch, cancel)?.map(ObjectId::from_ferabido))
                },
            )
            .await
    }

    /// Moves branch `branch` of repository `target` to the tip of the same branch of repository `source`
    /// when that is a fast-forward (or creates it): the objects arrive first. A branch of `target` that has
    /// commits `source`'s lacks and the other way round is [`FastForward::Diverged`] and stays. The move
    /// is one reference transaction expecting the old tip.
    ///
    /// # Errors
    /// [`GitError::NoSuchBranch`] (`source` has no such branch), [`GitError::NotFound`],
    /// [`GitError::Reference`] (the branch moved meanwhile), [`GitError::Library`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn fast_forward_from(
        &self,
        target: impl Into<RepoKey>,
        source: impl Into<RepoKey>,
        branch: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<FastForward, GitError> {
        let (target, source) = (target.into(), source.into());
        let source_path = self.path(source);
        let branch = branch.to_owned();
        self.executor()
            .with_repo(
                target,
                self.path(target),
                "fast_forward_from",
                deadline,
                move |repo, cancel| {
                    let Some(theirs) = import(repo, &source_path, &branch, cancel)? else {
                        return Err(GitError::NoSuchBranch);
                    };
                    let ours = read_branch(repo, &branch)?;
                    let full = format!("refs/heads/{branch}");
                    let Some(ours) = ours else {
                        repo.transaction()
                            .update(&full, theirs, ferabido::Expected::Absent)
                            .message("sync fork: branch created")
                            .commit()
                            .map_err(|e| GitError::Reference(e.to_string()))?;
                        let commits = repo.count_commits(
                            &ferabido::CommitRange::new().include(theirs.to_hex()),
                            &[] as &[String],
                            Some(cancel),
                        )?;
                        return Ok(FastForward::Moved {
                            old: None,
                            new: ObjectId::from_ferabido(theirs),
                            commits,
                        });
                    };
                    if ours == theirs || repo.is_ancestor(&theirs, &ours)? {
                        return Ok(FastForward::UpToDate {
                            tip: ObjectId::from_ferabido(ours),
                        });
                    }
                    let d = repo.ahead_behind(ours.to_hex(), theirs.to_hex(), Some(cancel))?;
                    if d.ahead > 0 {
                        return Ok(FastForward::Diverged {
                            ahead: d.ahead,
                            behind: d.behind,
                        });
                    }
                    repo.transaction()
                        .update(&full, theirs, ferabido::Expected::Value(ours))
                        .message("sync fork: fast-forward")
                        .commit()
                        .map_err(|e| GitError::Reference(e.to_string()))?;
                    Ok(FastForward::Moved {
                        old: Some(ObjectId::from_ferabido(ours)),
                        new: ObjectId::from_ferabido(theirs),
                        commits: d.behind,
                    })
                },
            )
            .await
    }
}

/// Fetches the tips of `source` into the pool at `pool`, creating it when it is not there.
fn take_in(pool: &Path, source: &Path, tag: i64, cancel: &ferabido::Cancel) -> Result<(), GitError> {
    let from = ferabido::OpenOptions::isolated()
        .open(source)
        .map_err(|e| match e {
            ferabido::Error::NotARepository { .. } => GitError::NotFound,
            e => GitError::Open(e.to_string()),
        })?;
    let pool_repo = if pool.symlink_metadata().is_ok() {
        ferabido::OpenOptions::isolated()
            .open(pool)
            .map_err(|e| GitError::Open(e.to_string()))?
    } else {
        let init = ferabido::InitOptions::new()
            .bare(true)
            .object_format(from.object_format())
            .ref_format(ferabido::RefFormat::Files)
            .open_options(ferabido::OpenOptions::isolated());
        ferabido::Repository::init(pool, init).map_err(|e| GitError::Init(e.to_string()))?
    };
    drop(from);
    let specs = [
        format!("+refs/heads/*:refs/network/{tag}/heads/*"),
        format!("+refs/tags/*:refs/network/{tag}/tags/*"),
    ];
    fetch_from(&pool_repo, source, cancel, &specs)
}

/// The clone: bare, borrowing from the pool, branches and tags of the parent, no remote left behind.
fn clone_borrowing(
    parent: &Path,
    fork: &Path,
    pool: &Path,
    cancel: &ferabido::Cancel,
) -> Result<(), GitError> {
    let options = ferabido::CloneOptions::new()
        .bare(true)
        .reference(pool)
        .open_options(ferabido::OpenOptions::isolated())
        .cancel(cancel.clone())
        .connector(Arc::new(LocalServer {
            path: parent.to_path_buf(),
            cancel: cancel.clone(),
        }));
    let repo = ferabido::Repository::clone(LOCAL_URL, fork, options)
        .map_err(|e| GitError::Library(format!("cannot clone the parent: {e}")))?;
    repo.remove_remote("origin")?;
    Ok(())
}

/// Fetches branch `branch` of `source` into `repo` (objects only); the tip of the source branch.
fn import(
    repo: &ferabido::Repository,
    source: &Path,
    branch: &str,
    cancel: &ferabido::Cancel,
) -> Result<Option<ferabido::ObjectId>, GitError> {
    let from = ferabido::OpenOptions::isolated()
        .open(source)
        .map_err(|e| match e {
            ferabido::Error::NotARepository { .. } => GitError::NotFound,
            e => GitError::Open(e.to_string()),
        })?;
    let Some(tip) = read_branch(&from, branch)? else {
        return Ok(None);
    };
    drop(from);
    if repo.find_commit(&tip).is_ok() {
        return Ok(Some(tip));
    }
    // No destination: the objects arrive, no reference is written.
    fetch_from(repo, source, cancel, &[format!("refs/heads/{branch}")])?;
    Ok(Some(tip))
}
