//! Git access to a wiki (E17.1): `owner/repo.wiki.git` over HTTP and SSH, with the permissions of the
//! wiki unit, and the in-process hooks of a push to it.
//!
//! The name `repo.wiki` can never be a repository (the suffix is reserved), so the transports need no
//! new route: [`git_auth`](crate::git_auth) sees the suffix and decides on the wiki unit of `repo`
//! instead of the code unit. Fetching a wiki that was never written is `NotFound`; the first push creates
//! the repository.
//!
//! | Callback | What happens |
//! |---|---|
//! | `pre_receive` | write access to the wiki unit is checked again (a push can take long); the repository must still exist and not be archived |
//! | `post_receive` | `HEAD` is pointed at the pushed branch when the wiki had none; [`Event::WikiChanged`] is published |
//!
//! There are no branch protection rules and no size limits for a wiki besides the size limit of one
//! push.

use std::sync::Arc;
use std::time::Duration;

use cove_git::Deadline;
use cove_git::receive::{PushContext, PushHooks, PushVerdict, RefUpdate};
use cove_store::ids::RepoId;
use tokio::runtime::Handle;

use super::{DEFAULT_BRANCH, key};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::WikiChangeKind;
use crate::git_auth::{GitAccess, GitNeed};
use crate::repos::{self, RepoRef};

const HOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// The repository a wiki clone address names: `Some("repo")` for the name `repo.wiki` (the `.git` is
/// already cut off).
pub fn wiki_repo_name(name: &str) -> Option<&str> {
    name.strip_suffix(".wiki").filter(|base| !base.is_empty())
}

/// The access decision for the wiki of `repo` (a name or an id), for an authenticated actor: the wiki
/// unit, read for a fetch and write for a push.
///
/// Errors: as [`git_auth::authorize`](crate::git_auth::authorize); a fetch of a wiki without a
/// repository is `NotFound`.
pub async fn access(ctx: &Ctx, actor: &Actor, repo: RepoRef, need: GitNeed) -> Result<GitAccess, Error> {
    let write = need == GitNeed::Push;
    let repository = repos::repository_for_wiki(ctx, actor, repo, write).await?;
    if write {
        super::write::ensure_wiki(ctx, repository.id).await?;
    } else if !ctx.repos().exists(key(repository.id)) {
        return Err(Error::NotFound);
    }
    Ok(GitAccess {
        actor: actor.clone(),
        repository,
        wiki: true,
    })
}

/// The hooks of one push to a wiki.
pub(crate) struct WikiReceiveHooks {
    ctx: Ctx,
    handle: Handle,
    actor: Actor,
    repository: RepoId,
}

impl WikiReceiveHooks {
    /// Hooks for `actor` pushing to the wiki of `repository`; call from async code.
    pub(crate) fn new(ctx: &Ctx, actor: &Actor, repository: RepoId) -> Arc<WikiReceiveHooks> {
        Arc::new(WikiReceiveHooks {
            ctx: ctx.clone(),
            handle: Handle::current(),
            actor: actor.clone(),
            repository,
        })
    }

    fn block_on<T>(&self, work: impl std::future::Future<Output = T>) -> Result<T, Error> {
        self.handle.block_on(async {
            tokio::time::timeout(HOOK_TIMEOUT, work)
                .await
                .map_err(|_| Error::DeadlineExceeded)
        })
    }

    async fn check_write(&self) -> Result<(), String> {
        match repos::repository_for_wiki(&self.ctx, &self.actor, RepoRef::Id(self.repository), true).await {
            Ok(_) => Ok(()),
            Err(Error::NotFound) => Err("the repository does not exist any more".to_owned()),
            Err(Error::Conflict { .. }) => Err("the repository is archived and read-only".to_owned()),
            Err(Error::Forbidden | Error::Unauthenticated) => {
                Err("you have no write access to this wiki".to_owned())
            }
            Err(e) => {
                tracing::error!(repo = %self.repository, error = %e, "cannot check write access during a wiki push");
                Err("the server cannot check your access right now, try again".to_owned())
            }
        }
    }

    async fn record(&self, updates: &[RefUpdate]) -> Result<(), Error> {
        let id = self.repository;
        let facts = self
            .ctx
            .repos()
            .facts(key(id), Deadline::after(HOOK_TIMEOUT))
            .await
            .map_err(|e| super::git_error(id, "read a wiki after a push", e))?;
        if facts.head_unborn && !facts.empty {
            let created: Vec<&str> = updates
                .iter()
                .filter(|u| u.old.is_none() && u.new.is_some())
                .filter_map(RefUpdate::branch)
                .collect();
            let pick = created
                .iter()
                .find(|b| **b == DEFAULT_BRANCH || **b == "master")
                .or(created.first())
                .copied();
            if let Some(branch) = pick
                && let Err(e) = self
                    .ctx
                    .repos()
                    .set_default_branch(key(id), branch, Deadline::after(HOOK_TIMEOUT))
                    .await
            {
                tracing::error!(repo = %id, error = %e, "cannot set the branch of a pushed wiki");
            }
        }
        let tip = updates
            .iter()
            .rev()
            .find_map(|u| u.new.as_ref().map(ToString::to_string));
        super::write::publish(
            &self.ctx,
            &self.actor,
            id,
            WikiChangeKind::Pushed,
            None,
            None,
            tip.as_deref(),
        )
        .await;
        Ok(())
    }
}

impl PushHooks for WikiReceiveHooks {
    fn pre_receive(&self, _push: &PushContext<'_>, _updates: &[RefUpdate]) -> PushVerdict {
        match self.handle.block_on(self.check_write()) {
            Ok(()) => PushVerdict::Accept,
            Err(text) => PushVerdict::Refuse(text),
        }
    }

    fn post_receive(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) {
        match self.block_on(self.record(updates)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) | Err(e) => {
                tracing::error!(repo = %self.repository, error = %e, "cannot record a wiki push");
                ctx.message("the push is stored, but the server could not record it");
            }
        }
    }
}
