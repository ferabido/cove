//! Attachments of issues, pull requests and comments (E15.5): upload, reference, list. The storage and
//! the access rules of files are in [`crate::attachments`]; this module adds the parent.
//!
//! | Function | Who may |
//! |---|---|
//! | [`add_issue_attachment`], [`begin_issue_attachment`] | the author of the issue or comment, and whoever may write the unit (Gitea: the issue's poster and collaborators); a token needs `write:issue` |
//! | [`attach_files`] | the same, for files **the actor uploaded** earlier ([`begin_upload`](crate::attachments::begin_upload)): the web editor uploads while the text is written and references the files when it is saved |
//! | [`list_thread_attachments`], [`list_issue_attachments`], [`get_issue_attachment`] | whoever may read the issue |
//!
//! A file belongs to the issue (its description) or to one comment. The access to the file follows the
//! issue: a private repository's file is `NotFound` for everyone who may not read the repository
//! ([`download_attachment`](crate::attachments::download_attachment)). An issue, a pull request or a
//! comment has at most [`MAX_FILES_PER_ISSUE_PARENT`] files.

use cove_store::attachments::{self as store, Parent};
use cove_store::ids::{AttachmentId, CommentId};

use super::{IssueRef, policy, read_issue};
use crate::actor::Actor;
use crate::attachments::{
    Attachment, BeginUpload, MAX_FILES_PER_ISSUE_PARENT, Upload, UploadFor, begin_upload, is_uuid,
};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::repos::RepoRef;
use crate::repos::access::Resolver;

/// What an upload for an issue is attached to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentTarget {
    /// The issue or pull request.
    pub issue: IssueRef,
    /// A comment of it; `None`: the issue itself.
    pub comment: Option<CommentId>,
}

/// The target resolved and the actor checked for changing its content: the parent and the repository.
async fn change_target(
    ctx: &Ctx,
    actor: &Actor,
    target: &AttachmentTarget,
) -> Result<(Parent, cove_store::ids::RepoId), Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, issue, kind) = read_issue(ctx, &mut resolver, &target.issue).await?;
    let (parent, author) = match target.comment {
        Some(comment) => {
            let entry = cove_store::issues::get_entry(ctx.store().reader(), issue.id, comment)
                .await?
                .filter(|entry| entry.kind == super::kinds::COMMENT)
                .ok_or(Error::NotFound)?;
            (Parent::Comment(entry.id), entry.actor_id)
        }
        None => (Parent::Issue(issue.id), issue.author_id),
    };
    policy::change(actor, &granted, kind.unit(), author)?;
    let repo = issue.repository_id;
    Ok((parent, repo))
}

async fn existing(ctx: &Ctx, parent: Parent) -> Result<i64, Error> {
    Ok(match parent {
        Parent::Issue(id) => store::count_for_issue(ctx.store().reader(), id).await?,
        Parent::Comment(id) => store::count_for_comment(ctx.store().reader(), id).await?,
        Parent::Release(id) => store::count_for_release(ctx.store().reader(), id).await?,
    })
}

/// An upload of a file of an issue or comment in progress ([`begin_issue_attachment`]).
pub struct IssueAttachmentUpload {
    inner: Upload,
    ctx: Ctx,
    parent: Parent,
}

impl std::fmt::Debug for IssueAttachmentUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssueAttachmentUpload").finish_non_exhaustive()
    }
}

impl IssueAttachmentUpload {
    /// Adds a chunk (see [`Upload::write`]).
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.inner.write(chunk).await
    }

    /// Stops and removes what was staged.
    pub async fn abort(self) {
        self.inner.abort().await;
    }

    /// Completes the upload and attaches the file.
    ///
    /// Errors: as [`Upload::finish`]; `Conflict` [`codes::TOO_MANY_ATTACHMENTS`].
    pub async fn finish(self) -> Result<Attachment, Error> {
        let attachment = self.inner.finish().await?;
        let mut uow = self.ctx.write(&Actor::System).await?;
        store::attach(uow.tx(), attachment.id, self.parent).await?;
        uow.commit().await?;
        let row = store::get(self.ctx.store().reader(), attachment.id)
            .await?
            .ok_or(Error::Internal)?;
        Ok(row.into())
    }
}

/// Starts the upload of a file of an issue, pull request or comment.
///
/// Errors: `NotFound` (the issue, the comment or the repository may not be seen), `Unauthenticated`,
/// `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`], [`codes::TOO_MANY_ATTACHMENTS`]; `Invalid` on
/// `name`.
pub async fn begin_issue_attachment(
    ctx: &Ctx,
    actor: &Actor,
    target: AttachmentTarget,
    name: &str,
    content_type: Option<String>,
) -> Result<IssueAttachmentUpload, Error> {
    let (parent, repo) = change_target(ctx, actor, &target).await?;
    if existing(ctx, parent).await? >= i64::from(MAX_FILES_PER_ISSUE_PARENT) {
        return Err(Error::conflict(codes::TOO_MANY_ATTACHMENTS));
    }
    let inner = begin_upload(
        ctx,
        actor,
        BeginUpload {
            repo: crate::repos::RepoRef::Id(repo),
            purpose: UploadFor::Issues,
            name: name.to_owned(),
            content_type,
        },
    )
    .await?;
    Ok(IssueAttachmentUpload {
        inner,
        ctx: ctx.clone(),
        parent,
    })
}

/// Uploads a file of an issue, pull request or comment from memory.
///
/// Errors: as [`begin_issue_attachment`] and [`Upload::finish`].
pub async fn add_issue_attachment(
    ctx: &Ctx,
    actor: &Actor,
    target: AttachmentTarget,
    name: &str,
    content_type: Option<String>,
    content: &[u8],
) -> Result<Attachment, Error> {
    let mut upload = begin_issue_attachment(ctx, actor, target, name, content_type).await?;
    upload.write(content).await?;
    upload.finish().await
}

/// Attaches files the actor uploaded earlier (by their `uuid`) to an issue, pull request or comment.
/// Files that are attached already, belong to another repository or were uploaded by someone else are
/// `NotFound`, as if they did not exist.
///
/// Errors: as [`begin_issue_attachment`]; `NotFound` for a file the actor cannot use; `Invalid` on
/// `attachments` (`invalid` for a malformed name, `too_long` for more than the limit).
pub async fn attach_files(
    ctx: &Ctx,
    actor: &Actor,
    target: AttachmentTarget,
    uuids: &[String],
) -> Result<Vec<Attachment>, Error> {
    if uuids.is_empty() {
        return Ok(Vec::new());
    }
    if uuids.len() > MAX_FILES_PER_ISSUE_PARENT as usize {
        return Err(Error::invalid("attachments", codes::TOO_LONG));
    }
    if uuids.iter().any(|u| !is_uuid(u)) {
        return Err(Error::invalid("attachments", codes::INVALID));
    }
    let (parent, repo) = change_target(ctx, actor, &target).await?;
    let user = crate::repos::access::acting_user(actor).ok_or(Error::Forbidden)?;
    let mut uow = ctx.write(actor).await?;
    if store::count_for_parent_in_tx(uow.tx(), parent).await? + uuids.len() as i64
        > i64::from(MAX_FILES_PER_ISSUE_PARENT)
    {
        return Err(Error::conflict(codes::TOO_MANY_ATTACHMENTS));
    }
    let mut done = Vec::new();
    for uuid in uuids {
        let row = store::get_by_uuid(uow.tx(), uuid).await?.ok_or(Error::NotFound)?;
        let free = row.release_id.is_none() && row.issue_id.is_none() && row.comment_id.is_none();
        if !free || row.repository_id != repo || row.uploader_id != Some(user) {
            return Err(Error::NotFound);
        }
        store::attach(uow.tx(), row.id, parent).await?;
        done.push(row.id);
    }
    let mut out = Vec::new();
    for id in done {
        let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
        out.push(row.into());
    }
    uow.commit().await?;
    Ok(out)
}

/// The files of an issue and of all its comments, oldest first (at most 20 per parent are possible; the
/// list is bounded by what the parents hold).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the issue.
pub async fn list_thread_attachments(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
) -> Result<Vec<Attachment>, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (_, row, _) = read_issue(ctx, &mut resolver, &issue).await?;
    let rows = store::list_for_thread(ctx.store().reader(), row.id, 2000).await?;
    Ok(rows.into_iter().map(Attachment::from).collect())
}

/// The files of an issue itself, or of one of its comments.
///
/// Errors: as [`list_thread_attachments`]; `NotFound` for a comment of another issue.
pub async fn list_issue_attachments(
    ctx: &Ctx,
    actor: &Actor,
    target: AttachmentTarget,
) -> Result<Vec<Attachment>, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (_, row, _) = read_issue(ctx, &mut resolver, &target.issue).await?;
    let rows = match target.comment {
        Some(comment) => {
            if store::issue_of_comment(ctx.store().reader(), comment).await? != Some(row.id) {
                return Err(Error::NotFound);
            }
            store::list_for_comments(ctx.store().reader(), &[comment], MAX_FILES_PER_ISSUE_PARENT).await?
        }
        None => store::list_for_issue(ctx.store().reader(), row.id, MAX_FILES_PER_ISSUE_PARENT).await?,
    };
    Ok(rows.into_iter().map(Attachment::from).collect())
}

/// One file of an issue or comment, by id.
///
/// Errors: as [`list_issue_attachments`]; `NotFound` when the parent has no such file.
pub async fn get_issue_attachment(
    ctx: &Ctx,
    actor: &Actor,
    target: AttachmentTarget,
    id: AttachmentId,
) -> Result<Attachment, Error> {
    list_issue_attachments(ctx, actor, target)
        .await?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or(Error::NotFound)
}

/// The target a comment id of `repo` names (for interfaces that get a comment's id only, like the REST
/// API's `/issues/comments/{id}/assets`). `NotFound` when the comment is not in that repository; the
/// access is checked by the calls that use the target.
pub async fn comment_target(
    ctx: &Ctx,
    repo: cove_store::ids::RepoId,
    comment: CommentId,
) -> Result<AttachmentTarget, Error> {
    let issue = store::issue_of_comment(ctx.store().reader(), comment)
        .await?
        .ok_or(Error::NotFound)?;
    let row = cove_store::issues::get_by_id(ctx.store().reader(), issue)
        .await?
        .filter(|row| row.repository_id == repo)
        .ok_or(Error::NotFound)?;
    Ok(AttachmentTarget {
        issue: IssueRef::new(RepoRef::Id(repo), row.number),
        comment: Some(comment),
    })
}
