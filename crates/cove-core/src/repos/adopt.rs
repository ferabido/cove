//! Adopting existing repositories (E18.4): bare repositories that already lie on the server's disk become
//! repositories of the forge, in place of a clone and a push through the network.
//!
//! # Rules
//!
//! - Only an administrator of the instance (or the command line, which acts as `System`) may adopt: the
//!   service reads directories of the server's file system.
//! - The source is **one bare repository**, or a **directory tree** in the layout of Gitea and GitHub
//!   Enterprise (`<root>/<owner>/<name>.git`, or flat `<root>/<name>.git` with `owner` given). A directory that
//!   is not a bare repository is skipped and reported, never entered.
//! - Three modes: `move` (the directory is renamed into the forge's storage, the source is gone), `copy` (a
//!   copy, the source stays) and `hardlink` (the files are linked, same file system, the content exists
//!   once). A source with symbolic links is refused; a source inside the server's data directory is refused.
//! - **Name clashes.** A name that is taken is not adopted and nothing of its source is touched (the check
//!   comes before the first byte moves); for a single repository this is `Conflict name_taken`, in a tree it
//!   is an entry of the report.
//! - Adopted repositories are private unless `visibility` says otherwise. The default branch is the branch
//!   `HEAD` points at; the object format (SHA-1 or SHA-256) is taken from the repository.

use std::path::{Path, PathBuf};

use cove_store::repos::{self as store, NewRepo, PushRecord};
use serde::{Deserialize, Serialize};

use super::access::{self, NewOwner};
use super::{GIT_TIMEOUT, ObjectFormat, Repository, Visibility, load_owner, output, rules};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, RepositoryCreated};
use crate::users::UserRef;

/// How the files come over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptMode {
    /// Rename the directory; the source is gone.
    #[default]
    Move,
    /// Copy; the source stays.
    Copy,
    /// Link the files; the source stays, the content exists once.
    Hardlink,
}

impl AdoptMode {
    fn to_git(self) -> cove_git::AdoptMode {
        match self {
            Self::Move => cove_git::AdoptMode::Move,
            Self::Copy => cove_git::AdoptMode::Copy,
            Self::Hardlink => cove_git::AdoptMode::Hardlink,
        }
    }
}

/// Input of [`adopt_repositories`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AdoptRepositories {
    /// The directory on the server: one bare repository, or (with `tree`) a tree of them.
    pub source: String,
    /// Read `source` as a tree: `<owner>/<name>.git` below it, or `<name>.git` when `owner` is given.
    #[serde(default)]
    pub tree: bool,
    /// The owner of a single repository, or of the flat entries of a tree; a user or organization.
    #[serde(default)]
    pub owner: Option<UserRef>,
    /// For a single repository: its name; the directory's name without `.git` when omitted.
    #[serde(default)]
    pub name: Option<String>,
    /// How the files come over.
    #[serde(default)]
    pub mode: AdoptMode,
    /// Public, internal or private (default private).
    #[serde(default)]
    pub visibility: Visibility,
}

/// A directory that was not adopted, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AdoptSkipped {
    /// The directory.
    pub path: String,
    /// The reason in a few words.
    pub reason: String,
}

/// What [`adopt_repositories`] did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AdoptReport {
    /// The repositories now in the forge, as the actor sees them.
    pub adopted: Vec<Repository>,
    /// What was left alone.
    pub skipped: Vec<AdoptSkipped>,
}

/// The most repositories one tree may hold.
pub const ADOPT_TREE_MAX: usize = 10_000;

/// Adopts a bare repository or a tree of them.
///
/// Errors: `Unauthenticated`, `Forbidden` (not an administrator); `Invalid` on `source` (`required`,
/// `invalid`, `unknown`), `owner` (`unknown`, `required`), `name`; for a single repository `Conflict`
/// `name_taken` and `Invalid { source }` when it is no bare repository.
pub async fn adopt_repositories(
    ctx: &Ctx,
    actor: &Actor,
    input: AdoptRepositories,
) -> Result<AdoptReport, Error> {
    crate::instance::administer(actor, Access::Write)?;
    let mut v = Validation::new();
    if input.source.trim().is_empty() {
        v.check("source", Err(codes::REQUIRED));
    }
    if input.tree && input.name.is_some() {
        v.check("name", Err(codes::INVALID));
    }
    if let Some(name) = &input.name {
        v.check("name", rules::check_name(name));
    }
    v.finish()?;
    let root = PathBuf::from(input.source.trim());
    if !root.is_dir() {
        return Err(Error::invalid("source", codes::UNKNOWN));
    }
    let mut report = AdoptReport {
        adopted: Vec::new(),
        skipped: Vec::new(),
    };
    if !input.tree {
        let name = match &input.name {
            Some(name) => name.clone(),
            None => name_of(&root).ok_or_else(|| Error::invalid("name", codes::REQUIRED))?,
        };
        let owner = input
            .owner
            .clone()
            .or_else(|| actor.user_id().map(UserRef::Id))
            .ok_or_else(|| Error::invalid("owner", codes::REQUIRED))?;
        match adopt_one(ctx, actor, &owner, &name, &root, &input).await {
            Ok(repo) => report.adopted.push(repo),
            Err(Error::Invalid { .. }) => return Err(Error::invalid("source", codes::INVALID)),
            Err(e) => return Err(e),
        }
        return Ok(report);
    }
    // A tree: the candidates are collected first (bounded), then adopted one at a time.
    let mut candidates: Vec<(Option<String>, String, PathBuf)> = Vec::new();
    collect(&root, &mut candidates, &mut report, input.owner.is_some())?;
    for (owner_dir, name, path) in candidates {
        let owner = match (&owner_dir, &input.owner) {
            (Some(dir), _) => UserRef::Name(dir.clone()),
            (None, Some(owner)) => owner.clone(),
            (None, None) => {
                report
                    .skipped
                    .push(skip(&path, "no owner (name the owner or use <owner>/<name>.git)"));
                continue;
            }
        };
        match adopt_one(ctx, actor, &owner, &name, &path, &input).await {
            Ok(repo) => report.adopted.push(repo),
            Err(Error::Conflict { code }) if code == codes::NAME_TAKEN => {
                report.skipped.push(skip(&path, "the name is taken"));
            }
            Err(Error::Invalid { .. }) => report
                .skipped
                .push(skip(&path, "the owner is unknown or the name is not valid")),
            Err(Error::Internal) => return Err(Error::Internal),
            Err(e) => report.skipped.push(skip(&path, &format!("refused ({e})"))),
        }
    }
    Ok(report)
}

fn skip(path: &Path, reason: &str) -> AdoptSkipped {
    AdoptSkipped {
        path: path.display().to_string(),
        reason: reason.to_owned(),
    }
}

fn name_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    Some(name.strip_suffix(".git").unwrap_or(name).to_owned())
}

fn is_bare_repository(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

/// The `<owner>/<name>.git` (or flat `<name>.git`) directories below `root`, in name order.
fn collect(
    root: &Path,
    out: &mut Vec<(Option<String>, String, PathBuf)>,
    report: &mut AdoptReport,
    flat_allowed: bool,
) -> Result<(), Error> {
    let mut level: Vec<PathBuf> = read_dirs(root)?;
    level.sort();
    for entry in level {
        if out.len() >= ADOPT_TREE_MAX {
            report
                .skipped
                .push(skip(&entry, "too many repositories in the tree"));
            break;
        }
        let Some(file) = entry.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if let Some(name) = file.strip_suffix(".git") {
            if is_bare_repository(&entry) && flat_allowed {
                out.push((None, name.to_owned(), entry));
            } else {
                report
                    .skipped
                    .push(skip(&entry, "a repository without an owner directory"));
            }
            continue;
        }
        let mut inner = read_dirs(&entry)?;
        inner.sort();
        for repo in inner {
            let Some(rname) = repo
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".git"))
            else {
                report.skipped.push(skip(&repo, "not a bare repository"));
                continue;
            };
            if is_bare_repository(&repo) {
                out.push((Some(file.clone()), rname.to_owned(), repo));
            } else {
                report.skipped.push(skip(&repo, "not a bare repository"));
            }
        }
    }
    Ok(())
}

fn read_dirs(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut found = Vec::new();
    let read = std::fs::read_dir(dir).map_err(|e| {
        tracing::warn!(dir = %dir.display(), error = %e, "cannot read a directory to adopt from");
        Error::invalid("source", codes::INVALID)
    })?;
    for entry in read.flatten() {
        // Symbolic links are not followed.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

async fn adopt_one(
    ctx: &Ctx,
    actor: &Actor,
    owner: &UserRef,
    name: &str,
    path: &Path,
    input: &AdoptRepositories,
) -> Result<Repository, Error> {
    let mut v = Validation::new();
    v.check("name", rules::check_name(name));
    v.finish()?;
    let lower_name = rules::lower_name(name);
    // The owner and the name come first: a clash must not cost the source anything.
    {
        let mut uow = ctx.write(actor).await?;
        let (new_owner, _) = load_owner(&mut uow, actor, owner, "owner").await?;
        let owner_id = match new_owner {
            NewOwner::User(id) | NewOwner::Organization { id, .. } => id,
        };
        if store::name_taken(uow.tx(), owner_id, &lower_name, None).await? {
            return Err(Error::conflict(codes::NAME_TAKEN));
        }
    }
    let token = super::import::staging_token()?;
    let facts = ctx
        .repos()
        .adopt_stage(
            &token,
            path.to_path_buf(),
            input.mode.to_git(),
            library_deadline(std::time::Duration::from_secs(3600)),
        )
        .await
        .map_err(|e| {
            tracing::info!(path = %path.display(), error = %e, "a repository cannot be adopted");
            Error::invalid("source", codes::INVALID)
        })?;

    let mut uow = ctx.write(actor).await?;
    let (new_owner, _) = load_owner(&mut uow, actor, owner, "owner").await?;
    let owner_id = match new_owner {
        NewOwner::User(id) | NewOwner::Organization { id, .. } => id,
    };
    access::create(actor, Some(new_owner))?;
    if store::name_taken(uow.tx(), owner_id, &lower_name, None).await? {
        // Raced with a creation: what was staged goes back is not possible for a move; keep it in the trash.
        let _ = ctx.repos().discard_import(&token, GIT_TIMEOUT).await;
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    store::delete_redirect(uow.tx(), owner_id, &lower_name).await?;
    let now = uow.now();
    let format = match facts.object_format {
        cove_git::ObjectFormat::Sha1 => ObjectFormat::Sha1,
        cove_git::ObjectFormat::Sha256 => ObjectFormat::Sha256,
    };
    let default_branch = facts
        .head_branch
        .clone()
        .unwrap_or_else(|| super::DEFAULT_BRANCH.to_owned());
    let id = store::insert(
        uow.tx(),
        &NewRepo {
            owner_id,
            name,
            lower_name: &lower_name,
            description: "",
            visibility: input.visibility.as_db(),
            default_branch: &default_branch,
            object_format: format.as_db(),
            now,
        },
    )
    .await?;
    if let (NewOwner::Organization { .. }, Some(creator)) = (new_owner, actor.user_id()) {
        cove_store::teams::add_to_creating_teams(uow.tx(), owner_id, creator, id, now).await?;
    }
    ctx.repos()
        .install_import(&token, id.get(), library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| super::git_failed("install an adopted repository as", id, &e))?;
    store::record_push(
        uow.tx(),
        id,
        &PushRecord {
            is_empty: facts.empty,
            git_size: i64::try_from(facts.size_bytes).unwrap_or(i64::MAX),
            default_branch: None,
            now,
        },
    )
    .await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver
        .load(access::Db::Tx(uow.tx()), &super::RepoRef::Id(id))
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::RepositoryCreated(RepositoryCreated::new(
        id,
        owner_id,
        name,
        input.visibility,
    )));
    if let Err(error) = uow.commit().await {
        if let Err(e) = ctx
            .repos()
            .trash(id.get(), now.to_system_time(), GIT_TIMEOUT)
            .await
        {
            tracing::error!(repo = %id, error = %e, "cannot move the directory of an uncommitted adoption to the trash");
        }
        return Err(error.into());
    }
    let granted = resolver
        .authorize(
            access::Db::Reader(ctx.store()),
            Some(row),
            access::Wanted::REPOSITORY,
        )
        .await?;
    output(ctx, &granted)
}
