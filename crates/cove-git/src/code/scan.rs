//! A walk over every file of a commit with its size and the `linguist-*` attributes (E07.19): the input of
//! the language statistics. The attributes come from the `.gitattributes` files of the commit's own tree
//! (`AttributeSource::Tree`), never from the machine.

use crate::code::{EntryKind, check_cancel, lossy, rev};
use crate::executor::Deadline;
use crate::{GitError, RepoKey, RepoStorage};

/// The deepest directory the walk enters.
const MAX_DEPTH: usize = 64;

/// The attributes the statistics honour.
const ATTRIBUTES: [&str; 5] = [
    "linguist-vendored",
    "linguist-generated",
    "linguist-documentation",
    "linguist-detectable",
    "linguist-language",
];

/// A request for [`RepoStorage::scan_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFiles {
    /// The revision (see [`RepoStorage::resolve_revision`]).
    pub rev: String,
    /// The walk stops after this many tree entries (`truncated` is set).
    pub max_entries: usize,
}

/// What `.gitattributes` says about a file, for the attributes the statistics honour. `None`: not
/// specified; `Some(false)` is `-attr` or `attr=false`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinguistAttributes {
    /// `linguist-vendored`.
    pub vendored: Option<bool>,
    /// `linguist-generated`.
    pub generated: Option<bool>,
    /// `linguist-documentation`.
    pub documentation: Option<bool>,
    /// `linguist-detectable`.
    pub detectable: Option<bool>,
    /// `linguist-language=<name>`.
    pub language: Option<String>,
}

/// A regular file of the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    /// The path from the root.
    pub path: String,
    /// The size in bytes.
    pub size: u64,
    /// The attributes.
    pub attributes: LinguistAttributes,
}

/// The result of [`RepoStorage::scan_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileScan {
    /// The revision scanned.
    pub revision: rev::Revision,
    /// The regular and executable files in path order (links and submodules are left out).
    pub files: Vec<ScannedFile>,
    /// How many tree entries were looked at.
    pub visited: usize,
    /// The walk stopped at the limit before it saw everything.
    pub truncated: bool,
}

impl RepoStorage {
    /// Walks the tree of a revision and returns every regular file with its size and `linguist-*`
    /// attributes. Bounded by [`ScanFiles::max_entries`] and the deadline.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn scan_files(
        &self,
        id: impl Into<RepoKey>,
        request: ScanFiles,
        deadline: impl Into<Deadline>,
    ) -> Result<FileScan, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "scan_files",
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
    files: Vec<ScannedFile>,
    visited: usize,
    max: usize,
    truncated: bool,
}

impl Walk<'_, '_> {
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
            if self.visited > self.max {
                self.truncated = true;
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
                    self.truncated = true;
                }
                continue;
            }
            if !EntryKind::of(entry.mode).is_file() {
                continue;
            }
            let size = self.repo.blob_reader(&entry.id)?.size();
            let mut attributes = LinguistAttributes::default();
            for (name, value) in self.checker.check(&path) {
                let key: &[u8] = name.as_ref();
                match key {
                    b"linguist-vendored" => attributes.vendored = flag(value),
                    b"linguist-generated" => attributes.generated = flag(value),
                    b"linguist-documentation" => attributes.documentation = flag(value),
                    b"linguist-detectable" => attributes.detectable = flag(value),
                    b"linguist-language" => {
                        attributes.language = value.value().map(lossy).filter(|v| !v.is_empty());
                    }
                    _ => {}
                }
            }
            self.files.push(ScannedFile {
                path,
                size,
                attributes,
            });
        }
        Ok(())
    }
}

fn scan(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &ScanFiles,
) -> Result<FileScan, GitError> {
    let revision = rev::resolve(repo, &request.rev)?;
    let checker = repo.attribute_checker(ATTRIBUTES, ferabido::AttributeSource::Tree(revision.commit.0))?;
    let mut walk = Walk {
        repo,
        cancel,
        checker,
        files: Vec::new(),
        visited: 0,
        max: request.max_entries,
        truncated: false,
    };
    walk.tree(&revision.tree.0, "", 0)?;
    Ok(FileScan {
        revision,
        files: walk.files,
        visited: walk.visited.min(request.max_entries),
        truncated: walk.truncated,
    })
}
