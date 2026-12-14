//! The history of edited content (E10.20): the versions of an issue body or a comment are kept by
//! `update_issue` and `edit_comment` and read with [`super::list_content_versions`]; here one version is
//! deleted from it. Ported from Gitea (MIT), routers/web/repo/issue_content_history.go
//! (`SoftDeleteContentHistory`): the author of the content or an admin of the repository may; the newest
//! version is the current text and stays. Gitea soft-deletes, this deletes the row.

use cove_store::ids::CommentId;
use cove_store::issues as store;

use super::{IssueRef, load_comment_row, load_issue, policy};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::repos::access;

/// Deletes one version from the history of an issue body (`comment` `None`) or of a comment (E10.20): the
/// author of the content or an admin of the repository (Gitea's rule). The newest version is the current
/// text and stays. Deleting a version changes neither the content nor `edited_at`.
///
/// Errors: `NotFound` (the issue, the comment or the version), `Unauthenticated`, `Forbidden`;
/// `Conflict` [`codes::REPOSITORY_ARCHIVED`], [`codes::CURRENT_VERSION`].
pub async fn delete_content_version(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    comment: Option<CommentId>,
    version: i64,
) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    let author = match comment {
        Some(comment) => load_comment_row(&mut uow, row.id, comment).await?.actor_id,
        None => row.author_id,
    };
    policy::delete_version(actor, &granted, kind.unit(), author)?;
    if store::newest_version(uow.tx(), row.id, comment).await? == Some(version) {
        return Err(Error::conflict(codes::CURRENT_VERSION));
    }
    if !store::delete_version(uow.tx(), row.id, comment, version).await? {
        return Err(Error::NotFound);
    }
    uow.commit().await?;
    Ok(())
}
