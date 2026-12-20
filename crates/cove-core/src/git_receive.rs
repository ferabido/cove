//! The in-process receive hooks (E06.5): what the forge decides and records around a push.
//!
//! The library's `receive-pack` calls hooks at the places where git runs hook scripts; the server never
//! runs scripts. `cove-git` turns those calls into the [`PushHooks`] trait (no ferabido types), this module
//! implements it, once per request, for the actor who pushes and the repository they push to.
//!
//! | Callback | What happens |
//! |---|---|
//! | `pre_receive` | the actor's write access is checked **again** (the access decision of [`git_auth`](crate::git_auth) was made when the request started, a push can take long): the repository must still exist and not be archived, the actor must still have write access. Then the limits of the instance and the repository ([`limits`](crate::limits): repository size, file size) and the protection rules of branches and tags ([`protection`](crate::protection)) are checked for every reference of the push, with force pushes found on the pushed objects. A refusal reaches the client as `remote: ...` and stores nothing. |
//! | | after these, the administrators' push rules ([`push_rules`](crate::push_rules)) are evaluated; no script ever runs |
//! | `post_receive` | records the push: size, whether the repository is empty and the push time; sets `HEAD` on the first push; publishes [`Event::RepositoryPushed`] with the changed references; prints the repository URL to the client. |
//!
//! # First push and the default branch
//!
//! A new repository's `HEAD` names an unborn branch (the configured default, `main`). When the first push
//! does not create that branch, `HEAD` would point nowhere and the repository would look empty. So: if
//! after the push `HEAD` is still unborn and the push created branches, `HEAD` is set to the configured
//! default branch if the push created it, else to the first branch of the push (in the order the client
//! sent them). The stored default branch follows.
//!
//! # Async inside a synchronous callback
//!
//! The callbacks run on the blocking thread of the serving lane. The async work (the database) runs with
//! `Handle::block_on` on that thread: it parks the blocking thread, never an async worker. Each step has a
//! time limit.

use std::sync::Arc;
use std::time::Duration;

use cove_git::Deadline;
use cove_git::receive::{ProcOutcome, PushContext, PushHooks, PushVerdict, RefUpdate};
use cove_store::ids::RepoId;
use cove_store::repos::{self as store, PushRecord};
use tokio::runtime::Handle;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, PushedRef, RepositoryPushed};
use crate::protection::{PushAction, refusal_of, signed_commits_rule};

use crate::repos::{self, RepoRef};

/// How long the record of who pushed a branch is kept.
const BRANCH_PUSH_KEPT: Duration = Duration::from_secs(7 * 24 * 3600);

/// The longest a callback's async work may take.
const HOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// The hooks of one push.
pub(crate) struct ReceiveHooks {
    ctx: Ctx,
    handle: Handle,
    actor: Actor,
    repository: RepoId,
}

impl ReceiveHooks {
    /// Hooks for `actor` pushing to `repository`; call from async code (it takes the current runtime).
    pub(crate) fn new(ctx: &Ctx, actor: &Actor, repository: RepoId) -> Arc<ReceiveHooks> {
        Arc::new(ReceiveHooks {
            ctx: ctx.clone(),
            handle: Handle::current(),
            actor: actor.clone(),
            repository,
        })
    }

    /// Runs async work from the blocking thread of the serving lane, with a time limit.
    fn block_on<T>(&self, work: impl std::future::Future<Output = Result<T, Error>>) -> Result<T, Error> {
        self.handle.block_on(async {
            match tokio::time::timeout(HOOK_TIMEOUT, work).await {
                Ok(result) => result,
                Err(_elapsed) => Err(Error::DeadlineExceeded),
            }
        })
    }

    /// Runs an async check that answers with the refusal text, from the blocking thread.
    fn block_on_text(
        &self,
        work: impl std::future::Future<Output = Result<(), String>>,
    ) -> Result<(), String> {
        self.handle.block_on(async {
            match tokio::time::timeout(HOOK_TIMEOUT, work).await {
                Ok(result) => result,
                Err(_elapsed) => {
                    Err("the server cannot check the file locks right now, try again".to_owned())
                }
            }
        })
    }

    /// The write access, decided again at push time (the same decision as the start of the request).
    async fn check_write(&self) -> Result<(), String> {
        match repos::repository_for_git(&self.ctx, &self.actor, RepoRef::Id(self.repository), true).await {
            Ok(_) => Ok(()),
            Err(Error::NotFound) => Err("the repository does not exist any more".to_owned()),
            Err(Error::Conflict {
                code: crate::error::codes::REPOSITORY_IS_MIRROR,
            }) => Err("the repository is a mirror and read-only".to_owned()),
            Err(Error::Conflict { .. }) => Err("the repository is archived and read-only".to_owned()),
            Err(Error::Forbidden | Error::Unauthenticated) => {
                Err("you have no write access to this repository".to_owned())
            }
            Err(e) => {
                tracing::error!(repo = %self.repository, error = %e, "cannot check write access during a push");
                Err("the server cannot check your access right now, try again".to_owned())
            }
        }
    }

    /// The limits of the instance and of the repository (E14.14): the size of the repository so far, and the
    /// files the push brings. `Err` is the text for the client.
    async fn check_limits(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) -> Result<(), String> {
        let Some(row) = store::get(self.ctx.store().reader(), self.repository)
            .await
            .map_err(|_| "the server cannot check the limits right now, try again".to_owned())?
        else {
            return Ok(());
        };
        let limits = crate::limits::PushLimits::of(&self.ctx, row.size_limit_mb);
        // Deleting references only is always fine: it is how a repository gets under its limit.
        if updates.iter().all(|u| u.new.is_none()) {
            return Ok(());
        }
        if let Some(limit) = limits.repository_bytes {
            let size = u64::try_from(row.git_size).unwrap_or(0);
            if size > limit {
                return Err(crate::limits::repository_too_large(size, limit));
            }
        }
        if let Some(limit) = limits.file_bytes {
            // Listing the objects of the repository is work: only with a limit set.
            let found = ctx
                .new_blobs_larger_than(limit, 1)
                .map_err(|_| "the server cannot check the file sizes right now, try again".to_owned())?;
            if let Some((id, size)) = found.first() {
                return Err(crate::limits::file_too_large(&id.to_string(), *size, limit));
            }
        }
        Ok(())
    }

    /// The file locks of Git LFS (E19.3): a push that changes a path somebody else has locked is refused.
    /// `Err` is the text for the client.
    async fn check_locks(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) -> Result<(), String> {
        const TRY_AGAIN: &str = "the server cannot check the file locks right now, try again";
        if !crate::lfs::has_locks(&self.ctx, self.repository)
            .await
            .map_err(|_| TRY_AGAIN.to_owned())?
        {
            return Ok(());
        }
        for update in updates {
            let Some(new) = &update.new else { continue };
            let found = ctx
                .changed_paths(update.old.as_ref(), new, 5000, 20_000)
                .map_err(|_| TRY_AGAIN.to_owned())?;
            let refused = crate::lfs::refused_paths(&self.ctx, self.repository, &self.actor, &found.paths, 5)
                .await
                .map_err(|_| TRY_AGAIN.to_owned())?;
            if let Some((path, owner)) = refused.first() {
                let more = if refused.len() > 1 {
                    format!(" (and {} more locked paths)", refused.len() - 1)
                } else {
                    String::new()
                };
                let holder = if owner.is_empty() {
                    "somebody else"
                } else {
                    owner.as_str()
                };
                return Err(format!("the path {path} is locked by {holder}{more}"));
            }
        }
        Ok(())
    }

    /// Records the push and returns the repository's clone URL; `None` when the repository is gone.
    pub(crate) async fn record(
        &self,
        updates: &[RefUpdate],
        push_options: &[String],
    ) -> Result<Option<String>, Error> {
        let id = self.repository;
        let Some(row) = store::get(self.ctx.store().reader(), id).await? else {
            return Ok(None);
        };
        let facts = self
            .ctx
            .repos()
            .facts(id.get(), Deadline::after(HOOK_TIMEOUT))
            .await
            .map_err(|e| {
                tracing::error!(repo = %id, error = %e, "cannot read the repository after a push");
                Error::Internal
            })?;

        let mut default_branch = None;
        if facts.head_unborn && !facts.empty {
            let created: Vec<&str> = updates
                .iter()
                .filter(|u| u.old.is_none() && u.new.is_some())
                .filter_map(RefUpdate::branch)
                .collect();
            let pick = created
                .iter()
                .find(|branch| **branch == row.default_branch)
                .or(created.first())
                .copied();
            if let Some(branch) = pick {
                match self
                    .ctx
                    .repos()
                    .set_default_branch(id.get(), branch, Deadline::after(HOOK_TIMEOUT))
                    .await
                {
                    Ok(()) => default_branch = Some(branch.to_owned()),
                    Err(e) => {
                        tracing::error!(repo = %id, error = %e, "cannot set the default branch after a push");
                    }
                }
            }
        }

        let mut uow = self.ctx.write(&self.actor).await?;
        let now = uow.now();
        store::record_push(
            uow.tx(),
            id,
            &PushRecord {
                is_empty: facts.empty,
                git_size: i64::try_from(facts.size_bytes).unwrap_or(i64::MAX),
                default_branch: default_branch.as_deref().filter(|b| *b != row.default_branch),
                now,
            },
        )
        .await?;
        // Who pushed which branch (E11.22): the banner on the repository page reads it.
        for update in updates {
            let Some(branch) = update.branch() else { continue };
            match (&update.new, self.actor.user_id()) {
                (Some(commit), Some(user)) => {
                    cove_store::pull_marks::record_branch_push(
                        uow.tx(),
                        id,
                        user,
                        branch,
                        &commit.to_string(),
                        now,
                    )
                    .await?;
                }
                (None, _) => cove_store::pull_marks::forget_branch(uow.tx(), id, branch).await?,
                _ => {}
            }
        }
        if let Some(before) = now.checked_sub(BRANCH_PUSH_KEPT) {
            cove_store::pull_marks::prune_branch_pushes(uow.tx(), id, before).await?;
        }
        let refs: Vec<PushedRef> = updates
            .iter()
            .map(|u| {
                PushedRef::new(
                    &u.name,
                    u.old.as_ref().map(ToString::to_string),
                    u.new.as_ref().map(ToString::to_string),
                )
            })
            .collect();
        let changed = refs.clone();
        uow.publish(Event::RepositoryPushed(RepositoryPushed::new(
            id,
            row.owner_id,
            &row.name,
            refs,
            default_branch,
            push_options.to_vec(),
        )));
        // The push mirrors of the repository copy the change (E18.3).
        crate::mirrors::push::queue_after_push(&mut uow, id).await?;
        uow.commit().await?;
        // Pull requests follow the branches that moved (E11.1). Failures are logged inside.
        crate::pulls::track_push(&self.ctx, &self.actor, id, &changed).await;
        Ok(Some(format!(
            "{}/{}/{}.git",
            self.ctx.base_url(),
            row.owner_name,
            row.name
        )))
    }
}

impl ReceiveHooks {
    /// The text that refuses the update when a new commit has no verified signature (E20.7).
    fn check_signatures(
        &self,
        push: &PushContext<'_>,
        update: &RefUpdate,
        new: &cove_git::ObjectId,
        pattern: &str,
    ) -> Option<String> {
        const MOST: usize = 200;
        let refuse = |why: String| {
            Some(format!(
                "{} is protected by the rule '{pattern}': {why} ({})",
                update.name,
                crate::error::codes::SIGNED_COMMITS_REQUIRED
            ))
        };
        let (commits, truncated) = match push.new_commit_signatures(update.old.as_ref(), new, MOST) {
            Ok(found) => found,
            Err(e) => {
                tracing::error!(repo = %self.repository, error = %e, "cannot read the pushed commits");
                return Some("the server cannot check the signatures right now, try again".to_owned());
            }
        };
        let results = match self.block_on(crate::signing::verify_signed_objects(&self.ctx, &commits)) {
            Ok(r) => r,
            Err(_) => return Some("the server cannot check the signatures right now, try again".to_owned()),
        };
        if let Some(bad) = results.iter().find(|r| !r.is_verified()) {
            let short: String = bad.object.chars().take(10).collect();
            return refuse(format!(
                "commit {short} has no verified signature ({})",
                bad.reason
            ));
        }
        if truncated {
            return refuse(format!("the push has more than {MOST} new commits to verify"));
        }
        None
    }
}

impl PushHooks for ReceiveHooks {
    fn pre_receive(&self, push: &PushContext<'_>, updates: &[RefUpdate]) -> PushVerdict {
        if let Err(text) = self.handle.block_on(self.check_write()) {
            // No write access to the repository: the push may still be a maintainer's change of the head
            // branch of a pull request (E11.32), and then of nothing else.
            let branches = self
                .block_on(crate::pulls::maintainer_branches(
                    &self.ctx,
                    &self.actor,
                    self.repository,
                ))
                .unwrap_or_default();
            if branches.is_empty() {
                return PushVerdict::Refuse(text);
            }
            for update in updates {
                let allowed = update.old.is_some()
                    && update.new.is_some()
                    && update
                        .name
                        .strip_prefix("refs/heads/")
                        .is_some_and(|b| branches.iter().any(|x| x == b))
                    && update
                        .old
                        .as_ref()
                        .zip(update.new.as_ref())
                        .is_some_and(|(old, new)| push.is_ancestor(old, new));
                if !allowed {
                    return PushVerdict::Refuse(
                        "you may only add commits to the head branch of a pull request that allows maintainer edits"
                            .to_owned(),
                    );
                }
            }
        }
        // The limits of E14.14 look at the pushed objects, which are still in quarantine.
        if let Err(text) = self.handle.block_on(self.check_limits(push, updates)) {
            return PushVerdict::Refuse(text);
        }
        // The file locks of Git LFS (E19.3).
        if let Err(text) = self.block_on_text(self.check_locks(push, updates)) {
            return PushVerdict::Refuse(text);
        }
        // The protection rules of branches and tags (E11.16).
        for update in updates {
            let action = match (&update.old, &update.new) {
                (None, Some(_)) => PushAction::Create,
                (Some(_), None) => PushAction::Delete,
                (Some(old), Some(new)) => {
                    if push.is_ancestor(old, new) {
                        PushAction::Update
                    } else {
                        PushAction::ForceUpdate
                    }
                }
                (None, None) => continue,
            };
            match self.block_on(refusal_of(
                &self.ctx,
                &self.actor,
                self.repository,
                &update.name,
                action,
            )) {
                Ok(None) => {}
                Ok(Some(refusal)) => return PushVerdict::Refuse(refusal.sentence(&update.name)),
                Err(Error::NotFound) => {
                    return PushVerdict::Refuse("the repository does not exist any more".to_owned());
                }
                Err(Error::Forbidden | Error::Unauthenticated) => {
                    return PushVerdict::Refuse("you have no write access to this repository".to_owned());
                }
                Err(e) => {
                    tracing::error!(repo = %self.repository, error = %e, "cannot check the protection rules during a push");
                    return PushVerdict::Refuse(
                        "the server cannot check the protection rules right now, try again".to_owned(),
                    );
                }
            }
        }
        // Rules that require signed commits (E20.7): every new commit needs a verified signature.
        for update in updates {
            let Some(new) = &update.new else { continue };
            match self.block_on(signed_commits_rule(
                &self.ctx,
                &self.actor,
                self.repository,
                &update.name,
            )) {
                Ok(None) => continue,
                Ok(Some(pattern)) => {
                    if let Some(text) = self.check_signatures(push, update, new, &pattern) {
                        return PushVerdict::Refuse(text);
                    }
                }
                Err(_) => {
                    return PushVerdict::Refuse(
                        "the server cannot check the protection rules right now, try again".to_owned(),
                    );
                }
            }
        }
        // The administrators' push rules (E06.13), declarative and in-process, after the built-in checks.
        for update in updates {
            let action = match (&update.old, &update.new) {
                (None, Some(_)) => PushAction::Create,
                (Some(_), None) => PushAction::Delete,
                (Some(old), Some(new)) if push.is_ancestor(old, new) => PushAction::Update,
                (Some(_), Some(_)) => PushAction::ForceUpdate,
                (None, None) => continue,
            };
            match self.block_on(crate::push_rules::refusal_of(
                &self.ctx,
                self.repository,
                &update.name,
                action,
                push.push_options,
            )) {
                Ok(None) => {}
                Ok(Some(text)) => return PushVerdict::Refuse(text),
                Err(e) => {
                    tracing::error!(repo = %self.repository, error = %e, "cannot check the push rules during a push");
                    return PushVerdict::Refuse(
                        "the server cannot check the push rules right now, try again".to_owned(),
                    );
                }
            }
        }
        PushVerdict::Accept
    }

    fn has_proc_receive(&self) -> bool {
        true
    }

    /// The AGit flow (E02.15): a command on `refs/for/<target>` opens or updates a pull request; see
    /// [`crate::pulls`]. Whatever is not below `refs/for/` is not asked about.
    fn proc_receive(&self, ctx: &PushContext<'_>, commands: &[RefUpdate]) -> Vec<ProcOutcome> {
        commands
            .iter()
            .map(|command| {
                let answer = self.handle.block_on(crate::pulls::agit_receive(
                    &self.ctx,
                    &self.actor,
                    self.repository,
                    command,
                    ctx.push_options,
                ));
                for line in &answer.lines {
                    ctx.message(line);
                }
                answer.outcome
            })
            .collect()
    }

    fn post_receive(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) {
        // A small push leaves loose objects; a job packs them once there are many (E24.9).
        let _ = self.block_on(async {
            crate::maintenance::queue_auto_pack(&self.ctx, self.repository).await;
            Ok(())
        });
        match self.block_on(self.record(updates, ctx.push_options)) {
            Ok(Some(url)) => {
                ctx.message(&format!("repository: {url}"));
                // The way to open a pull request for the branches just pushed (E11.2).
                let refs: Vec<PushedRef> = updates
                    .iter()
                    .map(|u| {
                        PushedRef::new(
                            &u.name,
                            u.old.as_ref().map(ToString::to_string),
                            u.new.as_ref().map(ToString::to_string),
                        )
                    })
                    .collect();
                let lines = self
                    .block_on(async { Ok(crate::pulls::push_hints(&self.ctx, self.repository, &refs).await) })
                    .unwrap_or_default();
                for line in lines {
                    ctx.message(&line);
                }
            }
            // Deleted while the push ran: nothing to record.
            Ok(None) => {}
            Err(e) => {
                tracing::error!(repo = %self.repository, error = %e, "cannot record a push");
                ctx.message("the push is stored, but the server could not record it");
            }
        }
    }
}
