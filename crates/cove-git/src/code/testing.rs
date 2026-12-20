//! Test support (unit tests and the feature `test-support`): build history in a repository through the
//! library, without a git program. Never part of a production build.

use crate::{GitError, GitRepo, ObjectId};

/// One change of a test commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestEdit {
    /// A regular file with this content.
    File(String, Vec<u8>),
    /// An executable file.
    Executable(String, Vec<u8>),
    /// A symbolic link to this target.
    Symlink(String, String),
    /// A submodule at this commit id (hex).
    Submodule(String, String),
    /// A regular file whose blob is stored already (see [`GitRepo::test_write_blob_from`]).
    Blob(String, ObjectId),
    /// Remove a path.
    Remove(String),
}

impl TestEdit {
    /// A regular file.
    #[must_use]
    pub fn file(path: &str, content: impl AsRef<[u8]>) -> TestEdit {
        TestEdit::File(path.to_owned(), content.as_ref().to_vec())
    }
}

fn lib(e: ferabido::Error) -> GitError {
    GitError::from(e)
}

impl GitRepo {
    /// Commits `edits` onto branch `branch` (created when missing) with the message and the committer and
    /// author time `seconds` (Unix), and moves the branch. Returns the commit.
    ///
    /// # Errors
    /// [`GitError::Library`] when the library refuses.
    pub fn test_commit(
        &self,
        branch: &str,
        edits: &[TestEdit],
        message: &str,
        seconds: i64,
    ) -> Result<ObjectId, GitError> {
        self.test_commit_with(branch, &[], edits, message, seconds)
    }

    /// As [`test_commit`](Self::test_commit), and the commit gets `extra_parents` after the branch tip
    /// (a merge commit; its tree is the tip's tree with the edits applied).
    ///
    /// # Errors
    /// [`GitError::Library`] when the library refuses.
    pub fn test_commit_with(
        &self,
        branch: &str,
        extra_parents: &[ObjectId],
        edits: &[TestEdit],
        message: &str,
        seconds: i64,
    ) -> Result<ObjectId, GitError> {
        let repo = &self.repo;
        let full = format!("refs/heads/{branch}");
        let parent = repo.find_reference(&full).map_err(lib)?.and_then(|r| r.id);
        let base_tree = match &parent {
            Some(p) => Some(repo.find_commit(p).map_err(lib)?.tree),
            None => None,
        };
        let mut editor = repo.tree_editor(base_tree.as_ref()).map_err(lib)?;
        for edit in edits {
            match edit {
                TestEdit::File(path, data) | TestEdit::Executable(path, data) => {
                    let blob = repo.write_blob(data).map_err(lib)?;
                    let mode = if matches!(edit, TestEdit::File(..)) {
                        ferabido::EntryMode::BLOB
                    } else {
                        ferabido::EntryMode::BLOB_EXECUTABLE
                    };
                    editor.set(path, mode, blob).map_err(lib)?;
                }
                TestEdit::Symlink(path, target) => {
                    let blob = repo.write_blob(target.as_bytes()).map_err(lib)?;
                    editor.set(path, ferabido::EntryMode::LINK, blob).map_err(lib)?;
                }
                TestEdit::Submodule(path, commit) => {
                    let id = ferabido::ObjectId::from_hex(repo.object_format(), commit.as_bytes())
                        .map_err(|e| GitError::Library(e.to_string()))?;
                    editor.set(path, ferabido::EntryMode::COMMIT, id).map_err(lib)?;
                }
                TestEdit::Blob(path, id) => {
                    editor.set(path, ferabido::EntryMode::BLOB, id.0).map_err(lib)?;
                }
                TestEdit::Remove(path) => {
                    editor.remove(path).map_err(lib)?;
                }
            }
        }
        let tree = editor.write().map_err(lib)?;
        let who = ferabido::Signature::new("Cove Test", "test@cove.invalid").with_time(ferabido::Time {
            seconds,
            offset_minutes: 0,
        });
        let mut commit = ferabido::NewCommit::new(tree, who.clone(), who, message);
        if let Some(parent) = parent {
            commit = commit.parent(parent);
        }
        for extra in extra_parents {
            commit = commit.parent(extra.0);
        }
        let id = repo.commit_tree(commit).map_err(lib)?;
        repo.transaction()
            .update(&full, id, ferabido::Expected::Any)
            .commit()
            .map_err(|e| GitError::Reference(e.to_string()))?;
        Ok(ObjectId::from_ferabido(id))
    }

    /// Stores `size` bytes from `reader` as a blob without holding them in memory.
    ///
    /// # Errors
    /// [`GitError::Write`] when the object cannot be written.
    pub fn test_write_blob_from(
        &self,
        size: u64,
        reader: &mut impl std::io::Read,
    ) -> Result<ObjectId, GitError> {
        self.repo
            .write_blob_from(size, reader)
            .map(ObjectId::from_ferabido)
            .map_err(|e| GitError::Write(e.to_string()))
    }

    /// Points `refs/heads/<branch>` at `commit` (a hex id) and makes `HEAD` follow `branch`.
    ///
    /// # Errors
    /// [`GitError::Reference`] or [`GitError::Library`].
    pub fn test_set_head(&self, branch: &str) -> Result<(), GitError> {
        std::fs::write(
            self.repo.git_dir().join("HEAD"),
            format!("ref: refs/heads/{branch}\n"),
        )
        .map_err(|e| GitError::Library(e.to_string()))
    }

    /// Creates an annotated tag `name` on `target` (a branch or a commit id).
    ///
    /// # Errors
    /// [`GitError::Library`].
    pub fn test_annotated_tag(&self, name: &str, target: &str, message: &str) -> Result<(), GitError> {
        // The tagger comes from the repository's configuration; give the test repository one and open a
        // fresh handle that reads it.
        let git_dir = self.repo.git_dir().to_path_buf();
        let config = git_dir.join("config");
        let mut text = std::fs::read_to_string(&config).map_err(|e| GitError::Library(e.to_string()))?;
        if !text.contains("[user]") {
            text.push_str("[user]\n\tname = Cove Test\n\temail = test@cove.invalid\n");
            std::fs::write(&config, text).map_err(|e| GitError::Library(e.to_string()))?;
        }
        let fresh = ferabido::OpenOptions::isolated().open(&git_dir).map_err(lib)?;
        fresh
            .create_tag(name, target, ferabido::TagOptions::new().message(message))
            .map(|_| ())
            .map_err(lib)
    }
}
