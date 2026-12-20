//! The text files of a commit for the code index (E16.2): one walk of the tree that hands out the content of
//! every file that is worth searching, and skips the rest.
//!
//! A file is left out when it is a link or a submodule, when the caller's `skip` function says so (vendored
//! and generated files by name; `linguist-vendored` and `linguist-generated` in the commit's own
//! `.gitattributes` override it either way), when it is larger than the limit, when it has a NUL byte in
//! its first 8,000 bytes (binary), or when it is not UTF-8. The content of a file whose blob is listed in
//! `known` is not read: the caller has it already, and only the path and blob are returned.
//!
//! The walk is bounded by entries, files and bytes; `truncated` says that it stopped at a limit.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

use crate::code::{EntryKind, check_cancel, lossy, rev};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

const MAX_DEPTH: usize = 64;
/// A file with a NUL byte in this many leading bytes is binary.
const BINARY_PROBE: usize = 8000;
const ATTRIBUTES: [&str; 2] = ["linguist-vendored", "linguist-generated"];

/// Says whether a path is left out by default (vendored, generated).
pub type SkipFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// A request for [`RepoStorage::index_files`].
#[derive(Clone)]
pub struct IndexFiles {
    /// The revision (see [`RepoStorage::resolve_revision`]).
    pub rev: String,
    /// The walk stops after this many tree entries.
    pub max_entries: usize,
    /// At most this many files are returned.
    pub max_files: usize,
    /// A larger file is left out.
    pub max_file_bytes: u64,
    /// The sizes of the files returned add up to at most this.
    pub max_total_bytes: u64,
    /// Blobs the caller has already, by path: the content of these files is not read.
    pub known: HashMap<String, String>,
    /// Paths left out by default.
    pub skip: SkipFn,
}

impl std::fmt::Debug for IndexFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexFiles")
            .field("rev", &self.rev)
            .field("max_files", &self.max_files)
            .finish_non_exhaustive()
    }
}

/// A file of the commit that can be indexed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedFile {
    /// The path from the root.
    pub path: String,
    /// The blob (hex).
    pub blob_id: String,
    /// The size in bytes.
    pub size: u64,
    /// The text; `None` when the blob is the one the caller listed in `known`.
    pub content: Option<String>,
}

/// The result of [`RepoStorage::index_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexScan {
    /// The revision walked.
    pub revision: rev::Revision,
    /// The files, in path order.
    pub files: Vec<IndexedFile>,
    /// A limit stopped the walk before it saw everything.
    pub truncated: bool,
    /// Files left out as binary, not UTF-8 or too large.
    pub skipped: usize,
}

impl RepoStorage {
    /// Walks the tree of a revision and returns the text files for the code index, see the module
    /// documentation for what is left out.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn index_files(
        &self,
        id: impl Into<RepoKey>,
        request: IndexFiles,
        deadline: impl Into<Deadline>,
    ) -> Result<IndexScan, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "index_files",
                deadline,
                move |repo, cancel| scan(repo, cancel, &request),
            )
            .await
    }
}

fn flag(value: ferabido::AttrValue<'_>) -> Option<bool> {
    match value {
        ferabido::AttrValue::Unspecified => None,
        ferabido::AttrValue::Unset => Some(false),
        ferabido::AttrValue::Set => Some(true),
        ferabido::AttrValue::Value(v) => Some(!v.eq_ignore_ascii_case(b"false")),
    }
}

struct Walk<'a, 'r> {
    repo: &'r ferabido::Repository,
    cancel: &'a ferabido::Cancel,
    checker: ferabido::AttributeChecker<'r>,
    request: &'a IndexFiles,
    files: Vec<IndexedFile>,
    visited: usize,
    total: u64,
    truncated: bool,
    skipped: usize,
}

impl Walk<'_, '_> {
    fn stop(&mut self) {
        self.truncated = true;
    }

    fn tree(&mut self, id: &ferabido::ObjectId, prefix: &str, depth: usize) -> Result<(), GitError> {
        let tree = self.repo.find_tree(id)?;
        for entry in tree.iter() {
            if self.truncated {
                return Ok(());
            }
            self.visited += 1;
            if self.visited.is_multiple_of(256) {
                check_cancel(self.cancel)?;
            }
            if self.visited > self.request.max_entries {
                self.stop();
                return Ok(());
            }
            let name = lossy(entry.name);
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.mode.is_tree() {
                if depth < MAX_DEPTH {
                    self.tree(&entry.id, &path, depth + 1)?;
                } else {
                    self.stop();
                }
                continue;
            }
            if !EntryKind::of(entry.mode).is_file() {
                continue;
            }
            self.file(&entry.id, path)?;
        }
        Ok(())
    }

    fn left_out(&mut self, path: &str) -> bool {
        let (mut vendored, mut generated) = (None, None);
        for (name, value) in self.checker.check(path) {
            let key: &[u8] = name.as_ref();
            match key {
                b"linguist-vendored" => vendored = flag(value),
                b"linguist-generated" => generated = flag(value),
                _ => {}
            }
        }
        let by_name = (self.request.skip)(path);
        match (vendored, generated) {
            (Some(true), _) | (_, Some(true)) => true,
            (Some(false), _) | (_, Some(false)) => false,
            _ => by_name,
        }
    }

    fn file(&mut self, id: &ferabido::ObjectId, path: String) -> Result<(), GitError> {
        let mut reader = self.repo.blob_reader(id)?;
        let size = reader.size();
        if size > self.request.max_file_bytes || size == 0 || self.left_out(&path) {
            if size > self.request.max_file_bytes {
                self.skipped += 1;
            }
            return Ok(());
        }
        if self.files.len() >= self.request.max_files
            || self.total.saturating_add(size) > self.request.max_total_bytes
        {
            self.stop();
            return Ok(());
        }
        let blob_id = ObjectId::from_ferabido(*id).to_hex();
        if self
            .request
            .known
            .get(&path)
            .is_some_and(|known| *known == blob_id)
        {
            self.total += size;
            self.files.push(IndexedFile {
                path,
                blob_id,
                size,
                content: None,
            });
            return Ok(());
        }
        let mut data = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        (&mut reader)
            .take(self.request.max_file_bytes)
            .read_to_end(&mut data)?;
        if data.iter().take(BINARY_PROBE).any(|b| *b == 0) {
            self.skipped += 1;
            return Ok(());
        }
        let Ok(content) = String::from_utf8(data) else {
            self.skipped += 1;
            return Ok(());
        };
        self.total += size;
        self.files.push(IndexedFile {
            path,
            blob_id,
            size,
            content: Some(content),
        });
        Ok(())
    }
}

fn scan(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &IndexFiles,
) -> Result<IndexScan, GitError> {
    let revision = rev::resolve(repo, &request.rev)?;
    let checker = repo.attribute_checker(ATTRIBUTES, ferabido::AttributeSource::Tree(revision.commit.0))?;
    let mut walk = Walk {
        repo,
        cancel,
        checker,
        request,
        files: Vec::new(),
        visited: 0,
        total: 0,
        truncated: false,
        skipped: 0,
    };
    walk.tree(&revision.tree.0, "", 0)?;
    Ok(IndexScan {
        revision,
        files: walk.files,
        truncated: walk.truncated,
        skipped: walk.skipped,
    })
}
