//! Resolving a revision name to a commit (E07.1).

use std::path::PathBuf;

use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// What a revision name was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RevisionKind {
    /// `HEAD`.
    Head,
    /// A branch (`refs/heads/...`).
    Branch,
    /// A tag, lightweight or annotated (`refs/tags/...`).
    Tag,
    /// A commit id, full or abbreviated.
    Commit,
    /// Another reference given by its full name (`refs/pull/1/head`).
    Reference,
}

/// A revision resolved to a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    /// The name as it was asked for.
    pub spec: String,
    /// What the name was.
    pub kind: RevisionKind,
    /// The full reference name (`refs/heads/feature/x`) for a branch, a tag or another reference; for
    /// `HEAD` the branch it points at, when it is on one.
    pub ref_name: Option<String>,
    /// The commit.
    pub commit: ObjectId,
    /// The root tree of the commit.
    pub tree: ObjectId,
}

/// The longest revision name accepted.
const MAX_SPEC: usize = 1024;

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Follows annotated tags to a commit; `None` when the object is not a commit and does not lead to one.
fn peel(
    repo: &ferabido::Repository,
    mut id: ferabido::ObjectId,
) -> Result<Option<ferabido::ObjectId>, GitError> {
    for _ in 0..16 {
        let object = match repo.find_object(&id) {
            Ok(object) => object,
            Err(ferabido::Error::ObjectNotFound { .. }) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        match object.kind {
            ferabido::ObjectKind::Commit => return Ok(Some(id)),
            ferabido::ObjectKind::Tag => id = repo.find_tag(&id)?.target,
            _ => return Ok(None),
        }
    }
    Ok(None)
}

fn reference_id(repo: &ferabido::Repository, full: &str) -> Result<Option<ferabido::ObjectId>, GitError> {
    match repo.find_reference(full) {
        Ok(found) => Ok(found.and_then(|r| r.id)),
        Err(ferabido::Error::InvalidRefName { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn done(
    repo: &ferabido::Repository,
    spec: &str,
    kind: RevisionKind,
    ref_name: Option<String>,
    object: ferabido::ObjectId,
) -> Result<Revision, GitError> {
    let commit = peel(repo, object)?.ok_or(GitError::RevisionNotFound)?;
    let tree = repo.find_commit(&commit)?.tree;
    Ok(Revision {
        spec: spec.to_owned(),
        kind,
        ref_name,
        commit: ObjectId::from_ferabido(commit),
        tree: ObjectId::from_ferabido(tree),
    })
}

/// Resolves `spec` inside an open repository. Order: `HEAD`; a full reference name (`refs/...`); a full
/// object id; a branch; a tag; an abbreviated object id (4 digits or more).
pub(crate) fn resolve(repo: &ferabido::Repository, spec: &str) -> Result<Revision, GitError> {
    let spec = spec.trim();
    if spec.is_empty() || spec.len() > MAX_SPEC || spec.contains('\0') {
        return Err(GitError::RevisionNotFound);
    }
    if spec == "HEAD" {
        let head = repo.head()?;
        let name = head.branch().map(crate::code::lossy);
        let Some(id) = head.id() else {
            return Err(GitError::RevisionNotFound);
        };
        return done(repo, spec, RevisionKind::Head, name, id);
    }
    if spec.starts_with("refs/") {
        let Some(id) = reference_id(repo, spec)? else {
            return Err(GitError::RevisionNotFound);
        };
        let kind = if spec.starts_with("refs/heads/") {
            RevisionKind::Branch
        } else if spec.starts_with("refs/tags/") {
            RevisionKind::Tag
        } else {
            RevisionKind::Reference
        };
        return done(repo, spec, kind, Some(spec.to_owned()), id);
    }
    let full_len = repo.object_format().hex_len();
    if is_hex(spec)
        && spec.len() == full_len
        && let Ok(id) =
            ferabido::ObjectId::from_hex(repo.object_format(), spec.to_ascii_lowercase().as_bytes())
        && repo.exists(&id)
    {
        return done(repo, spec, RevisionKind::Commit, None, id);
    }
    for (prefix, kind) in [
        ("refs/heads/", RevisionKind::Branch),
        ("refs/tags/", RevisionKind::Tag),
    ] {
        let full = format!("{prefix}{spec}");
        if let Some(id) = reference_id(repo, &full)? {
            return done(repo, spec, kind, Some(full), id);
        }
    }
    if is_hex(spec) && spec.len() >= 4 && spec.len() < full_len {
        return match repo.rev_parse(spec.to_ascii_lowercase()) {
            Ok(id) => done(repo, spec, RevisionKind::Commit, None, id),
            Err(ferabido::Error::RevisionNotFound { .. }) => Err(GitError::RevisionNotFound),
            Err(ferabido::Error::Revision { message, .. }) if message.contains("ambiguous") => {
                Err(GitError::AmbiguousRevision)
            }
            Err(ferabido::Error::Revision { .. }) => Err(GitError::RevisionNotFound),
            Err(e) => Err(e.into()),
        };
    }
    Err(GitError::RevisionNotFound)
}

impl RepoStorage {
    /// Resolves a revision name of repository `id` to a commit: `HEAD`, a branch or tag (names with
    /// slashes included, or the full `refs/...` name), a full or abbreviated (4 digits or more) object
    /// id; annotated tags are peeled. Branches win over tags, both over abbreviated ids.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`] (unknown, an unborn `HEAD`, an object that is no commit),
    /// [`GitError::AmbiguousRevision`] (an abbreviated id with several matches), [`GitError::NotFound`]
    /// (no repository), [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn resolve_revision(
        &self,
        id: impl Into<RepoKey>,
        spec: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<Revision, GitError> {
        let key = id.into();
        let path: PathBuf = self.path(key);
        let spec = spec.to_owned();
        self.executor()
            .with_repo(key, path, "resolve_revision", deadline, move |repo, _| {
                resolve(repo, &spec)
            })
            .await
    }
}
