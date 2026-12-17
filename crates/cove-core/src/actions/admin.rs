//! Actions administration (E22.11): Actions as a unit of a repository, single workflows switched off, the
//! list of a repository's workflows and the usage overview.
//!
//! | Function | Who may |
//! |---|---|
//! | [`set_repository_enabled`], [`set_workflow_disabled`] | those who may change the repository's settings |
//! | [`list_workflows`], [`repository_usage`] | those who may read the repository |
//! | [`instance_usage`] | administrators |
//!
//! Runners and their registration tokens per scope are in [`super::runners`], secrets and variables in
//! [`super::secrets`], retention and limits in [`super::settings`].
//!
//! With Actions off for a repository no run starts for it (push, pull request, schedule, dispatch, rerun),
//! the Actions tab is gone and its pages answer 404. Runs that exist stay readable once Actions are on again
//! (and runs that already run finish).

use cove_store::actions::admin as store;
use cove_store::ids::RepoId;
use serde::Serialize;

use super::discover;
use super::workflow::Workflow;
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, RepositoryUpdated};
use crate::instance::administer;
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// A workflow file of the default branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorkflowInfo {
    /// The path from the root of the repository.
    pub file: String,
    /// The name (`name:` of the file, else the file name).
    pub name: String,
    /// The events that start it.
    pub events: Vec<String>,
    /// It has `workflow_dispatch`: it can be started by hand.
    pub dispatchable: bool,
    /// It is switched off.
    pub disabled: bool,
    /// What is wrong with the file, when it cannot be used.
    pub problem: Option<String>,
}

/// What a repository uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    /// Runs stored.
    pub runs: i64,
    /// Runs not yet finished.
    pub runs_open: i64,
    /// Artifacts kept.
    pub artifacts: i64,
    /// Bytes of artifacts.
    pub artifact_bytes: i64,
    /// Cache entries kept.
    pub caches: i64,
    /// Bytes of cache.
    pub cache_bytes: i64,
}

/// The repositories that use the most, with what they use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepositoryUse {
    /// The repository as `owner/name`.
    pub repository: String,
    /// Bytes of artifacts.
    pub artifact_bytes: i64,
    /// Bytes of cache.
    pub cache_bytes: i64,
}

/// The usage of the instance and its biggest users.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InstanceUsage {
    /// The totals.
    pub total: Usage,
    /// The repositories that use the most.
    pub top: Vec<RepositoryUse>,
}

/// Whether Actions run in the repository.
pub async fn is_enabled(ctx: &Ctx, repository: RepoId) -> Result<bool, Error> {
    Ok(cove_store::repos::get(ctx.store().reader(), repository)
        .await?
        .ok_or(Error::NotFound)?
        .actions_enabled)
}

/// Switches Actions on or off for a repository. Publishes `RepositoryUpdated` with `actions_enabled`.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn set_repository_enabled(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    enabled: bool,
) -> Result<bool, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let row = granted.into_row();
    if row.actions_enabled == enabled {
        return Ok(enabled);
    }
    let now = uow.now();
    store::set_enabled(uow.tx(), row.id, enabled, now).await?;
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        row.id,
        row.owner_id,
        row.name,
        None,
        vec!["actions_enabled"],
    )));
    uow.commit().await?;
    Ok(enabled)
}

/// Switches a workflow file off or on. The file need not exist (a file removed from the branch can still be
/// switched on again).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `workflow` (`invalid`).
pub async fn set_workflow_disabled(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    file: &str,
    disabled: bool,
) -> Result<(), Error> {
    if file.is_empty() || file.len() > 255 || file.contains('\0') {
        return Err(Error::invalid("workflow", "invalid"));
    }
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::SETTINGS)
        .await?;
    let id = granted.row().id;
    let mut tx = ctx.store().write().await?;
    store::set_workflow_disabled(&mut tx, id, file, disabled).await?;
    tx.commit().await?;
    Ok(())
}

/// The workflows of the default branch with their events and whether they are switched off.
///
/// Errors: `NotFound`, `Unauthenticated`.
pub async fn list_workflows(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Vec<WorkflowInfo>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let row = granted.into_row();
    let disabled = store::disabled_workflows(ctx.store().reader(), row.id).await?;
    let Ok(head) = crate::code::resolve_revision(
        ctx,
        &Actor::System,
        RepoRef::Id(row.id),
        Some(&row.default_branch),
    )
    .await
    else {
        return Ok(Vec::new());
    };
    let files = discover::read_workflow_files(ctx, row.id, &head.commit).await?;
    Ok(files
        .iter()
        .map(|file| {
            let is_disabled = disabled.contains(&file.path);
            match Workflow::parse(&file.path, &file.content) {
                Ok(workflow) => WorkflowInfo {
                    file: file.path.clone(),
                    name: workflow.name.clone(),
                    events: workflow.triggers.iter().map(|t| t.name.clone()).collect(),
                    dispatchable: workflow.dispatch_trigger().is_some(),
                    disabled: is_disabled,
                    problem: None,
                },
                Err(error) => WorkflowInfo {
                    file: file.path.clone(),
                    name: file.path.rsplit('/').next().unwrap_or(&file.path).to_owned(),
                    events: Vec::new(),
                    dispatchable: false,
                    disabled: is_disabled,
                    problem: Some(error.to_string()),
                },
            }
        })
        .collect())
}

/// The workflow files switched off in a repository (no permission check: for the planner).
pub(crate) async fn disabled_files(ctx: &Ctx, repository: RepoId) -> Result<Vec<String>, Error> {
    Ok(store::disabled_workflows(ctx.store().reader(), repository).await?)
}

async fn usage_of(ctx: &Ctx, repository: Option<RepoId>) -> Result<Usage, Error> {
    let db = ctx.store().reader();
    let (runs, runs_open) = store::run_counts(db, repository).await?;
    let (artifacts, artifact_bytes) = cove_store::actions::artifacts::usage(db, repository).await?;
    let (caches, cache_bytes) = cove_store::actions::caches::usage(db, repository).await?;
    Ok(Usage {
        runs,
        runs_open,
        artifacts,
        artifact_bytes,
        caches,
        cache_bytes,
    })
}

/// What a repository uses.
///
/// Errors: `NotFound`, `Unauthenticated`.
pub async fn repository_usage(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Usage, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    usage_of(ctx, Some(granted.row().id)).await
}

/// What the instance uses and the ten repositories that use the most (administrators).
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn instance_usage(ctx: &Ctx, actor: &Actor) -> Result<InstanceUsage, Error> {
    administer(actor, Access::Read)?;
    let total = usage_of(ctx, None).await?;
    let mut top = Vec::new();
    for (id, artifact_bytes, cache_bytes) in store::top_usage(ctx.store().reader(), 10).await? {
        if artifact_bytes + cache_bytes == 0 {
            continue;
        }
        if let Some(row) = cove_store::repos::get(ctx.store().reader(), id).await? {
            top.push(RepositoryUse {
                repository: format!("{}/{}", row.owner_name, row.name),
                artifact_bytes,
                cache_bytes,
            });
        }
    }
    Ok(InstanceUsage { total, top })
}

/// A scope as an interface names it: by name, not by id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeRef {
    /// The whole instance.
    Instance,
    /// A user or organization, by name.
    Owner(String),
    /// A repository.
    Repository(RepoRef),
}

/// Turns a scope given by name into the scope the services take. Permissions are checked by the service
/// that is called with it; what the actor may not see is `NotFound`.
///
/// Errors: `NotFound`, `Unauthenticated`.
pub async fn resolve_scope(ctx: &Ctx, actor: &Actor, scope: ScopeRef) -> Result<super::RunnerScope, Error> {
    match scope {
        ScopeRef::Instance => Ok(super::RunnerScope::Instance),
        ScopeRef::Owner(name) => {
            let row = cove_store::users::get_owner_by_lower_name(ctx.store().reader(), &name.to_lowercase())
                .await?
                .ok_or(Error::NotFound)?;
            Ok(super::RunnerScope::Owner { owner: row.id })
        }
        ScopeRef::Repository(repo) => {
            let mut resolver = access::Resolver::new(ctx, actor);
            let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
            let granted = resolver
                .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
                .await?;
            Ok(super::RunnerScope::Repository {
                repository: granted.row().id,
            })
        }
    }
}
