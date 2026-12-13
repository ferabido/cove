//! Git operations of the forge through the rgit library. The only crate that depends on rgit (E01.5).
//!
//! This is the first, minimal API; later milestones extend it. It is synchronous because rgit is; the
//! async bridge comes with M03. Handles are opened through [`rgit::OpenOptions::isolated`]: they read
//! neither the process environment nor the machine's git configuration.

use std::path::Path;

/// Errors of the git layer. The rgit error is kept as text so its type does not leak to callers.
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
}

/// An object name (a hash), shown as lower-case hex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectId(rgit::ObjectId);

impl ObjectId {
    /// The hexadecimal form.
    #[must_use]
    pub fn to_hex(&self) -> String {
        self.0.to_hex()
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
    repo: rgit::Repository,
}

impl GitRepo {
    /// Creates a bare repository at `path` (the directory is created when missing) and returns a handle.
    ///
    /// # Errors
    /// [`GitError::Init`] when the repository cannot be created.
    pub fn init_bare(path: impl AsRef<Path>) -> Result<GitRepo, GitError> {
        let options = rgit::InitOptions::new()
            .bare(true)
            .open_options(rgit::OpenOptions::isolated());
        rgit::Repository::init(path, options)
            .map(|repo| GitRepo { repo })
            .map_err(|e| GitError::Init(e.to_string()))
    }

    /// Opens the existing repository at `path` (bare or with a work tree), isolated.
    ///
    /// # Errors
    /// [`GitError::Open`] when there is no repository or it cannot be read.
    pub fn open(path: impl AsRef<Path>) -> Result<GitRepo, GitError> {
        rgit::OpenOptions::isolated()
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
            .update(name, id.0, rgit::Expected::Any)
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
                    rgit::Target::Object(id) => RefTarget::Object(ObjectId(id)),
                    rgit::Target::Symbolic(name) => RefTarget::Symbolic(name.to_string()),
                    _ => RefTarget::Symbolic(String::new()),
                };
                (r.name.to_string(), target)
            })
            .collect())
    }
}
