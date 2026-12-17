//! Packages (E23.1): the registry framework. Developer documentation: `docs/dev/packages.md`.
//!
//! A **package** belongs to an owner (a user or an organization) and has a type (`generic`, `container`,
//! later `npm`, `cargo`, ...) and a name; it has **versions**, a version has **files**, a file points to a
//! **blob**. The bytes live in the object store of the attachments (content addressed, so equal content is
//! stored once, also across owners); the blob module stages uploads, hashes them and makes the rows. The formats
//! are modules of their own: [`generic`] (E23.3) and [`container`] (E23.2, the OCI registry).
//!
//! # Who may do what
//!
//! | Action | Allowed to |
//! |---|---|
//! | Read (list, details, download) | whoever sees the owner: `public` owners everyone (anonymous only while the instance does not require signing in), `limited` signed-in users, `private` organizations their members; administrators and `System` everyone. A token needs `read:package` |
//! | Publish, delete, link, change rules | a user's packages: the user; an organization's packages: its owners and the members of a team with the role `write` or `admin`; administrators and `System` everywhere. A token needs `write:package` and must not be read-only |
//! | Set a quota | administrators and `System` |
//!
//! What an actor may not see answers `NotFound`; a visible owner whose packages the actor may not change
//! answers `Forbidden`. A token's restriction to repositories does not apply to packages (they belong to
//! owners), only its scopes do.
//!
//! # Quotas
//!
//! An owner's quota (0: none) limits the sum of the sizes of the distinct blobs its files use. Adding a
//! file whose blob the owner uses already costs nothing; one that would cross the quota is a `Conflict`
//! [`codes::QUOTA_EXCEEDED`] and stores nothing.
//!
//! # Cleanup
//!
//! The job [`CLEANUP_JOB`] ([`cleanup_packages`]) applies the cleanup rules of the owners, removes unfinished
//! container uploads, unreferenced container blobs, empty packages, blobs no file uses (with their
//! objects) and expired registry tokens.
//!
//! # Events
//!
//! [`Event::PackageCreated`] when the first file of a new version arrives and [`Event::PackageDeleted`]
//! when a version goes. The feed and the webhook event `package` follow only for packages linked to a
//! repository.

mod blobs;
mod cleanup;
pub mod container;
pub mod formats;
pub mod generic;
mod owners;
mod token;

use cove_store::Timestamp;
use cove_store::ids::{PackageFileId, PackageId, PackageVersionId, RepoId, UserId};
use cove_store::packages::{self as store, VersionEntry};
use serde::{Deserialize, Serialize};

pub use blobs::{BlobWriter, FileDownload, StagedBlob};
#[cfg(test)]
pub(crate) use cleanup::cleanup_for_tests;
pub use cleanup::{CLEANUP_JOB, CleanupReport, cleanup_packages};
pub use owners::{OwnerInfo, OwnerKind};
pub use token::{RegistryToken, authenticate_registry, issue_registry_token};

pub(crate) use owners::{Resolved, resolve_owner};

use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, PackageChange};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::Unit;
use crate::repos::access::{Db, Resolver, Wanted};

const LIST_PACKAGES: &str = "packages";
const LIST_VERSIONS: &str = "package_versions";

/// The most files one version lists.
pub const MAX_FILES_LISTED: u32 = 1000;

/// The type of a package: Gitea's names. Which ones the server serves depends on the milestone; the
/// others are accepted in filters and answer nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum PackageType {
    /// Alpine packages.
    Alpine,
    /// Arch Linux packages (pacman).
    Arch,
    /// Cargo crates.
    Cargo,
    /// Chef cookbooks.
    Chef,
    /// Composer packages.
    Composer,
    /// Conan packages.
    Conan,
    /// Conda packages.
    Conda,
    /// Container images (OCI).
    Container,
    /// CRAN packages.
    Cran,
    /// Debian packages.
    Debian,
    /// Generic files.
    Generic,
    /// Go modules.
    Go,
    /// Helm charts.
    Helm,
    /// Maven artifacts.
    Maven,
    /// npm packages.
    Npm,
    /// NuGet packages.
    Nuget,
    /// Dart pub packages.
    Pub,
    /// PyPI packages.
    Pypi,
    /// RPM packages.
    Rpm,
    /// RubyGems.
    Rubygems,
    /// Swift packages.
    Swift,
    /// Vagrant boxes.
    Vagrant,
}

impl PackageType {
    /// Every type.
    pub const ALL: [PackageType; 22] = [
        Self::Alpine,
        Self::Arch,
        Self::Cargo,
        Self::Chef,
        Self::Composer,
        Self::Conan,
        Self::Conda,
        Self::Container,
        Self::Cran,
        Self::Debian,
        Self::Generic,
        Self::Go,
        Self::Helm,
        Self::Maven,
        Self::Npm,
        Self::Nuget,
        Self::Pub,
        Self::Pypi,
        Self::Rpm,
        Self::Rubygems,
        Self::Swift,
        Self::Vagrant,
    ];

    /// The name in URLs and in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alpine => "alpine",
            Self::Arch => "arch",
            Self::Cargo => "cargo",
            Self::Chef => "chef",
            Self::Composer => "composer",
            Self::Conan => "conan",
            Self::Conda => "conda",
            Self::Container => "container",
            Self::Cran => "cran",
            Self::Debian => "debian",
            Self::Generic => "generic",
            Self::Go => "go",
            Self::Helm => "helm",
            Self::Maven => "maven",
            Self::Npm => "npm",
            Self::Nuget => "nuget",
            Self::Pub => "pub",
            Self::Pypi => "pypi",
            Self::Rpm => "rpm",
            Self::Rubygems => "rubygems",
            Self::Swift => "swift",
            Self::Vagrant => "vagrant",
        }
    }

    /// The type of a name (any case).
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// Whether this server serves the type.
    pub fn is_served(self) -> bool {
        matches!(
            self,
            Self::Generic
                | Self::Container
                | Self::Npm
                | Self::Cargo
                | Self::Pypi
                | Self::Maven
                | Self::Nuget
                | Self::Go
                | Self::Composer
                | Self::Helm
                | Self::Debian
                | Self::Alpine
                | Self::Rpm
                | Self::Conan
                | Self::Conda
                | Self::Cran
                | Self::Chef
                | Self::Rubygems
                | Self::Arch
                | Self::Pub
                | Self::Swift
                | Self::Vagrant
        )
    }
}

/// A package of an owner, with its newest version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Package {
    /// The id.
    pub id: PackageId,
    /// The owner.
    pub owner: OwnerInfo,
    /// The type.
    pub package_type: String,
    /// The name (user content).
    pub name: String,
    /// The linked repository.
    pub repository: Option<RepoId>,
    /// How many versions it has.
    pub version_count: u64,
    /// The newest version.
    pub latest_version: Option<String>,
    /// When it was made.
    pub created_at: Timestamp,
}

/// A version of a package, as Gitea's API shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct PackageVersion {
    /// The id of the version.
    pub id: PackageVersionId,
    /// The package.
    pub package: PackageId,
    /// The owner.
    pub owner: OwnerInfo,
    /// The type.
    pub package_type: String,
    /// The package name (user content).
    pub name: String,
    /// The version (user content).
    pub version: String,
    /// The linked repository.
    pub repository: Option<RepoId>,
    /// Who published it, with the name.
    pub creator: Option<(UserId, String)>,
    /// The metadata of the format.
    pub metadata: serde_json::Value,
    /// How often a file was downloaded.
    pub download_count: u64,
    /// The total size of the files in bytes.
    pub size: u64,
    /// When it was published.
    pub created_at: Timestamp,
}

impl From<VersionEntry> for PackageVersion {
    fn from(row: VersionEntry) -> Self {
        PackageVersion {
            id: row.id,
            package: row.package_id,
            owner: OwnerInfo {
                id: row.owner_id,
                name: row.owner_name,
                kind: OwnerKind::User,
            },
            package_type: row.kind,
            name: row.name,
            version: row.version,
            repository: row.repository_id,
            creator: row.creator_id.zip(row.creator_name),
            metadata: serde_json::from_str(&row.metadata).unwrap_or(serde_json::Value::Null),
            download_count: u64::try_from(row.download_count).unwrap_or(0),
            size: u64::try_from(row.size).unwrap_or(0),
            created_at: row.created_at,
        }
    }
}

/// A file of a version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PackageFile {
    /// The id.
    pub id: PackageFileId,
    /// The file name (user content).
    pub name: String,
    /// The size in bytes.
    pub size: u64,
    /// The media type.
    pub content_type: String,
    /// MD5.
    pub md5: String,
    /// SHA-1.
    pub sha1: String,
    /// SHA-256.
    pub sha256: String,
    /// SHA-512.
    pub sha512: String,
    /// Whether it is the file a client installs.
    pub lead: bool,
    /// When it was added.
    pub created_at: Timestamp,
}

impl From<store::FileRow> for PackageFile {
    fn from(row: store::FileRow) -> Self {
        PackageFile {
            id: row.id,
            name: row.name,
            size: u64::try_from(row.size).unwrap_or(0),
            content_type: row.content_type,
            md5: row.md5,
            sha1: row.sha1,
            sha256: row.sha256,
            sha512: row.sha512,
            lead: row.is_lead,
            created_at: row.created_at,
        }
    }
}

/// A package by owner, type and name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageRef {
    /// The owner's name.
    pub owner: String,
    /// The type.
    pub package_type: PackageType,
    /// The package name.
    pub name: String,
}

impl PackageRef {
    /// A reference.
    pub fn new(owner: impl Into<String>, package_type: PackageType, name: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            package_type,
            name: name.into(),
        }
    }
}

/// A version by owner, type, name and version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionRef {
    /// The package.
    pub package: PackageRef,
    /// The version.
    pub version: String,
}

impl VersionRef {
    /// A reference.
    pub fn new(
        owner: impl Into<String>,
        package_type: PackageType,
        name: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        Self {
            package: PackageRef::new(owner, package_type, name),
            version: version.into(),
        }
    }
}

/// Input of [`list_packages`].
#[derive(Clone, Debug, Default)]
pub struct ListPackages {
    /// The owner's name.
    pub owner: String,
    /// Only this type.
    pub package_type: Option<PackageType>,
    /// Only names containing this text (any case).
    pub query: Option<String>,
    /// Only packages linked to this repository.
    pub repository: Option<RepoRef>,
    /// The page.
    pub page: PageRequest,
}

/// Input of [`list_versions`].
#[derive(Clone, Debug, Default)]
pub struct ListVersions {
    /// The owner's name.
    pub owner: String,
    /// Only this type.
    pub package_type: Option<PackageType>,
    /// Only this package (needs a type).
    pub name: Option<String>,
    /// Only names containing this text (any case).
    pub query: Option<String>,
    /// Only packages linked to this repository.
    pub repository: Option<RepoRef>,
    /// The page.
    pub page: PageRequest,
}

/// Lowercase form of a name or version for lookups.
pub(crate) fn lower(text: &str) -> String {
    text.to_lowercase()
}

async fn repository_filter(ctx: &Ctx, actor: &Actor, repo: Option<RepoRef>) -> Result<Option<RepoId>, Error> {
    let Some(repo) = repo else { return Ok(None) };
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(Some(granted.row().id))
}

/// The packages of an owner, by name, with their newest version.
///
/// Errors: `NotFound` (also for an owner the actor may not see), `Unauthenticated`, `Forbidden`; `Invalid`
/// on `cursor`.
pub async fn list_packages(ctx: &Ctx, actor: &Actor, input: ListPackages) -> Result<Page<Package>, Error> {
    let owner = resolve_owner(ctx, actor, &input.owner, Access::Read).await?;
    let repository = repository_filter(ctx, actor, input.repository).await?;
    let after: Option<(String, i64)> = input
        .page
        .cursor
        .as_ref()
        .map(|c| c.decode(LIST_PACKAGES))
        .transpose()?;
    let limit = input.page.limit();
    let query = input.query.as_deref().map(lower);
    let rows = store::list_packages(
        ctx.store().reader(),
        store::ListPackages {
            owner: owner.row.id,
            kind: input.package_type.map(PackageType::as_str),
            query: query.as_deref(),
            repository,
            after: after.as_ref().map(|(n, i)| (n.as_str(), *i)),
            limit: limit + 1,
        },
    )
    .await?;
    let info = owner.info();
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LIST_PACKAGES, &(row.lower_name.clone(), row.id.get())),
        |row| Package {
            id: row.id,
            owner: info.clone(),
            package_type: row.kind,
            name: row.name,
            repository: row.repository_id,
            version_count: u64::try_from(row.version_count).unwrap_or(0),
            latest_version: row.latest_version,
            created_at: row.created_at,
        },
    ))
}

/// The versions of an owner's packages, newest first (Gitea's package list).
///
/// Errors: as [`list_packages`].
pub async fn list_versions(
    ctx: &Ctx,
    actor: &Actor,
    input: ListVersions,
) -> Result<Page<PackageVersion>, Error> {
    let owner = resolve_owner(ctx, actor, &input.owner, Access::Read).await?;
    if input.name.is_some() && input.package_type.is_none() {
        return Err(Error::invalid("package_type", codes::REQUIRED));
    }
    let repository = repository_filter(ctx, actor, input.repository).await?;
    let after: Option<(i64, i64)> = input
        .page
        .cursor
        .as_ref()
        .map(|c| c.decode(LIST_VERSIONS))
        .transpose()?;
    let limit = input.page.limit();
    let query = input.query.as_deref().map(lower);
    let name = input.name.as_deref().map(lower);
    let rows = store::list_versions(
        ctx.store().reader(),
        store::ListVersions {
            owner: owner.row.id,
            kind: input.package_type.map(PackageType::as_str),
            package: name.as_deref(),
            query: query.as_deref(),
            repository,
            after: after.map(|(millis, id)| (Timestamp::from_unix_millis(millis), id)),
            limit: limit + 1,
        },
    )
    .await?;
    let kind = owner.info().kind;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LIST_VERSIONS, &(row.created_at.as_unix_millis(), row.id.get())),
        |row| {
            let mut version = PackageVersion::from(row);
            version.owner.kind = kind;
            version
        },
    ))
}

async fn find_version(
    ctx: &Ctx,
    actor: &Actor,
    reference: &VersionRef,
    access: Access,
) -> Result<(Resolved, store::PackageRow, store::VersionRow), Error> {
    let owner = resolve_owner(ctx, actor, &reference.package.owner, access).await?;
    let package = store::find_package(
        ctx.store().reader(),
        owner.row.id,
        reference.package.package_type.as_str(),
        &lower(&reference.package.name),
    )
    .await?
    .ok_or(Error::NotFound)?;
    let version = store::find_version(ctx.store().reader(), package.id, &lower(&reference.version))
        .await?
        .filter(|v| !v.is_internal)
        .ok_or(Error::NotFound)?;
    Ok((owner, package, version))
}

async fn entry(ctx: &Ctx, owner: &Resolved, version: PackageVersionId) -> Result<PackageVersion, Error> {
    let row = store::get_entry(ctx.store().reader(), version)
        .await?
        .ok_or(Error::NotFound)?;
    let mut found = PackageVersion::from(row);
    found.owner.kind = owner.info().kind;
    Ok(found)
}

/// One version of a package.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_version(ctx: &Ctx, actor: &Actor, reference: VersionRef) -> Result<PackageVersion, Error> {
    let (owner, _, version) = find_version(ctx, actor, &reference, Access::Read).await?;
    entry(ctx, &owner, version.id).await
}

/// The newest version of a package.
///
/// Errors: `NotFound` (also for a package without versions), `Unauthenticated`, `Forbidden`.
pub async fn latest_version(
    ctx: &Ctx,
    actor: &Actor,
    reference: PackageRef,
) -> Result<PackageVersion, Error> {
    let owner = resolve_owner(ctx, actor, &reference.owner, Access::Read).await?;
    let package = store::find_package(
        ctx.store().reader(),
        owner.row.id,
        reference.package_type.as_str(),
        &lower(&reference.name),
    )
    .await?
    .ok_or(Error::NotFound)?;
    let version = store::latest_version(ctx.store().reader(), package.id)
        .await?
        .ok_or(Error::NotFound)?;
    entry(ctx, &owner, version.id).await
}

/// The files of a version, by name.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_files(ctx: &Ctx, actor: &Actor, reference: VersionRef) -> Result<Vec<PackageFile>, Error> {
    let (_, _, version) = find_version(ctx, actor, &reference, Access::Read).await?;
    let rows = store::list_files(ctx.store().reader(), version.id, MAX_FILES_LISTED).await?;
    Ok(rows.into_iter().map(PackageFile::from).collect())
}

fn change_of(owner: UserId, package: &store::PackageRow, version: &store::VersionRow) -> PackageChange {
    PackageChange::new(
        owner,
        package.id,
        version.id,
        &package.kind,
        &package.name,
        &version.version,
        package.repository_id,
    )
}

/// Deletes one version with its files. The blobs go with the cleanup job when no file uses them.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn delete_version(ctx: &Ctx, actor: &Actor, reference: VersionRef) -> Result<(), Error> {
    let (owner, package, version) = find_version(ctx, actor, &reference, Access::Write).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete_version(uow.tx(), version.id).await?;
    uow.publish(Event::PackageDeleted(change_of(owner.row.id, &package, &version)));
    uow.commit().await?;
    Ok(())
}

/// Deletes a package with all its versions.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn delete_package(ctx: &Ctx, actor: &Actor, reference: PackageRef) -> Result<(), Error> {
    let owner = resolve_owner(ctx, actor, &reference.owner, Access::Write).await?;
    let package = store::find_package(
        ctx.store().reader(),
        owner.row.id,
        reference.package_type.as_str(),
        &lower(&reference.name),
    )
    .await?
    .ok_or(Error::NotFound)?;
    let mut uow = ctx.write(actor).await?;
    let mut after = None;
    loop {
        let rows = store::list_versions(
            uow.tx(),
            store::ListVersions {
                owner: owner.row.id,
                kind: Some(&package.kind),
                package: Some(&package.lower_name),
                query: None,
                repository: None,
                after,
                limit: 200,
            },
        )
        .await?;
        let last = rows.last().map(|r| (r.created_at, r.id.get()));
        for row in &rows {
            uow.publish(Event::PackageDeleted(PackageChange::new(
                owner.row.id,
                package.id,
                row.id,
                &package.kind,
                &package.name,
                &row.version,
                package.repository_id,
            )));
        }
        match last {
            Some(last) if rows.len() == 200 => after = Some(last),
            _ => break,
        }
    }
    store::delete_package(uow.tx(), package.id).await?;
    uow.commit().await?;
    Ok(())
}

/// Links a package to a repository of the same owner, or with `None` removes the link.
///
/// Needs the right to change the package and to change the settings of the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `repository` (`not_allowed`) when the
/// repository has another owner.
pub async fn link_package(
    ctx: &Ctx,
    actor: &Actor,
    reference: PackageRef,
    repository: Option<RepoRef>,
) -> Result<Package, Error> {
    let owner = resolve_owner(ctx, actor, &reference.owner, Access::Write).await?;
    let package = store::find_package(
        ctx.store().reader(),
        owner.row.id,
        reference.package_type.as_str(),
        &lower(&reference.name),
    )
    .await?
    .ok_or(Error::NotFound)?;
    let target = match repository {
        None => None,
        Some(repo) => {
            let mut resolver = Resolver::new(ctx, actor);
            let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
            let granted = resolver
                .authorize(Db::Reader(ctx.store()), row, Wanted::write(Unit::Settings))
                .await?;
            if granted.row().owner_id != owner.row.id {
                return Err(Error::invalid("repository", codes::NOT_ALLOWED));
            }
            Some(granted.row().id)
        }
    };
    let mut uow = ctx.write(actor).await?;
    store::set_package_repository(uow.tx(), package.id, target).await?;
    uow.commit().await?;
    let rows = store::list_packages(
        ctx.store().reader(),
        store::ListPackages {
            owner: owner.row.id,
            kind: Some(&package.kind),
            query: Some(&package.lower_name),
            repository: None,
            after: None,
            limit: 50,
        },
    )
    .await?;
    let row = rows
        .into_iter()
        .find(|r| r.id == package.id)
        .ok_or(Error::NotFound)?;
    Ok(Package {
        id: row.id,
        owner: owner.info(),
        package_type: row.kind,
        name: row.name,
        repository: row.repository_id,
        version_count: u64::try_from(row.version_count).unwrap_or(0),
        latest_version: row.latest_version,
        created_at: row.created_at,
    })
}

// ---------------------------------------------------------------------------------------------------
// Quotas and cleanup rules

/// How much an owner stores and may store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Usage {
    /// The bytes the distinct blobs of its files take.
    pub used: u64,
    /// The quota in bytes; 0: none.
    pub quota: u64,
}

/// The package storage of an owner. Whoever may change the owner's packages may read it.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_usage(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Usage, Error> {
    let owner = resolve_owner(ctx, actor, owner, Access::Write).await?;
    let used = store::owner_usage(ctx.store().reader(), owner.row.id).await?;
    let quota = store::quota(ctx.store().reader(), owner.row.id).await?;
    Ok(Usage {
        used: u64::try_from(used).unwrap_or(0),
        quota: u64::try_from(quota).unwrap_or(0),
    })
}

/// Sets the quota of an owner in bytes (0: none). Administrators and `System` only.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn set_quota(ctx: &Ctx, actor: &Actor, owner: &str, bytes: u64) -> Result<Usage, Error> {
    crate::instance::administer(actor, Access::Write)?;
    let resolved = resolve_owner(ctx, actor, owner, Access::Write).await?;
    let value = i64::try_from(bytes).map_err(|_| Error::invalid("bytes", codes::OUT_OF_RANGE))?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::set_quota(uow.tx(), resolved.row.id, value, now).await?;
    uow.commit().await?;
    get_usage(ctx, actor, owner).await
}

/// A cleanup rule: removes old versions of one package type of an owner (the job [`CLEANUP_JOB`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupRule {
    /// The package type the rule applies to.
    pub package_type: String,
    /// Whether the job applies it.
    pub enabled: bool,
    /// Keep the newest this many versions of each package; 0: no such limit.
    pub keep_count: u32,
    /// Keep versions matching this glob (`*`, `?`).
    pub keep_pattern: String,
    /// Remove versions older than this many days; 0: any age.
    pub remove_days: u32,
    /// Remove only versions matching this glob; empty: any.
    pub remove_pattern: String,
    /// Match the globs against `name:version` instead of the version.
    pub match_full_name: bool,
}

impl CleanupRule {
    fn from_row(row: store::RuleRow) -> Self {
        CleanupRule {
            package_type: row.kind,
            enabled: row.enabled,
            keep_count: u32::try_from(row.keep_count).unwrap_or(0),
            keep_pattern: row.keep_pattern,
            remove_days: u32::try_from(row.remove_days).unwrap_or(0),
            remove_pattern: row.remove_pattern,
            match_full_name: row.match_full_name,
        }
    }
}

/// The cleanup rules of an owner.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_cleanup_rules(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Vec<CleanupRule>, Error> {
    let owner = resolve_owner(ctx, actor, owner, Access::Write).await?;
    let rows = store::list_rules(ctx.store().reader(), owner.row.id).await?;
    Ok(rows.into_iter().map(CleanupRule::from_row).collect())
}

/// Makes or replaces the cleanup rule of an owner for a package type.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `package_type`, `keep_pattern`,
/// `remove_pattern`.
pub async fn set_cleanup_rule(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    rule: CleanupRule,
) -> Result<CleanupRule, Error> {
    let resolved = resolve_owner(ctx, actor, owner, Access::Write).await?;
    let kind = PackageType::parse(&rule.package_type)
        .ok_or_else(|| Error::invalid("package_type", codes::INVALID))?;
    for (field, pattern) in [
        ("keep_pattern", &rule.keep_pattern),
        ("remove_pattern", &rule.remove_pattern),
    ] {
        if pattern.len() > 255 || pattern.chars().any(char::is_control) {
            return Err(Error::invalid(field, codes::INVALID));
        }
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::upsert_rule(
        uow.tx(),
        resolved.row.id,
        kind.as_str(),
        &store::RuleFields {
            enabled: rule.enabled,
            keep_count: i64::from(rule.keep_count),
            keep_pattern: &rule.keep_pattern,
            remove_days: i64::from(rule.remove_days),
            remove_pattern: &rule.remove_pattern,
            match_full_name: rule.match_full_name,
        },
        now,
    )
    .await?;
    uow.commit().await?;
    Ok(CleanupRule {
        package_type: kind.as_str().to_owned(),
        ..rule
    })
}

/// Deletes the cleanup rule of an owner for a package type.
///
/// Errors: `NotFound` (also when there is no rule), `Unauthenticated`, `Forbidden`.
pub async fn delete_cleanup_rule(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    package_type: PackageType,
) -> Result<(), Error> {
    let resolved = resolve_owner(ctx, actor, owner, Access::Write).await?;
    let mut uow = ctx.write(actor).await?;
    let removed = store::delete_rule(uow.tx(), resolved.row.id, package_type.as_str()).await?;
    if !removed {
        return Err(Error::NotFound);
    }
    uow.commit().await?;
    Ok(())
}

/// The token's scope for reading or writing packages.
pub(crate) fn scope(access: Access) -> Scope {
    Scope::Category(access, ScopeCategory::Package)
}

/// A name or file name of a generic package: letters, digits and `. _ - +`.
pub(crate) fn plain_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// A version of a generic package: no whitespace, control characters or slashes.
pub(crate) fn version_ok(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 255
        && version != "."
        && version != ".."
        && !version
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '/' || c == '\\')
}

/// The path of the page of a version on the instance (Gitea's layout):
/// `/{owner}/-/packages/{type}/{name}/{version}`.
pub fn version_path(version: &PackageVersion) -> String {
    format!(
        "/{}/-/packages/{}/{}/{}",
        version.owner.name,
        version.package_type,
        encode_segment(&version.name),
        encode_segment(&version.version)
    )
}

/// The command or URL that installs or fetches a version, for pages and tools; `base_url` is the
/// instance's base URL. Empty for types this server does not serve.
pub fn install_hint(version: &PackageVersion, base_url: &str) -> String {
    let host = base_url
        .trim_end_matches('/')
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    match version.package_type.as_str() {
        "container" => format!(
            "docker pull {host}/{}/{}:{}",
            version.owner.name, version.name, version.version
        ),
        "generic" => format!(
            "curl -OJ -H \"Authorization: Bearer $TOKEN\" {}/api/packages/{}/generic/{}/{}/FILENAME",
            base_url.trim_end_matches('/'),
            version.owner.name,
            encode_segment(&version.name),
            encode_segment(&version.version)
        ),
        "npm" => format!(
            "npm install {} --registry={}/api/packages/{}/npm/",
            version.name,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "cargo" => format!(
            "cargo add {} --registry {}  # index: sparse+{}/api/packages/{}/cargo/",
            version.name,
            version.owner.name,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "pypi" => format!(
            "pip install --index-url {}/api/packages/{}/pypi/simple/ {}",
            base_url.trim_end_matches('/'),
            version.owner.name,
            version.name
        ),
        "maven" => format!(
            "<repository><url>{}/api/packages/{}/maven</url></repository>  <!-- {}:{} -->",
            base_url.trim_end_matches('/'),
            version.owner.name,
            version.name,
            version.version
        ),
        "nuget" => format!(
            "dotnet add package {} --version {} --source {}/api/packages/{}/nuget/index.json",
            version.name,
            version.version,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "go" => format!(
            "GOPROXY={}/api/packages/{}/go go get {}@{}",
            base_url.trim_end_matches('/'),
            version.owner.name,
            version.name,
            version.version
        ),
        "composer" => format!(
            "composer config repositories.{0} composer {1}/api/packages/{0}/composer && composer require {2}:{3}",
            version.owner.name,
            base_url.trim_end_matches('/'),
            version.name,
            version.version
        ),
        "helm" => format!(
            "helm repo add {0} {1}/api/packages/{0}/helm && helm install {2} {0}/{2} --version {3}",
            version.owner.name,
            base_url.trim_end_matches('/'),
            version.name,
            version.version
        ),
        "debian" => format!(
            "apt install {}={}  # deb {}/api/packages/{}/debian DISTRIBUTION COMPONENT",
            version.name,
            version.version,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "alpine" => format!(
            "apk add {}={}  # repository {}/api/packages/{}/alpine/BRANCH/REPOSITORY",
            version.name,
            version.version,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "rpm" => format!(
            "dnf install {}-{}  # baseurl {}/api/packages/{}/rpm",
            version.name,
            version.version,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "conan" => {
            let reference = match version.version.split('@').collect::<Vec<_>>().as_slice() {
                [v, user, channel] => format!("{}/{v}@{user}/{channel}", version.name),
                _ => format!("{}/{}", version.name, version.version),
            };
            format!(
                "conan remote add {1} {0}/api/packages/{1}/conan && conan install --requires={reference} -r {1}",
                base_url.trim_end_matches('/'),
                version.owner.name
            )
        }
        "conda" => format!(
            "conda install -c {}/api/packages/{}/conda {}={}",
            base_url.trim_end_matches('/'),
            version.owner.name,
            version.name,
            version.version
        ),
        "cran" => format!(
            "install.packages(\"{}\", repos = c(CRAN = \"{}/api/packages/{}/cran\"))",
            version.name,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "rubygems" => format!(
            "gem install {} -v {} --source {}/api/packages/{}/rubygems",
            version.name,
            version.version,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "arch" => format!(
            "pacman -S {}  # pacman.conf: [{2}] SigLevel = Never, Server = {1}/api/packages/{2}/arch/REPOSITORY/$arch",
            version.name,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "chef" => format!(
            "# Berksfile: source \"{}/api/packages/{}/chef\"; cookbook \"{}\", \"{}\"",
            base_url.trim_end_matches('/'),
            version.owner.name,
            version.name,
            version.version
        ),
        "pub" => format!(
            "dart pub add {} --hosted-url {}/api/packages/{}/pub/",
            version.name,
            base_url.trim_end_matches('/'),
            version.owner.name
        ),
        "swift" => format!(
            "swift package-registry set {}/api/packages/{}/swift  # then depend on {} {}",
            base_url.trim_end_matches('/'),
            version.owner.name,
            version.name,
            version.version
        ),
        "vagrant" => format!(
            "vagrant box add --box-version {} {}/api/packages/{}/vagrant/{}",
            version.version,
            base_url.trim_end_matches('/'),
            version.owner.name,
            version.name
        ),
        _ => String::new(),
    }
}

fn encode_segment(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
