//! Import by URL (E18.1): a new repository gets the branches and tags of a remote repository.
//!
//! # Rules
//!
//! - Whoever may create a repository for the owner may import one ([`access::create`]). A token needs
//!   `write:repository`.
//! - The URL is `http://` or `https://` and may carry a user name and password (they are taken out, sealed and
//!   stored only for a mirror). The host is checked by the guard of webhooks before anything is sent
//!   ([`crate::mirrors`]).
//! - With `mirror` set the repository becomes a **pull mirror** ([`crate::mirrors::pull`]): it follows the remote
//!   on an interval and nobody can push to it. Without it the repository is an ordinary one, the credentials
//!   are forgotten.
//! - The import can be watched ([`import_repository_with_progress`]) and cancelled (dropping the future, which
//!   an interface does when its caller cancels): the transfer stops at the next packet and nothing is left.
//!
//! # Order of disk and database work
//!
//! The transfer is the slow part and runs **first**, into a staging directory, with no transaction open. Then
//! one unit of work checks the name again, makes the row (and the mirror row), moves the staging directory to
//! the repository's place and commits. A failed commit moves the directory to the trash. A failed or cancelled
//! transfer removes its staging directory; no row exists then.

use std::sync::Arc;

use cove_store::mirrors as mirror_store;
use cove_store::repos::{self as store, NewRepo, PushRecord};
use serde::Deserialize;

use super::access::{self, Db, NewOwner, Wanted};
use super::{GIT_TIMEOUT, RepoRef, Repository, Visibility, git_failed, load_owner, output, rules};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, PushedRef, RepositoryCreated, RepositoryPushed};
use crate::mirrors::{
    RemoteCredentials, after, check_credentials, check_interval, guard, parse_remote, remote_error,
    sealed_credentials,
};
use crate::users::UserRef;

/// Receives the progress of an import: what is being done and how far.
pub type ImportProgress = Arc<dyn Fn(&cove_git::TransferProgress) + Send + Sync>;

/// Input of [`import_repository`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ImportRepository {
    /// The owner of the new repository, a user or an organization (by name or id); the acting user when
    /// `None`.
    #[serde(default)]
    pub owner: Option<UserRef>,
    /// The name of the new repository (the rules of [`create_repository`](super::create_repository)).
    pub name: String,
    /// Where to import from: `http://` or `https://`.
    pub url: String,
    /// The user name and password or token for the remote.
    #[serde(default)]
    pub credentials: Option<RemoteCredentials>,
    /// The description of the new repository.
    #[serde(default)]
    pub description: Option<String>,
    /// Public, internal or private (default private).
    #[serde(default)]
    pub visibility: Visibility,
    /// Keep the repository up to date with the remote (a pull mirror).
    #[serde(default)]
    pub mirror: bool,
    /// For a mirror: seconds between synchronisations (default `mirrors.default_interval_secs`).
    #[serde(default)]
    pub mirror_interval_seconds: Option<u64>,
}

/// Imports a repository from a URL. The new repository is returned as the actor sees it.
///
/// Errors: `Unauthenticated`, `Forbidden` (no right to create in the owner; a token without
/// `write:repository`); `Invalid` on `owner` (`unknown`), `name` and `description` (the repository rules),
/// `url` (`required`, `invalid`, `too_long`, `unsupported`, `address_refused`), `credentials`,
/// `mirror_interval_seconds` (`out_of_range`); `Conflict` `name_taken`, `limit_reached`,
/// `remote_unreachable`, `remote_login_refused`, `remote_failed`; `DeadlineExceeded`.
pub async fn import_repository(
    ctx: &Ctx,
    actor: &Actor,
    input: ImportRepository,
) -> Result<Repository, Error> {
    import_repository_with_progress(ctx, actor, input, None).await
}

/// [`import_repository`], reporting progress to `progress` while the objects arrive (called from the
/// transfer's thread: keep it cheap). Dropping the returned future cancels the import.
///
/// # Errors
/// As [`import_repository`].
pub async fn import_repository_with_progress(
    ctx: &Ctx,
    actor: &Actor,
    input: ImportRepository,
    progress: Option<ImportProgress>,
) -> Result<Repository, Error> {
    access::create(actor, None)?;
    let description = input.description.as_deref().unwrap_or("").trim().to_owned();
    let interval = input
        .mirror_interval_seconds
        .unwrap_or(ctx.mirror_policy().default_interval.as_secs());
    let mut v = Validation::new();
    if input.owner.is_none() && actor.user_id().is_none() {
        v.check("owner", Err(codes::REQUIRED));
    }
    v.check("name", rules::check_name(&input.name));
    v.check("description", rules::check_description(&description));
    let parsed = match parse_remote(&input.url, false) {
        Ok(parsed) => Some(parsed),
        Err(code) => {
            v.check("url", Err(code));
            None
        }
    };
    if let Some(credentials) = &input.credentials {
        v.check("credentials", check_credentials(credentials));
    }
    if input.mirror {
        v.check("mirror_interval_seconds", check_interval(ctx, interval));
    }
    v.finish()?;
    let parsed = parsed.ok_or(Error::Internal)?;
    guard(ctx, &parsed).await?;
    let lower_name = rules::lower_name(&input.name);

    // The owner and the name, before the long transfer (a refusal costs nothing then).
    {
        let mut uow = ctx.write(actor).await?;
        let new_owner = match &input.owner {
            Some(owner) => load_owner(&mut uow, actor, owner, "owner").await?.0,
            None => NewOwner::User(actor.user_id().ok_or(Error::Internal)?),
        };
        access::create(actor, Some(new_owner))?;
        let owner = match new_owner {
            NewOwner::User(id) | NewOwner::Organization { id, .. } => id,
        };
        if store::name_taken(uow.tx(), owner, &lower_name, None).await? {
            return Err(Error::conflict(codes::NAME_TAKEN));
        }
        if matches!(new_owner, NewOwner::User(_)) {
            crate::limits::check_repository_count(ctx, actor, uow.tx(), owner).await?;
        }
    }

    // The credentials, as they will be used now and (for a mirror) stored.
    let (username, sealed) = sealed_credentials(ctx, &parsed, input.credentials.as_ref()).await?;
    let key = crate::auth_sources::secrets::instance_key(ctx).await?;
    let auth = crate::mirrors::open_auth(&key, &username, &sealed)?;

    // The slow part, outside any transaction, into a staging directory.
    let token = staging_token()?;
    if let Some(progress) = &progress {
        progress(&cove_git::TransferProgress {
            task: "Connecting".to_owned(),
            done: 0,
            total: None,
        });
    }
    let lfs_credentials = auth.clone();
    let remote = cove_git::Remote {
        url: parsed.url.clone(),
        auth,
        ssh: None,
    };
    let imported = ctx
        .repos()
        .import_remote(
            &token,
            remote,
            progress.clone(),
            library_deadline(ctx.mirror_policy().timeout),
        )
        .await
        .map_err(|e| remote_error(None, "import", &e))?;
    // From here on a dropped future leaves the staging directory: the guard removes it.
    let staging = Staging {
        ctx: ctx.clone(),
        token: token.clone(),
        armed: true,
    };

    let mut uow = ctx.write(actor).await?;
    let new_owner = match &input.owner {
        Some(owner) => load_owner(&mut uow, actor, owner, "owner").await?.0,
        None => NewOwner::User(actor.user_id().ok_or(Error::Internal)?),
    };
    access::create(actor, Some(new_owner))?;
    let owner = match new_owner {
        NewOwner::User(id) | NewOwner::Organization { id, .. } => id,
    };
    if store::name_taken(uow.tx(), owner, &lower_name, None).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    if matches!(new_owner, NewOwner::User(_)) {
        crate::limits::check_repository_count(ctx, actor, uow.tx(), owner).await?;
    }
    store::delete_redirect(uow.tx(), owner, &lower_name).await?;
    let now = uow.now();
    let default_branch = imported
        .default_branch
        .as_deref()
        .unwrap_or(super::DEFAULT_BRANCH);
    let id = store::insert(
        uow.tx(),
        &NewRepo {
            owner_id: owner,
            name: &input.name,
            lower_name: &lower_name,
            description: &description,
            visibility: input.visibility.as_db(),
            default_branch,
            object_format: super::ObjectFormat::Sha1.as_db(),
            now,
        },
    )
    .await?;
    if let (NewOwner::Organization { .. }, Some(creator)) = (new_owner, actor.user_id()) {
        cove_store::teams::add_to_creating_teams(uow.tx(), owner, creator, id, now).await?;
    }
    if input.mirror {
        mirror_store::insert_pull(
            uow.tx(),
            &mirror_store::NewPullMirror {
                repository: id,
                remote_url: &parsed.url,
                username: &username,
                secret: &sealed,
                interval_seconds: i64::try_from(interval).unwrap_or(i64::MAX),
                next_sync_at: after(now, std::time::Duration::from_secs(interval)),
                now,
            },
        )
        .await?;
    }
    ctx.repos()
        .install_import(&token, id.get(), library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_failed("install an import as", id, &e))?;
    let facts = ctx
        .repos()
        .facts(id.get(), library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_failed("read", id, &e))?;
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
        .load(Db::Tx(uow.tx()), &RepoRef::Id(id))
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::RepositoryCreated(RepositoryCreated::new(
        id,
        owner,
        &input.name,
        input.visibility,
    )));
    let pushed: Vec<PushedRef> = imported
        .refs
        .iter()
        .map(|u| PushedRef::new(&u.name, None, u.new.as_ref().map(ToString::to_string)))
        .collect();
    if !pushed.is_empty() {
        uow.publish(Event::RepositoryPushed(RepositoryPushed::new(
            id,
            owner,
            &input.name,
            pushed,
            None,
            Vec::new(),
        )));
    }
    // The directory is in place now: a failed commit moves it away again.
    let mut staging = staging;
    staging.armed = false;
    if let Err(error) = uow.commit().await {
        if let Err(e) = ctx
            .repos()
            .trash(id.get(), now.to_system_time(), GIT_TIMEOUT)
            .await
        {
            tracing::error!(repo = %id, error = %e, "cannot move the directory of an uncommitted import to the trash");
        }
        return Err(error.into());
    }
    // The Git LFS objects the imported commits point to (E19.5); a failure is logged, not the import's.
    crate::lfs::fetch_after_transfer(
        ctx,
        id,
        &parsed.url,
        lfs_credentials
            .as_ref()
            .map(|a| (a.username.as_str(), a.password.as_str())),
    )
    .await;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), Some(row), Wanted::REPOSITORY)
        .await?;
    output(ctx, &granted)
}

/// Removes the staging directory of an import that did not get to the repository's place (an error return or
/// a dropped future).
struct Staging {
    ctx: Ctx,
    token: String,
    armed: bool,
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (repos, token) = (self.ctx.repos().clone(), self.token.clone());
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = repos.discard_import(&token, GIT_TIMEOUT).await;
            });
        }
    }
}

pub(super) fn staging_token() -> Result<String, Error> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|_| Error::Internal)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
