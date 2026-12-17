//! Maintainer edits (E11.32; docs/dev/pulls.md): people with write access to the **base** repository of an open
//! pull request from a fork may change its head branch in the fork, when the author allows it
//! (`allow_maintainer_edits`, on by default, migration 0138).
//!
//! What it grants is narrow: the **head branch of such a pull request**, nothing else of the fork. A user with
//! no write access to the fork may then
//!
//! - commit to that branch through the commit service ([`crate::code_write::commit_files`], so the web editor,
//!   suggestions and conflict resolution as well) and
//! - push to it with git (an update that is no force push, no create, no delete, of exactly that branch;
//!   the protection rules of the fork apply as for anybody).
//!
//! The grant ends with the pull request (merged, closed, head branch deleted) and when the author switches
//! it off ([`set_maintainer_edits`]). A pull request inside one repository has no such grant.

use cove_store::pulls as store;

use crate::RepoId;
use crate::actor::Actor;
use crate::code_write::authorize_write;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, IssueChange, IssueEdited};
use crate::issues::{self, IssueKind, IssueRef};
use crate::repos::{self, RepoRef, access};

use super::{PullRequest, codes as pull_codes};

/// The branches of the repository `head_repo` the actor may change as a maintainer of a pull request: the
/// head branches of open pull requests from it that allow maintainer edits and whose base repository the
/// actor may write to. Empty for an actor without a user.
pub(crate) async fn maintainer_branches(
    ctx: &Ctx,
    actor: &Actor,
    head_repo: RepoId,
) -> Result<Vec<String>, Error> {
    if actor.user_id().is_none() {
        return Ok(Vec::new());
    }
    let targets = store::maintainer_edit_targets(ctx.store().reader(), head_repo).await?;
    let mut allowed_bases: Vec<(RepoId, bool)> = Vec::new();
    let mut branches = Vec::new();
    for (base, branch) in targets {
        let ok = match allowed_bases.iter().find(|(id, _)| *id == base) {
            Some((_, ok)) => *ok,
            None => {
                let ok = repos::repository_for_git(ctx, actor, RepoRef::Id(base), true)
                    .await
                    .is_ok();
                allowed_bases.push((base, ok));
                ok
            }
        };
        if ok && !branches.contains(&branch) {
            branches.push(branch);
        }
    }
    Ok(branches)
}

/// Whether the actor may change `branch` of `head_repo` as a maintainer.
pub(crate) async fn may_edit_branch(ctx: &Ctx, actor: &Actor, head_repo: RepoId, branch: &str) -> bool {
    maintainer_branches(ctx, actor, head_repo)
        .await
        .is_ok_and(|branches| branches.iter().any(|b| b == branch))
}

/// Allows or forbids maintainer edits on a pull request from another repository. The author may, and so may
/// whoever writes to the head repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `cross_repository_only` for a pull request
/// inside one repository, `not_open`.
pub async fn set_maintainer_edits(
    ctx: &Ctx,
    actor: &Actor,
    pull: IssueRef,
    allow: bool,
) -> Result<PullRequest, Error> {
    let current = super::get_pull_request(ctx, actor, pull.clone()).await?;
    let Some(head) = current.head_repository.as_ref() else {
        return Err(Error::conflict(pull_codes::SAME_REPOSITORY));
    };
    if current.pull_state != super::PullState::Open {
        return Err(Error::conflict(pull_codes::NOT_OPEN));
    }
    let is_author = actor
        .user_id()
        .is_some_and(|user| current.issue.author.as_ref().is_some_and(|a| a.id == user));
    if !is_author {
        match head.id {
            Some(id) => {
                authorize_write(ctx, actor, RepoRef::Id(id)).await?;
            }
            None => return Err(Error::Forbidden),
        }
    }
    if current.allow_maintainer_edits == allow {
        return Ok(current);
    }
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, kind) = issues::load_issue(&mut uow, &mut resolver, &pull).await?;
    if kind != IssueKind::PullRequest {
        return Err(Error::NotFound);
    }
    let now = uow.now();
    store::set_allow_maintainer_edits(uow.tx(), row.id, allow, now).await?;
    uow.publish(Event::IssueEdited(IssueEdited::new(
        IssueChange::new(row.repository_id, row.id, row.number),
        vec!["maintainer_edits"],
    )));
    uow.commit().await?;
    super::get_pull_request(ctx, actor, pull).await
}
