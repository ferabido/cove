//! The Git LFS pointers a repository refers to (E19.4): the input of the cleanup of unreferenced objects.
//!
//! The walk goes through the commits of every branch and tag and through the trees of each commit, looks at
//! every tree and blob once and reads the small blobs that parse as pointers. It uses the library's public
//! log and tree reading only; there is no enumeration of all stored objects.

use std::collections::{BTreeSet, HashSet};

use crate::code::{EntryKind, check_cancel, parse_lfs_pointer};
use crate::executor::Deadline;
use crate::{GitError, RepoKey, RepoStorage};

/// Blobs of this size or larger are never pointers.
const POINTER_LIMIT: u64 = 1024;
/// The deepest directory the walk enters.
const MAX_DEPTH: usize = 64;

/// A request for [`RepoStorage::lfs_pointers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LfsPointers {
    /// The walk stops after this many commits (`truncated` is set).
    pub max_commits: usize,
    /// The walk stops after this many tree entries (`truncated` is set).
    pub max_entries: usize,
}

/// The result of [`RepoStorage::lfs_pointers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerScan {
    /// The distinct `(oid, size)` pairs of every pointer found, in oid order.
    pub pointers: Vec<(String, u64)>,
    /// How many commits were looked at.
    pub commits: usize,
    /// The walk stopped at a limit: the list may miss pointers and must not be used to delete objects.
    pub truncated: bool,
}

impl RepoStorage {
    /// Collects the Git LFS pointers of every commit reachable from a branch or a tag.
    ///
    /// # Errors
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn lfs_pointers(
        &self,
        id: impl Into<RepoKey>,
        request: LfsPointers,
        deadline: impl Into<Deadline>,
    ) -> Result<PointerScan, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "lfs_pointers",
                deadline,
                move |repo, cancel| scan(repo, cancel, &request),
            )
            .await
    }
}

struct Walk<'a> {
    repo: &'a ferabido::Repository,
    cancel: &'a ferabido::Cancel,
    trees: HashSet<String>,
    blobs: HashSet<String>,
    found: BTreeSet<(String, u64)>,
    visited: usize,
    max_entries: usize,
    truncated: bool,
}

impl Walk<'_> {
    fn tree(&mut self, id: &ferabido::ObjectId, depth: usize) -> Result<(), GitError> {
        if !self.trees.insert(id.to_hex()) {
            return Ok(());
        }
        let tree = self.repo.find_tree(id)?;
        for entry in tree.iter() {
            if self.truncated {
                return Ok(());
            }
            self.visited += 1;
            if self.visited.is_multiple_of(256) {
                check_cancel(self.cancel)?;
            }
            if self.visited > self.max_entries {
                self.truncated = true;
                return Ok(());
            }
            if entry.mode.is_tree() {
                if depth < MAX_DEPTH {
                    self.tree(&entry.id, depth + 1)?;
                } else {
                    self.truncated = true;
                }
                continue;
            }
            if !EntryKind::of(entry.mode).is_file() || !self.blobs.insert(entry.id.to_hex()) {
                continue;
            }
            let mut reader = self.repo.blob_reader(&entry.id)?;
            if reader.size() < POINTER_LIMIT {
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut reader, &mut data)?;
                if let Some(pointer) = parse_lfs_pointer(&data) {
                    self.found.insert((pointer.oid, pointer.size));
                }
            }
        }
        Ok(())
    }
}

fn scan(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &LfsPointers,
) -> Result<PointerScan, GitError> {
    let mut walk = Walk {
        repo,
        cancel,
        trees: HashSet::new(),
        blobs: HashSet::new(),
        found: BTreeSet::new(),
        visited: 0,
        max_entries: request.max_entries,
        truncated: false,
    };
    let mut names = Vec::new();
    for prefix in ["refs/heads/", "refs/tags/"] {
        for reference in repo.references(prefix)? {
            names.push(String::from_utf8_lossy(&reference.name).into_owned());
        }
    }
    let mut commits = 0usize;
    if !names.is_empty() {
        let mut options = ferabido::LogOptions::new().cancel(cancel.clone());
        for name in &names {
            options = options.rev(name.clone());
        }
        for commit in repo.log(options)? {
            let commit = commit?;
            commits += 1;
            if commits > request.max_commits {
                walk.truncated = true;
                break;
            }
            check_cancel(cancel)?;
            walk.tree(&commit.tree, 0)?;
            if walk.truncated {
                break;
            }
        }
    }
    Ok(PointerScan {
        pointers: walk.found.into_iter().collect(),
        commits: commits.min(request.max_commits),
        truncated: walk.truncated,
    })
}
