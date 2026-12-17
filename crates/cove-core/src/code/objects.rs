//! Objects by name (E09.16): a blob, an annotated tag object, the note of a commit and the pull request
//! that merged a commit. Whoever may read the code.

use cove_git::GitError;
use cove_git::code::{TagObject, TagPerson};

use super::{Commit, GIT_TIMEOUT, GetCommit, authorize, get_commit, git_error};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes as base_codes};
use crate::issues::IssueRef;
use crate::repos::RepoRef;

/// A blob by object id.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Blob {
    /// The object id (hex).
    pub id: String,
    /// The size in bytes.
    pub size: u64,
    /// The content.
    pub content: Vec<u8>,
}

/// An annotated tag object.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AnnotatedTag {
    /// The object id of the tag (hex).
    pub id: String,
    /// The tag's own name.
    pub name: String,
    /// The object it points at (hex).
    pub target: String,
    /// `commit`, `tree`, `blob` or `tag`.
    pub target_kind: String,
    /// The tagger, when recorded.
    pub tagger: Option<Tagger>,
    /// The message, a signature included.
    pub message: String,
}

/// The tagger of a tag object.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Tagger {
    /// The name.
    pub name: String,
    /// The e-mail address.
    pub email: String,
    /// Unix seconds.
    pub time: Option<i64>,
    /// The offset from UTC in minutes.
    pub offset_minutes: i32,
}

impl From<TagPerson> for Tagger {
    fn from(person: TagPerson) -> Self {
        Self {
            name: person.name,
            email: person.email,
            time: person.time,
            offset_minutes: person.offset_minutes,
        }
    }
}

impl From<TagObject> for AnnotatedTag {
    fn from(tag: TagObject) -> Self {
        Self {
            id: tag.id.to_hex(),
            name: tag.name,
            target: tag.target.to_hex(),
            target_kind: tag.target_kind.to_owned(),
            tagger: tag.tagger.map(Tagger::from),
            message: tag.message,
        }
    }
}

/// The note of a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CommitNote {
    /// The text of the note.
    pub note: String,
    /// The commit it belongs to.
    pub commit: Commit,
}

fn object_error(id: crate::RepoId, what: &'static str, error: GitError) -> Error {
    match error {
        GitError::RevisionNotFound => Error::NotFound,
        GitError::TooLarge => Error::invalid("sha", super::codes::TOO_LARGE),
        other => git_error(id, what, other),
    }
}

/// The blob with the full object id `sha`.
///
/// Errors: `NotFound` (also an id that is no blob), `Unauthenticated`, `Forbidden`; `Invalid` on `sha`
/// (`too_large` above 64 MiB); `DeadlineExceeded`.
pub async fn get_blob(ctx: &Ctx, actor: &Actor, repo: RepoRef, sha: &str) -> Result<Blob, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let blob = ctx
        .repos()
        .read_blob_object(id.get(), sha, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| object_error(id, "read a blob", e))?;
    Ok(Blob {
        id: blob.id.to_hex(),
        size: blob.size,
        content: blob.data,
    })
}

/// The annotated tag object with the full object id `sha`.
///
/// Errors: `NotFound` (also an id that is no tag object), `Unauthenticated`, `Forbidden`;
/// `DeadlineExceeded`.
pub async fn get_annotated_tag(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    sha: &str,
) -> Result<AnnotatedTag, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let id = granted.row().id;
    ctx.repos()
        .read_tag_object(id.get(), sha, library_deadline(GIT_TIMEOUT))
        .await
        .map(AnnotatedTag::from)
        .map_err(|e| object_error(id, "read a tag object", e))
}

/// The note of a commit (default notes ref) with the commit.
///
/// Errors: `NotFound` (no commit, or no note), `Unauthenticated`, `Forbidden`; `DeadlineExceeded`.
pub async fn get_commit_note(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    sha: &str,
) -> Result<CommitNote, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let sha = sha.trim().to_ascii_lowercase();
    let note = ctx
        .repos()
        .read_commit_note(id.get(), &sha, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| object_error(id, "read a note", e))?
        .ok_or(Error::NotFound)?;
    let details = get_commit(
        ctx,
        actor,
        GetCommit {
            repo,
            rev: Some(sha),
            containing: false,
        },
    )
    .await?;
    Ok(CommitNote {
        note,
        commit: details.commit,
    })
}

/// The pull request whose merge made the commit `sha` (the merge, squash or rebase result), as an issue
/// reference; `NotFound` when none did.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn merged_pull_of_commit(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    sha: &str,
) -> Result<IssueRef, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let sha = sha.trim().to_ascii_lowercase();
    if sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::invalid("sha", base_codes::INVALID));
    }
    let number =
        cove_store::repo_surface::pull_number_by_merge_commit(ctx.store().reader(), granted.row().id, &sha)
            .await?
            .ok_or(Error::NotFound)?;
    Ok(IssueRef::new(RepoRef::Id(granted.row().id), number))
}
