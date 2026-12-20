//! Objects by name (E09.16): a blob, an annotated tag object and the note of a commit.

use std::io::Read;

use crate::code::{MAX_READ_BYTES, lossy};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// A blob read by its object id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobObject {
    /// The object id.
    pub id: ObjectId,
    /// The size in bytes.
    pub size: u64,
    /// The content.
    pub data: Vec<u8>,
}

/// A person with a time, as a tag object records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagPerson {
    /// The name.
    pub name: String,
    /// The e-mail address.
    pub email: String,
    /// The time, Unix seconds.
    pub time: Option<i64>,
    /// The offset from UTC in minutes.
    pub offset_minutes: i32,
}

/// An annotated tag object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagObject {
    /// The object id of the tag.
    pub id: ObjectId,
    /// The name of the tag as recorded in it.
    pub name: String,
    /// The object it points at.
    pub target: ObjectId,
    /// `commit`, `tree`, `blob` or `tag`.
    pub target_kind: &'static str,
    /// Who made the tag.
    pub tagger: Option<TagPerson>,
    /// The message as stored, a signature included.
    pub message: String,
}

fn kind_name(kind: ferabido::ObjectKind) -> &'static str {
    match kind {
        ferabido::ObjectKind::Commit => "commit",
        ferabido::ObjectKind::Tree => "tree",
        ferabido::ObjectKind::Blob => "blob",
        _ => "tag",
    }
}

fn parse_id(repo: &ferabido::Repository, hex: &str) -> Result<ferabido::ObjectId, GitError> {
    let hex = hex.trim().to_ascii_lowercase();
    if hex.len() != repo.object_format().hex_len() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GitError::RevisionNotFound);
    }
    ferabido::ObjectId::from_hex(repo.object_format(), hex.as_bytes()).map_err(|_| GitError::RevisionNotFound)
}

impl RepoStorage {
    /// The blob with the full object id `sha` (at most [`MAX_READ_BYTES`]).
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`] for an id that is malformed, unknown or no blob,
    /// [`GitError::TooLarge`], [`GitError::NotFound`], [`GitError::DeadlineExceeded`].
    pub async fn read_blob_object(
        &self,
        id: impl Into<RepoKey>,
        sha: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<BlobObject, GitError> {
        let key = id.into();
        let sha = sha.to_owned();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "read_blob_object",
                deadline,
                move |repo, _| {
                    let oid = parse_id(repo, &sha)?;
                    if !repo.exists(&oid) {
                        return Err(GitError::RevisionNotFound);
                    }
                    let mut reader = repo.blob_reader(&oid).map_err(|_| GitError::RevisionNotFound)?;
                    let mut data = Vec::new();
                    (&mut reader).take(MAX_READ_BYTES + 1).read_to_end(&mut data)?;
                    if data.len() as u64 > MAX_READ_BYTES {
                        return Err(GitError::TooLarge);
                    }
                    Ok(BlobObject {
                        id: ObjectId::from_ferabido(oid),
                        size: data.len() as u64,
                        data,
                    })
                },
            )
            .await
    }

    /// The annotated tag object with the full object id `sha`.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`] for an id that is malformed, unknown or no tag object,
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`].
    pub async fn read_tag_object(
        &self,
        id: impl Into<RepoKey>,
        sha: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<TagObject, GitError> {
        let key = id.into();
        let sha = sha.to_owned();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "read_tag_object",
                deadline,
                move |repo, _| {
                    let oid = parse_id(repo, &sha)?;
                    let tag = repo.find_tag(&oid).map_err(|_| GitError::RevisionNotFound)?;
                    Ok(TagObject {
                        id: ObjectId::from_ferabido(tag.id),
                        name: lossy(&tag.name),
                        target: ObjectId::from_ferabido(tag.target),
                        target_kind: kind_name(tag.target_kind),
                        tagger: tag.tagger.map(|t| TagPerson {
                            name: lossy(&t.name),
                            email: lossy(&t.email),
                            time: t.time.map(|time| time.seconds),
                            offset_minutes: t.time.map_or(0, |time| time.offset_minutes),
                        }),
                        message: lossy(&tag.message),
                    })
                },
            )
            .await
    }

    /// The note of the commit with the full object id `sha` in the default notes ref; `None` when it has
    /// none.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`] for an id that is malformed or unknown, [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`].
    pub async fn read_commit_note(
        &self,
        id: impl Into<RepoKey>,
        sha: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<Option<String>, GitError> {
        let key = id.into();
        let sha = sha.to_owned();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "read_commit_note",
                deadline,
                move |repo, _| {
                    let oid = parse_id(repo, &sha)?;
                    if !repo.exists(&oid) {
                        return Err(GitError::RevisionNotFound);
                    }
                    Ok(repo.note(&oid)?.map(|note| lossy(&note)))
                },
            )
            .await
    }
}
