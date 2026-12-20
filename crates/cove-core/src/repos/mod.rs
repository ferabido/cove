//! Repositories (E05.1 to E05.4, E05.6): create, get, list, update and delete repositories, and empty
//! the trash of deleted ones. The settings that need more than a field change (visibility with its
//! consequences, archiving) are in `settings.rs`.
//!
//! Who may do what is decided in `access.rs` and nowhere else (visibility, roles, units, collaborators,
//! the archive; the model is in its documentation); every public function here and in `settings.rs`
//! calls it (a test in `tests/repos_access.rs` scans both files to prove it). The forms of names,
//! descriptions, websites and branch names (Gitea's rules) are in `rules.rs`.
//!
//! # Names and redirects
//!
//! A rename leaves the old name behind as a redirect to the repository (by id, so a chain of renames
//! leads to the current name). Every service that takes `owner/name` ([`RepoRef::Name`]) follows it, and
//! its output carries the current name ([`Repository::full_name`]). A name is taken back as soon as a
//! repository gets it: creating a repository or renaming one to that name drops the redirect, and renaming
//! back to an old name works. Deleting a repository drops its redirects. Redirects belong to the owner the
//! old name lived under, so a transfer (`transfer.rs`) leaves one behind as well, and an old name of a
//! renamed organization leads to its repositories too (`crate::orgs`).
//!
//! # Owners
//!
//! A repository is owned by a user or an organization ([`OwnerKind`]); owners of an organization create
//! and administer its repositories, and an organization the actor may not see hides its repositories
//! (`access.rs`). A repository moves to another owner by a transfer (`transfer.rs`).
//!
//! # Storage
//!
//! A repository is a row of `repositories` plus a bare repository on disk at the place of its id
//! (`repos/<2 hex>/<id>.git`, through `cove_git::RepoStorage`): owner and name never reach the file
//! system, and a rename never moves a directory. Deleting moves the directory to `trash/`, named after
//! the time of the deletion; [`purge_trash`] (called by a job, M06) removes what is older than the grace
//! period ([`InstanceSettings::repository_trash_days`](crate::instance::InstanceSettings)).
//!
//! # Order of database and disk work
//!
//! The database and the directory change together or not at all; neither an orphan directory nor a row
//! without a directory is left behind:
//!
//! | Command | Order | When something fails |
//! |---|---|---|
//! | create | insert the row (the id names the directory), create the bare repository, commit | creating fails: roll back. The commit fails: move the new directory to the trash |
//! | update | write the row, point `HEAD` at a new default branch, commit | `HEAD` fails: roll back. The commit fails: point `HEAD` back |
//! | delete | delete the row, move the directory to the trash (the cached handle is evicted), commit | the move fails: roll back. The commit fails: move the directory back |
//!
//! These steps run while the unit of work holds the writer. They are short (creating an empty bare
//! repository, a rename, writing `HEAD`); no other git work runs inside a transaction. A crash between
//! creating the directory and the commit leaves a directory no row names: the next repository with that
//! id moves it to the trash before it is created (`RepoStorage::init`).

pub(crate) mod access;
mod adopt;
mod avatar;
mod features;
mod fork;
mod fork_sync;
mod import;
pub(crate) mod rules;
mod settings;
mod surface;
mod transfer;

use std::time::Duration;

use cove_git::{GitError, InitRepository};
use cove_store::Timestamp;
use cove_store::ids::{RepoId, TeamId, UserId};
use cove_store::orgs as org_store;
use cove_store::repos::{self as store, ListRepos, NewRepo, RepoUpdate};
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use self::access::{Authorized, Db, NewOwner, Wanted};
pub use self::access::{RepoAccess, Role, Unit, Visibility};
pub use self::adopt::{
    ADOPT_TREE_MAX, AdoptMode, AdoptReport, AdoptRepositories, AdoptSkipped, adopt_repositories,
};
pub use self::avatar::{
    remove_repository_avatar, repository_avatar, repository_avatar_version, set_repository_avatar,
};
pub use self::features::{
    RepositoryFeatures, UpdateRepositoryFeatures, get_repository_features, update_repository_features,
};
pub use self::fork::{ForkInfo, ForkRepository, fork_codes, fork_repository, get_fork_info, list_forks};
pub use self::fork_sync::{ForkSync, SyncFork, SyncState, sync_fork};
pub use self::import::{
    ImportProgress, ImportRepository, import_repository, import_repository_with_progress,
};
pub use self::rules::{BRANCH_MAX_LEN, DESCRIPTION_MAX_LEN, REPO_NAME_MAX_LEN, WEBSITE_MAX_LEN};
pub use self::settings::{
    Audience, ChangeVisibility, VisibilityChange, archive_repository, change_visibility,
    preview_visibility_change, unarchive_repository,
};
pub use self::surface::{Candidacy, list_candidates, list_repository_subscribers};
pub use self::transfer::{
    RepositoryTransfer, StartTransfer, TransferParty, TransferStarted, accept_transfer, cancel_transfer,
    decline_transfer, decline_transfer_returning, get_transfer, list_incoming_transfers, start_transfer,
};
use crate::actor::{Actor, UserActor};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, RepositoryCreated, RepositoryDeleted, RepositoryUpdated};
use crate::orgs::OrgVisibility;
use crate::orgs::policy as org_policy;
use crate::page::{Cursor, Page, PageRequest};
use crate::uow::UnitOfWork;
use crate::users::UserRef;
pub use cove_git::TransferProgress;

/// The default branch of a new repository when none is given.
pub const DEFAULT_BRANCH: &str = "main";

/// Time for the git work of a command (creating, `HEAD`, moving to the trash); the deadline of the
/// request, when earlier, cuts it short ([`library_deadline`]). Undoing work after a failed commit always
/// gets the full time.
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Time for emptying the trash (removing large directories).
const PURGE_TIMEOUT: Duration = Duration::from_secs(600);

/// The list name inside the cursors of [`list_repositories`].
const REPOS_LIST: &str = "repositories";

/// The hash algorithm of a repository's object names, fixed at creation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectFormat {
    /// SHA-1 (40 hex digits), what every git client reads. The default.
    #[default]
    Sha1,
    /// SHA-256 (64 hex digits).
    Sha256,
}

impl ObjectFormat {
    fn as_db(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
        }
    }

    fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "sha1" => Ok(Self::Sha1),
            "sha256" => Ok(Self::Sha256),
            other => {
                tracing::error!(format = other, "unknown object format in the database");
                Err(Error::Internal)
            }
        }
    }

    fn to_git(self) -> cove_git::ObjectFormat {
        match self {
            Self::Sha1 => cove_git::ObjectFormat::Sha1,
            Self::Sha256 => cove_git::ObjectFormat::Sha256,
        }
    }
}

/// A repository as an actor sees it: everything an interface shows about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Repository {
    /// The id.
    pub id: RepoId,
    /// The owner.
    pub owner: RepositoryOwner,
    /// The name, unique per owner without regard to case.
    pub name: String,
    /// `<owner>/<name>`.
    pub full_name: String,
    /// The description; empty when not given.
    pub description: String,
    /// The website (an http or https URL); empty when not given.
    pub website: String,
    /// Public, internal or private.
    pub visibility: Visibility,
    /// The branch `HEAD` points at (short name).
    pub default_branch: String,
    /// The hash algorithm of object names.
    pub object_format: ObjectFormat,
    /// No references yet: nothing was pushed.
    pub empty: bool,
    /// Bytes of the object storage (loose objects and packs), as last measured.
    pub git_size: u64,
    /// Archived: read-only on every path until it is taken out of the archive.
    pub archived: bool,
    /// When it was archived; `None` while it is not.
    pub archived_at: Option<Timestamp>,
    /// How many users starred it ([`crate::stars`]).
    pub star_count: u64,
    /// Where to clone it from.
    pub clone_urls: CloneUrls,
    /// What the actor may do with it.
    pub permission: RepoAccess,
    /// The languages of the default branch ([`crate::languages`]); `None` until the job has run (a new or
    /// empty repository, or one pushed to a moment ago).
    pub languages: Option<crate::languages::LanguageStats>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When its settings last changed.
    pub updated_at: Timestamp,
    /// The repository is a fork (of a repository that may be deleted since); [`get_fork_info`] says more.
    pub is_fork: bool,
    /// The pull requests unit is on (the interfaces show their pages only then). Not part of the serialized
    /// output: the unit switch has its own tools.
    #[serde(skip)]
    pub pull_requests_enabled: bool,
    /// The issues, releases and wiki units are on (pages and tools of a unit that is off are absent).
    #[serde(skip)]
    pub issues_enabled: bool,
    /// See `issues_enabled`.
    #[serde(skip)]
    pub releases_enabled: bool,
    /// See `issues_enabled`.
    #[serde(skip)]
    pub wiki_enabled: bool,
    /// Actions are on for the repository (the Actions tab and the start of runs).
    #[serde(skip)]
    pub actions_enabled: bool,
    /// The repository is a template (E05.22).
    pub is_template: bool,
    /// The repository is a pull mirror (E18.2): its content follows a remote and cannot be changed here;
    /// [`crate::mirrors::get_pull_mirror`] has the details.
    pub is_mirror: bool,
}

/// The owner of a repository: a user or an organization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryOwner {
    /// The user or organization (one table, one namespace: the id is a user id).
    pub id: UserId,
    /// Its name.
    pub name: String,
    /// A user or an organization.
    pub kind: OwnerKind,
}

/// What owns a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKind {
    /// A user.
    User,
    /// An organization.
    Organization,
}

impl OwnerKind {
    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "user" => Ok(Self::User),
            "organization" => Ok(Self::Organization),
            other => {
                tracing::error!(kind = other, "unknown owner kind in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// The clone URLs of a repository, from the instance's `base_url`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CloneUrls {
    /// `<base_url>/<owner>/<name>.git`.
    pub http: String,
    /// `git@host:<owner>/<name>.git` when the advertised SSH port is 22, else
    /// `ssh://git@host:port/<owner>/<name>.git`; empty when SSH is switched off
    /// ([`crate::ssh_url`]).
    pub ssh: String,
}

/// Which repository: by id, or by owner name and repository name (both without regard to case; an old
/// name of a renamed repository leads to it). In JSON a number or `{"owner": ..., "name": ...}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum RepoRef {
    /// By id.
    Id(RepoId),
    /// By owner name and repository name.
    Name {
        /// The owner's name.
        owner: String,
        /// The repository's name.
        name: String,
    },
}

impl RepoRef {
    /// The repository `name` of `owner`.
    pub fn name(owner: impl Into<String>, name: impl Into<String>) -> Self {
        Self::Name {
            owner: owner.into(),
            name: name.into(),
        }
    }
}

impl From<RepoId> for RepoRef {
    fn from(id: RepoId) -> Self {
        Self::Id(id)
    }
}

/// Input of [`create_repository`]. Build it with `..Default::default()` so new optional fields do not
/// break callers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CreateRepository {
    /// The owner, a user or an organization (by name or id); the acting user when `None` (`System` must
    /// name one). Owners of an organization create repositories for it; only administrators and `System`
    /// create repositories for other users.
    #[serde(default)]
    pub owner: Option<UserRef>,
    /// The name (Gitea's rules): ASCII letters, digits, `-`, `_` and `.`, no `..`, at most
    /// [`REPO_NAME_MAX_LEN`] characters, not `.`, `..`, `-` and not ending in `.git`, `.wiki`, `.rss` or
    /// `.atom`.
    pub name: String,
    /// The description, at most [`DESCRIPTION_MAX_LEN`] characters; spaces around it are removed.
    #[serde(default)]
    pub description: Option<String>,
    /// Public, internal or private (default private).
    #[serde(default)]
    pub visibility: Visibility,
    /// SHA-1 or SHA-256 (default SHA-1).
    #[serde(default)]
    pub object_format: ObjectFormat,
    /// The default branch (default [`DEFAULT_BRANCH`]).
    #[serde(default)]
    pub default_branch: Option<String>,
}

/// Filter of [`list_repositories`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct RepositoryQuery {
    /// Only repositories of this owner, a user or an organization (name, without regard to case).
    #[serde(default)]
    pub owner: Option<String>,
    /// Only repositories of this visibility.
    #[serde(default)]
    pub visibility: Option<Visibility>,
    /// Only repositories whose name starts with this text (without regard to case).
    #[serde(default)]
    pub name_prefix: Option<String>,
}

/// Input of [`update_repository`]: fields left `None` stay as they are. The visibility changes through
/// [`preview_visibility_change`] and [`change_visibility`], archiving through [`archive_repository`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateRepository {
    /// The repository to change.
    pub repo: RepoRef,
    /// A new name; the directory stays where it is and the old name redirects to the repository.
    #[serde(default)]
    pub name: Option<String>,
    /// A new description (empty removes it).
    #[serde(default)]
    pub description: Option<String>,
    /// A new website: an http or https URL of at most [`WEBSITE_MAX_LEN`] characters (empty removes
    /// it); spaces around it are removed.
    #[serde(default)]
    pub website: Option<String>,
    /// A new default branch; it must exist unless the repository is empty.
    #[serde(default)]
    pub default_branch: Option<String>,
}

impl UpdateRepository {
    /// A change of `repo` that changes nothing yet.
    pub fn of(repo: impl Into<RepoRef>) -> Self {
        Self {
            repo: repo.into(),
            name: None,
            description: None,
            website: None,
            default_branch: None,
        }
    }
}

/// What [`purge_trash`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TrashPurge {
    /// Repositories deleted before this time were removed.
    pub older_than: Timestamp,
    /// Repositories removed from the trash.
    pub removed: u64,
    /// Repositories still in their grace period (and entries the server did not make).
    pub kept: u64,
    /// Repositories that should have gone but could not be removed (logged; the next run tries again).
    pub failed: u64,
}

/// Creates a repository: its row and its bare repository on disk (see "Order of database and disk work"
/// in the module documentation).
///
/// Errors: `Unauthenticated`, `Forbidden` (another user, or an organization one does not own, without being
/// an administrator; a token without `write:repository`, a read-only or restricted token); `Invalid` on
/// `owner` (`required` for `System`, `unknown`: also an organization the actor may not see), `name`
/// (`required`, `too_long`, `invalid`, `reserved`), `description` (`too_long`,
/// `invalid`), `default_branch` (`required`, `too_long`, `invalid`); `Conflict` with
/// [`codes::NAME_TAKEN`] when the owner has a repository of that name, or [`codes::LIMIT_REACHED`] when a
/// user (not an administrator) already owns the instance's maximum of repositories
/// ([`crate::limits`]). Publishes [`Event::RepositoryCreated`].
pub async fn create_repository(
    ctx: &Ctx,
    actor: &Actor,
    input: CreateRepository,
) -> Result<Repository, Error> {
    // 1. Permission of the actor, before anything about the input is revealed.
    access::create(actor, None)?;

    // 2. Validation: every field, all errors at once.
    let description = input.description.as_deref().unwrap_or("").trim();
    let default_branch = input.default_branch.as_deref().unwrap_or(DEFAULT_BRANCH);
    let mut v = Validation::new();
    if input.owner.is_none() && actor.user_id().is_none() {
        v.check("owner", Err(codes::REQUIRED));
    }
    v.check("name", rules::check_name(&input.name));
    v.check("description", rules::check_description(description));
    v.check("default_branch", rules::check_branch(default_branch));
    v.finish()?;
    let lower_name = rules::lower_name(&input.name);

    // 3. One unit of work: the row, then the directory, then the commit.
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
    // The name is taken back from a renamed repository that left it behind. Ported from Gitea (MIT),
    // models/repo/redirect.go (`DeleteRedirect` on creation), see THIRD-PARTY-NOTICES.md.
    store::delete_redirect(uow.tx(), owner, &lower_name).await?;
    let now = uow.now();
    let new = NewRepo {
        owner_id: owner,
        name: &input.name,
        lower_name: &lower_name,
        description,
        visibility: input.visibility.as_db(),
        default_branch,
        object_format: input.object_format.as_db(),
        now,
    };
    let id = store::insert(uow.tx(), &new).await?;
    if let (NewOwner::Organization { .. }, Some(creator)) = (new_owner, actor.user_id()) {
        // The creator keeps access to what they made: the repository joins the lists of their teams
        // that may create repositories (E05.11). Ported from Gitea (MIT), services/repository/create.go
        // (`CreateRepositoryByExample`: teams with `CanCreateOrgRepo`), see THIRD-PARTY-NOTICES.md.
        cove_store::teams::add_to_creating_teams(uow.tx(), owner, creator, id, now).await?;
    }
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver
        .load(Db::Tx(uow.tx()), &RepoRef::Id(id))
        .await?
        .ok_or(Error::Internal)?;
    let init = InitRepository {
        object_format: input.object_format.to_git(),
        default_branch: default_branch.to_owned(),
    };
    // Dropping `uow` on an error rolls the row back.
    ctx.repos()
        .init(id.get(), init, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_failed("create", id, &e))?;
    uow.publish(Event::RepositoryCreated(RepositoryCreated::new(
        id,
        owner,
        &input.name,
        input.visibility,
    )));
    if let Err(error) = uow.commit().await {
        // No row names the new directory: it goes to the trash.
        if let Err(e) = ctx
            .repos()
            .trash(id.get(), now.to_system_time(), GIT_TIMEOUT)
            .await
        {
            tracing::error!(
                repo = %id,
                error = %e,
                "cannot move the directory of an uncommitted repository to the trash"
            );
        }
        return Err(error.into());
    }

    // 4. Typed output, as this actor may see it.
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), Some(row), Wanted::REPOSITORY)
        .await?;
    output(ctx, &granted)
}

/// A repository by id or by owner and name (without regard to case; an old name of a renamed repository
/// leads to it, and the output has the current name).
///
/// Errors: `NotFound` (also for a private repository the actor may not read), `Unauthenticated` (an
/// anonymous actor when the instance requires signing in), `Forbidden` (a token without
/// `read:repository` or restricted to other repositories, on a public repository).
pub async fn get_repository(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Repository, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    output(ctx, &granted)
}

/// The repository for the git transports (`crate::git_auth`): `wanted` is read or write of the code
/// unit. The errors are those of [`get_repository`], plus `Conflict` ([`codes::REPOSITORY_ARCHIVED`]) for
/// a push to an archived repository.
pub(crate) async fn repository_for_git(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    write: bool,
) -> Result<Repository, Error> {
    let wanted = if write {
        Wanted::write(Unit::Code)
    } else {
        Wanted::read(Unit::Code)
    };
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver.authorize(Db::Reader(ctx.store()), row, wanted).await?;
    output(ctx, &granted)
}

/// The repository for the git transports of its wiki (`owner/repo.wiki.git`, E17.1): `write` is write or
/// read of the wiki unit. The errors are those of [`repository_for_git`].
pub(crate) async fn repository_for_wiki(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    write: bool,
) -> Result<Repository, Error> {
    let wanted = if write {
        Wanted::write(Unit::Wiki)
    } else {
        Wanted::read(Unit::Wiki)
    };
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver.authorize(Db::Reader(ctx.store()), row, wanted).await?;
    output(ctx, &granted)
}

/// Lists the repositories the actor may read, ordered by name (without regard to case), then id; one
/// page at a time.
///
/// Errors: `Unauthenticated` (an anonymous actor when the instance requires signing in), `Forbidden` (a
/// token without `read:repository`); `Invalid` on `cursor`.
pub async fn list_repositories(
    ctx: &Ctx,
    actor: &Actor,
    query: RepositoryQuery,
    page: PageRequest,
) -> Result<Page<Repository>, Error> {
    list_in(ctx, access::Resolver::new(ctx, actor), query, None, page).await
}

/// [`list_repositories`], restricted to the repositories `team` covers when given (the list of a team,
/// [`crate::teams::list_team_repositories`]).
pub(crate) async fn list_in(
    ctx: &Ctx,
    mut resolver: access::Resolver<'_>,
    query: RepositoryQuery,
    team: Option<TeamId>,
    page: PageRequest,
) -> Result<Page<Repository>, Error> {
    let listing = resolver.listing()?;
    let after: Option<(String, RepoId)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(REPOS_LIST))
        .transpose()?;
    let owner = query.owner.as_deref().map(str::to_ascii_lowercase);
    let prefix = query.name_prefix.as_deref().map(rules::lower_name);
    let limit = page.limit();

    let filter = ListRepos {
        visible: listing.visible,
        only: listing.only.as_deref(),
        viewer: resolver.viewer(),
        owner_lower_name: owner.as_deref(),
        visibility: query.visibility.map(Visibility::as_db),
        lower_name_prefix: prefix.as_deref(),
        after: after.as_ref().map(|(name, id)| (name.as_str(), *id)),
        limit: limit + 1,
    };
    let rows = match team {
        None => store::list(ctx.store().reader(), &filter).await?,
        Some(team) => store::list_of_team(ctx.store().reader(), team, &filter).await?,
    };
    // The filter in SQL and the check agree (tested); the check runs on every row all the same, with the
    // grants the list query read (no query per row).
    let mut items = Vec::with_capacity(rows.len());
    for found in rows {
        let row = resolver.remember(found)?;
        let key = (row.lower_name.clone(), row.id);
        match resolver
            .authorize(Db::Reader(ctx.store()), Some(row), Wanted::REPOSITORY)
            .await
        {
            Ok(granted) => items.push((key, output(ctx, &granted)?)),
            Err(_) => tracing::error!(repo = %key.1, "the list filter showed a repository the check refuses"),
        }
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(REPOS_LIST, key),
        |(_, item)| item,
    ))
}

/// Changes a repository's name, description, website or default branch. Needs admin access (the
/// owner, administrators, `System`); allowed on an archived repository too.
///
/// A rename keeps the directory and leaves the old name as a redirect (see "Names and redirects" in the
/// module documentation). A new default branch must exist unless the repository is empty; `HEAD` of
/// the repository on disk points at it afterwards.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `name`, `description`, `website`
/// (`too_long`, `invalid`), `default_branch` (also `unknown`: no such branch); `Conflict` with
/// [`codes::NAME_TAKEN`]. Publishes [`Event::RepositoryUpdated`] when something changed.
pub async fn update_repository(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateRepository,
) -> Result<Repository, Error> {
    let description = input.description.as_deref().map(str::trim);
    let website = input.website.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(name) = &input.name {
        v.check("name", rules::check_name(name));
    }
    if let Some(description) = description {
        v.check("description", rules::check_description(description));
    }
    if let Some(website) = website {
        v.check("website", rules::check_website(website));
    }
    if let Some(branch) = &input.default_branch {
        v.check("default_branch", rules::check_branch(branch));
    }

    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    v.finish()?;

    let old = granted.row().clone();
    let mut new = old.clone();
    let mut changed = Vec::new();
    if let Some(name) = input.name.filter(|name| *name != old.name) {
        let lower_name = rules::lower_name(&name);
        if store::name_taken(uow.tx(), old.owner_id, &lower_name, Some(old.id)).await? {
            return Err(Error::conflict(codes::NAME_TAKEN));
        }
        new.name = name;
        new.lower_name = lower_name;
        changed.push("name");
    }
    if let Some(description) = description.filter(|d| *d != old.description) {
        new.description = description.to_owned();
        changed.push("description");
    }
    if let Some(website) = website.filter(|w| *w != old.website) {
        new.website = website.to_owned();
        changed.push("website");
    }
    if let Some(branch) = input.default_branch.filter(|b| *b != old.default_branch) {
        new.default_branch = branch;
        changed.push("default_branch");
    }
    if changed.is_empty() {
        return output(ctx, &granted);
    }
    new.updated_at = uow.now();
    store::update(
        uow.tx(),
        old.id,
        &RepoUpdate {
            name: &new.name,
            lower_name: &new.lower_name,
            description: &new.description,
            website: &new.website,
            default_branch: &new.default_branch,
            now: new.updated_at,
        },
    )
    .await?;
    if new.name != old.name {
        // The new name is this repository's now; the old one leads to it. Ported from Gitea (MIT),
        // models/repo/redirect.go (`NewRedirect`), see THIRD-PARTY-NOTICES.md. ferabido-cove: a change of
        // case only leaves nothing behind.
        store::delete_redirect(uow.tx(), old.owner_id, &new.lower_name).await?;
        if new.lower_name != old.lower_name {
            store::add_redirect(uow.tx(), old.owner_id, &old.lower_name, old.id, new.updated_at).await?;
        }
    }
    let head_moved = new.default_branch != old.default_branch;
    if head_moved {
        match ctx
            .repos()
            .set_default_branch(old.id.get(), &new.default_branch, library_deadline(GIT_TIMEOUT))
            .await
        {
            Ok(()) => {}
            Err(GitError::NoSuchBranch) => return Err(Error::invalid("default_branch", codes::UNKNOWN)),
            Err(GitError::Reference(_)) => return Err(Error::invalid("default_branch", codes::INVALID)),
            Err(e) => return Err(git_failed("set the default branch of", old.id, &e)),
        }
    }
    let previous_name = (new.name != old.name).then(|| old.name.clone());
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        old.id,
        old.owner_id,
        &new.name,
        previous_name,
        changed,
    )));
    if let Err(error) = uow.commit().await {
        if head_moved
            && let Err(e) = ctx
                .repos()
                .set_default_branch(old.id.get(), &old.default_branch, GIT_TIMEOUT)
                .await
        {
            tracing::error!(repo = %old.id, error = %e, "cannot point HEAD back after a failed commit");
        }
        return Err(error.into());
    }
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), Some(new), Wanted::REPOSITORY)
        .await?;
    output(ctx, &granted)
}

/// Deletes a repository: its row goes at once (its name is free again, its old names no longer lead
/// anywhere), its directory to the trash, where it stays for the grace period. Needs admin access (the
/// owner, administrators, `System`); allowed on an archived repository too.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`. Publishes [`Event::RepositoryDeleted`].
pub async fn delete_repository(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let row = granted.into_row();
    store::delete(uow.tx(), row.id).await?;
    // Forks stay (they borrow from the pool, not from this repository); the last member of a network
    // takes its pool with it (after the commit).
    let emptied_network = match row.fork_network_id {
        Some(network) => cove_store::forks::delete_network_if_empty(uow.tx(), network)
            .await?
            .then_some(network),
        None => None,
    };
    uow.publish(Event::RepositoryDeleted(RepositoryDeleted::new(
        row.id,
        row.owner_id,
        &row.name,
    )));
    let deleted_at = uow.now().to_system_time();
    let entry = ctx
        .repos()
        .trash(row.id.get(), deleted_at, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_failed("move to the trash", row.id, &e))?;
    if entry.is_none() {
        tracing::warn!(repo = %row.id, "deleting a repository whose directory is missing");
    }
    // The wiki goes with the repository (E17.1); a repository without one has none.
    let wiki_key = cove_git::wiki_key(row.id.get());
    let wiki_entry = ctx
        .repos()
        .trash(wiki_key, deleted_at, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_failed("move the wiki to the trash", row.id, &e))?;
    if let Err(error) = uow.commit().await {
        if let Some(entry) = entry
            && let Err(e) = ctx.repos().restore(row.id.get(), entry, GIT_TIMEOUT).await
        {
            tracing::error!(
                repo = %row.id,
                error = %e,
                "cannot move a repository back from the trash after a failed commit"
            );
        }
        if let Some(entry) = wiki_entry
            && let Err(e) = ctx.repos().restore(wiki_key, entry, GIT_TIMEOUT).await
        {
            tracing::error!(
                repo = %row.id,
                error = %e,
                "cannot move a wiki back from the trash after a failed commit"
            );
        }
        return Err(error.into());
    }
    if let Some(network) = emptied_network
        && let Err(e) = ctx
            .repos()
            .remove_pool(network, library_deadline(GIT_TIMEOUT))
            .await
    {
        tracing::error!(network, error = %e, "cannot remove the pool of a fork network without members");
    }
    Ok(())
}

/// Removes the repositories deleted before `older_than` from the trash; with `None`, those older than
/// the instance's grace period
/// ([`InstanceSettings::repository_trash_days`](crate::instance::InstanceSettings)).
/// The job of M06 calls it with [`Actor::System`]. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden` (also an administrator's token without `write:admin`),
/// `Internal` when the trash cannot be read.
pub async fn purge_trash(
    ctx: &Ctx,
    actor: &Actor,
    older_than: Option<Timestamp>,
) -> Result<TrashPurge, Error> {
    access::purge_trash(actor)?;
    let older_than = match older_than {
        Some(time) => time,
        None => {
            let days = u64::from(ctx.instance().repository_trash_days);
            ctx.now()
                .checked_sub(Duration::from_secs(days * 24 * 3600))
                .unwrap_or(Timestamp::UNIX_EPOCH)
        }
    };
    let report = ctx
        .repos()
        .purge_trash(older_than.to_system_time(), PURGE_TIMEOUT)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "cannot empty the trash of repositories");
            Error::Internal
        })?;
    Ok(TrashPurge {
        older_than,
        removed: report.removed,
        kept: report.kept,
        failed: report.failed,
    })
}

/// The owner (a user or an organization) a [`UserRef`] names, inside a command's transaction, as the
/// access check wants it, with its row; `Invalid { <field>: unknown }` when there is none or it is an
/// organization the actor may not see.
pub(crate) async fn load_owner(
    uow: &mut UnitOfWork,
    actor: &Actor,
    owner: &UserRef,
    field: &'static str,
) -> Result<(NewOwner, user_store::OwnerRow), Error> {
    let row = match owner {
        UserRef::Id(id) => user_store::get_owner(uow.tx(), *id).await?,
        UserRef::Name(name) => {
            user_store::get_owner_by_lower_name(uow.tx(), &name.to_ascii_lowercase()).await?
        }
    };
    let row = row.ok_or_else(|| Error::invalid(field, codes::UNKNOWN))?;
    match OwnerKind::from_db(&row.kind)? {
        OwnerKind::User => Ok((NewOwner::User(row.id), row)),
        OwnerKind::Organization => {
            let membership = match actor.user_id() {
                Some(user) => org_store::membership(uow.tx(), row.id, user).await?,
                None => org_store::Membership::default(),
            };
            let visibility = OrgVisibility::from_db(&row.visibility)?;
            if !org_policy::sees(actor, visibility, membership.member || membership.owner) {
                return Err(Error::invalid(field, codes::UNKNOWN));
            }
            let new_owner = NewOwner::Organization {
                id: row.id,
                actor_may_create: membership.may_create,
            };
            Ok((new_owner, row))
        }
    }
}

/// Whether every repository in `ids` exists and may be read by `owner`, decided inside a command's
/// transaction by the access check, as the user acting (not the actor creating a token for them).
///
/// Errors: `NotFound` for the first repository that does not exist or that `owner` may not read (both
/// look the same).
pub(crate) async fn check_readable_by(
    uow: &mut UnitOfWork,
    owner: UserActor,
    ids: &[RepoId],
    require_sign_in: bool,
) -> Result<(), Error> {
    let owner = Actor::User(owner);
    let mut resolver = access::Resolver::with(&owner, require_sign_in);
    for id in ids {
        let row = resolver.load(Db::Tx(uow.tx()), &RepoRef::Id(*id)).await?;
        resolver
            .authorize(Db::Tx(uow.tx()), row, Wanted::REPOSITORY)
            .await
            .map_err(|_| Error::NotFound)?;
    }
    Ok(())
}

/// Logs a failure of the git layer and answers `Internal`.
fn git_failed(what: &'static str, repo: RepoId, error: &GitError) -> Error {
    if matches!(error, GitError::DeadlineExceeded) {
        tracing::warn!(repo = %repo, "cannot {what} a repository on disk in time");
        return Error::DeadlineExceeded;
    }
    tracing::error!(repo = %repo, error = %error, "cannot {what} a repository on disk");
    Error::Internal
}

/// The output of a repository the actor was granted access to.
pub(crate) fn output(ctx: &Ctx, granted: &Authorized) -> Result<Repository, Error> {
    let row = granted.row();
    Ok(Repository {
        id: row.id,
        owner: RepositoryOwner {
            id: row.owner_id,
            name: row.owner_name.clone(),
            kind: OwnerKind::from_db(&row.owner_kind)?,
        },
        name: row.name.clone(),
        full_name: format!("{}/{}", row.owner_name, row.name),
        description: row.description.clone(),
        website: row.website.clone(),
        visibility: Visibility::from_db(&row.visibility)?,
        default_branch: row.default_branch.clone(),
        object_format: ObjectFormat::from_db(&row.object_format)?,
        empty: row.is_empty,
        git_size: u64::try_from(row.git_size).unwrap_or(0),
        archived: row.archived,
        archived_at: row.archived_at,
        star_count: u64::try_from(row.star_count).unwrap_or(0),
        clone_urls: CloneUrls {
            http: format!("{}/{}/{}.git", ctx.base_url(), row.owner_name, row.name),
            ssh: ctx.ssh_clone_url(&row.owner_name, &row.name),
        },
        permission: granted.level(),
        languages: crate::languages::parse(&row.languages),
        created_at: row.created_at,
        updated_at: row.updated_at,
        is_fork: row.is_fork,
        pull_requests_enabled: row.pull_requests_enabled,
        issues_enabled: row.issues_enabled,
        releases_enabled: row.releases_enabled,
        wiki_enabled: row.wiki_enabled,
        actions_enabled: row.actions_enabled,
        is_template: row.is_template,
        is_mirror: row.mirror,
    })
}
