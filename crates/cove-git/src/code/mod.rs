//! Read-only code queries on a repository at a revision (E07.1, E07.2; docs/dev/code.md).
//!
//! Typed operations on [`RepoStorage`](crate::RepoStorage), built on the executor (bounded blocking pool,
//! [`Deadline`](crate::Deadline), `Cancel`), taking and returning types of this crate only:
//!
//! | Module | Operations |
//! |---|---|
//! | `rev` | [`resolve_revision`](crate::RepoStorage::resolve_revision): branch, tag, `HEAD`, full and short ids |
//! | `refs` | [`list_references`](crate::RepoStorage::list_references): branches and tags with ahead/behind |
//! | `tree` | [`list_directory`](crate::RepoStorage::list_directory), [`last_commits`](crate::RepoStorage::last_commits), [`find_files`](crate::RepoStorage::find_files) |
//! | `grep` | [`search_code`](crate::RepoStorage::search_code): the library's grep on a revision |
//! | `blob` | [`path_info`](crate::RepoStorage::path_info), [`read_file`](crate::RepoStorage::read_file), [`stream_file`](crate::RepoStorage::stream_file) |
//!
//! Every operation that takes a revision resolves it inside the same library call, so one call sees one
//! consistent state. A revision is a plain name: no `~`, `^`, `@{}` or `:/` expressions are evaluated
//! (they can walk the whole history); `HEAD`, a branch, a tag (also with slashes, `refs/...` in full) or a
//! hexadecimal object id (4 digits or more) peeled to a commit.
//!
//! Paths are `/`-separated, relative to the root of the repository; leading and trailing `/` are ignored,
//! the empty path is the root. Names that are not UTF-8 are shown with replacement characters.

mod blame;
mod blob;
mod diff;
mod grep;
mod history;
mod index;
mod lfs;
mod objects;
mod refs;
pub(crate) mod rev;
mod scan;
#[cfg(any(test, feature = "test-support"))]
mod testing;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_diff;
#[cfg(test)]
mod tests_history;
mod tree;

pub use blame::{Blame, BlameHunk, BlameResult};
pub use blob::{
    FileBytes, FileStream, LfsPointer, MAX_READ_BYTES, PathInfo, ReadFile, StreamFile, parse_lfs_pointer,
};
pub use diff::{
    DiffBase, DiffDetail, DiffFile, DiffHunk, DiffLine, DiffPosition, DiffRequest, DiffResult, DiffTotals,
    FileStatus, LineKind, Whitespace,
};
pub use grep::{SearchCode, SearchFile, SearchLine, SearchMode, SearchPosition, SearchResult, SearchStop};
pub use history::{
    CommitCount, CommitDetails, CommitHead, CommitInfo, CommitLog, ContainingRef, CountCommits, GetCommit,
    LogQuery, LogResume, Person,
};
pub use index::{IndexFiles, IndexScan, IndexedFile, SkipFn};
pub use lfs::{LfsPointers, PointerScan};
pub use objects::{BlobObject, TagObject, TagPerson};
pub use refs::{
    Divergence, ListReferences, RefKind, ReferenceEntry, ReferenceList, TAG_MESSAGE_BYTES, TagAnnotation,
};
pub use rev::{Revision, RevisionKind};
pub use scan::{FileScan, LinguistAttributes, ScanFiles, ScannedFile};
#[cfg(any(test, feature = "test-support"))]
pub use testing::TestEdit;
pub use tree::{
    DirEntry, DirectoryListing, EntryPosition, FindFiles, FoundFile, FoundFiles, LastCommit,
    LastCommitsRequest, LastCommitsResult, ListDirectory, fuzzy_score,
};

use crate::GitError;

/// What a tree entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// An executable file.
    Executable,
    /// A directory.
    Directory,
    /// A symbolic link (its target is the blob's content).
    Symlink,
    /// A submodule: the entry's id is a commit of another repository.
    Submodule,
}

impl EntryKind {
    pub(crate) fn of(mode: ferabido::EntryMode) -> EntryKind {
        if mode.is_tree() {
            EntryKind::Directory
        } else if mode.is_file() {
            if mode.bits() & 0o111 != 0 {
                EntryKind::Executable
            } else {
                EntryKind::File
            }
        } else if mode == ferabido::EntryMode::LINK {
            EntryKind::Symlink
        } else {
            EntryKind::Submodule
        }
    }

    /// Whether the entry has file content (a regular or executable file).
    #[must_use]
    pub fn is_file(self) -> bool {
        matches!(self, EntryKind::File | EntryKind::Executable)
    }
}

/// Splits `path` into its components: leading and trailing `/` are dropped, the empty path has none.
///
/// # Errors
/// [`GitError::InvalidPath`] for an empty component inside, `.`, `..`, a NUL byte or a path over 4096
/// bytes.
pub fn split_path(path: &str) -> Result<Vec<&str>, GitError> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.len() > 4096 || trimmed.contains('\0') {
        return Err(GitError::InvalidPath);
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return Err(GitError::InvalidPath);
    }
    Ok(parts)
}

/// What a path leads to inside a tree.
pub(crate) enum Located {
    /// The root tree itself.
    Root(ferabido::ObjectId),
    /// An entry of a tree.
    Entry {
        mode: ferabido::EntryMode,
        id: ferabido::ObjectId,
    },
}

impl Located {
    pub(crate) fn kind(&self) -> EntryKind {
        match self {
            Located::Root(_) => EntryKind::Directory,
            Located::Entry { mode, .. } => EntryKind::of(*mode),
        }
    }

    pub(crate) fn id(&self) -> ferabido::ObjectId {
        match self {
            Located::Root(id) | Located::Entry { id, .. } => *id,
        }
    }
}

/// Walks `components` down from the tree `root`. A symbolic link or file in the middle of the path ends
/// the walk with [`GitError::PathNotFound`] (links are never followed).
pub(crate) fn locate(
    repo: &ferabido::Repository,
    root: &ferabido::ObjectId,
    components: &[&str],
) -> Result<Located, GitError> {
    let mut current = *root;
    let mut parts = components.iter().peekable();
    if parts.peek().is_none() {
        return Ok(Located::Root(current));
    }
    while let Some(part) = parts.next() {
        let tree = repo.find_tree(&current)?;
        let Some(entry) = tree.get(part) else {
            return Err(GitError::PathNotFound);
        };
        if parts.peek().is_none() {
            return Ok(Located::Entry {
                mode: entry.mode,
                id: entry.id,
            });
        }
        if !entry.mode.is_tree() {
            return Err(GitError::PathNotFound);
        }
        current = entry.id;
    }
    Err(GitError::PathNotFound)
}

pub(crate) fn lossy(name: impl AsRef<[u8]>) -> String {
    String::from_utf8_lossy(name.as_ref()).into_owned()
}

pub(crate) fn check_cancel(cancel: &ferabido::Cancel) -> Result<(), GitError> {
    if cancel.is_cancelled() {
        Err(GitError::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn paths_split_and_are_checked() {
        assert_eq!(split_path("").unwrap(), Vec::<&str>::new());
        assert_eq!(split_path("/").unwrap(), Vec::<&str>::new());
        assert_eq!(split_path("/a/b/").unwrap(), ["a", "b"]);
        for bad in ["a//b", "a/./b", "../x", "a/..", "a\0b"] {
            assert!(matches!(split_path(bad), Err(GitError::InvalidPath)), "{bad:?}");
        }
    }
}
