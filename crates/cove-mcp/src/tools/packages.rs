//! The `packages` toolset (E23.1): the packages of users and organizations, over `cove_core::packages`.
//! The rules (who sees an owner, who may publish or delete, quotas) are in the service; the tools
//! translate. Package names, versions and file names are user content and come back as delimited data.
//! Publishing is done with the clients of each format (docker, curl for generic packages), not with tools.

use cove_core::packages::{
    self, CleanupRule, ListPackages, ListVersions, Package, PackageFile, PackageRef, PackageType,
    PackageVersion, VersionRef,
};
use cove_core::repos::RepoRef;
use cove_core::{Access, PageRequest, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Package)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Package)];
const ADMIN_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// `list_packages`.
pub const LIST_PACKAGES: ToolSpec = ToolSpec {
    name: "list_packages",
    title: "List packages",
    description: "List the packages of a user or organization you may see, by name, one page at a time, with the newest version of each. Filter by type (generic, container), by text in the name, or by the repository a package is linked to.",
    toolset: "packages",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_package`.
pub const GET_PACKAGE: ToolSpec = ToolSpec {
    name: "get_package",
    title: "Get a package version",
    description: "Read one version of a package with its files (names, sizes, digests) and how to install it. Without version, the newest version.",
    toolset: "packages",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_package_versions`.
pub const LIST_PACKAGE_VERSIONS: ToolSpec = ToolSpec {
    name: "list_package_versions",
    title: "List package versions",
    description: "List the versions of the packages of an owner, newest first, one page at a time; restrict to one package with type and name.",
    toolset: "packages",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_package`.
pub const DELETE_PACKAGE: ToolSpec = ToolSpec {
    name: "delete_package",
    title: "Delete a package or one version",
    description: "Delete one version of a package, or with no version the whole package with all versions. The files go; blobs that no other file uses are removed by the cleanup job. Give confirm with the name, or name@version. Needs the right to publish for the owner.",
    toolset: "packages",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `link_package`.
pub const LINK_PACKAGE: ToolSpec = ToolSpec {
    name: "link_package",
    title: "Link a package to a repository",
    description: "Link a package to a repository of the same owner (shown on its page; webhook events of the package go to that repository), or with no repository remove the link. Needs the right to publish for the owner and to change the repository's settings.",
    toolset: "packages",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_package_storage`.
pub const GET_PACKAGE_STORAGE: ToolSpec = ToolSpec {
    name: "get_package_storage",
    title: "Get the package storage of an owner",
    description: "How many bytes an owner's packages take, its quota (0 is no limit) and its cleanup rules. Needs the right to publish for the owner.",
    toolset: "packages",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `set_package_cleanup_rule`.
pub const SET_PACKAGE_CLEANUP_RULE: ToolSpec = ToolSpec {
    name: "set_package_cleanup_rule",
    title: "Set a package cleanup rule",
    description: "Make or replace the rule that removes old versions of one package type of an owner: keep the newest keep_count of each package and those matching keep_pattern; remove the others older than remove_days that match remove_pattern (globs with * and ?). A rule with none of keep_count, remove_days and remove_pattern removes nothing.",
    toolset: "packages",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `set_package_quota`.
pub const SET_PACKAGE_QUOTA: ToolSpec = ToolSpec {
    name: "set_package_quota",
    title: "Set the package quota of an owner",
    description: "Set how many bytes an owner may store in packages (0 for no limit). Administrators only.",
    toolset: "packages",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: ADMIN_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_PACKAGES, list_packages)
        .add(GET_PACKAGE, get_package)
        .add(LIST_PACKAGE_VERSIONS, list_package_versions)
        .add(DELETE_PACKAGE, delete_package)
        .add(LINK_PACKAGE, link_package)
        .add(GET_PACKAGE_STORAGE, get_package_storage)
        .add(SET_PACKAGE_CLEANUP_RULE, set_package_cleanup_rule)
        .add(SET_PACKAGE_QUOTA, set_package_quota);
}

fn kind_of(text: &str) -> Result<PackageType, ToolError> {
    PackageType::parse(text).ok_or_else(|| ToolError::invalid("package_type", "invalid"))
}

/// A package.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageView {
    /// The id.
    pub id: i64,
    /// The owner's name.
    pub owner: String,
    /// The type (`generic`, `container`).
    pub package_type: String,
    /// The name (user content).
    pub name: Untrusted,
    /// The repository it is linked to (its id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<i64>,
    /// How many versions it has.
    pub version_count: u64,
    /// The newest version (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<Untrusted>,
    /// When it was made (RFC 3339, UTC).
    pub created_at: String,
}

impl ToolOutput for PackageView {}

impl From<Package> for PackageView {
    fn from(p: Package) -> Self {
        PackageView {
            id: p.id.get(),
            owner: p.owner.name,
            package_type: p.package_type,
            name: Untrusted::new(p.name),
            repository: p.repository.map(|r| r.get()),
            version_count: p.version_count,
            latest_version: p.latest_version.map(Untrusted::new),
            created_at: p.created_at.to_string(),
        }
    }
}

/// A version of a package.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageVersionView {
    /// The id of the version.
    pub id: i64,
    /// The owner's name.
    pub owner: String,
    /// The type.
    pub package_type: String,
    /// The package name (user content).
    pub name: Untrusted,
    /// The version (user content).
    pub version: Untrusted,
    /// The repository it is linked to (its id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<i64>,
    /// Who published it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    /// How often a file was downloaded.
    pub download_count: u64,
    /// The total size of the files in bytes.
    pub size: u64,
    /// When it was published (RFC 3339, UTC).
    pub created_at: String,
    /// The path of the page of the version on the instance.
    pub path: String,
    /// How to use it, one line.
    pub install: String,
}

impl ToolOutput for PackageVersionView {}

fn view(v: PackageVersion, base_host: &str) -> PackageVersionView {
    let install = packages::install_hint(&v, base_host);
    PackageVersionView {
        id: v.id.get(),
        path: packages::version_path(&v),
        install,
        owner: v.owner.name,
        package_type: v.package_type,
        name: Untrusted::new(v.name),
        version: Untrusted::new(v.version),
        repository: v.repository.map(|r| r.get()),
        creator: v.creator.map(|(_, name)| name),
        download_count: v.download_count,
        size: v.size,
        created_at: v.created_at.to_string(),
    }
}

/// A file of a version.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageFileView {
    /// The file name (user content).
    pub name: Untrusted,
    /// The size in bytes.
    pub size: u64,
    /// The media type.
    pub content_type: String,
    /// SHA-256, lowercase hexadecimal.
    pub sha256: String,
}

impl From<PackageFile> for PackageFileView {
    fn from(f: PackageFile) -> Self {
        PackageFileView {
            name: Untrusted::new(f.name),
            size: f.size,
            content_type: f.content_type,
            sha256: f.sha256,
        }
    }
}

/// A version with its files.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageDetail {
    /// The version.
    #[serde(flatten)]
    pub version: PackageVersionView,
    /// Its files.
    pub files: Vec<PackageFileView>,
}

impl ToolOutput for PackageDetail {}

/// Input of `list_packages`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPackagesInput {
    /// The owner: a user or organization name.
    pub owner: String,
    /// Only this type (`generic`, `container`, ...).
    #[serde(default)]
    pub package_type: Option<String>,
    /// Only names containing this text.
    #[serde(default)]
    pub query: Option<String>,
    /// Only packages linked to this repository.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most packages on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_packages(call: ToolCall, input: ListPackagesInput) -> Result<Listing<PackageView>, ToolError> {
    let kind = input.package_type.as_deref().map(kind_of).transpose()?;
    call.page(
        input.cursor,
        input.limit,
        |page: PageRequest| {
            packages::list_packages(
                call.ctx(),
                call.actor(),
                ListPackages {
                    owner: input.owner.clone(),
                    package_type: kind,
                    query: input.query.clone(),
                    repository: input.repository.clone().map(RepoRef::from),
                    page,
                },
            )
        },
        PackageView::from,
    )
    .await
}

/// Input of `get_package`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetPackageInput {
    /// The owner: a user or organization name.
    pub owner: String,
    /// The type (`generic`, `container`, ...).
    pub package_type: String,
    /// The package name.
    pub name: String,
    /// The version; the newest when omitted.
    #[serde(default)]
    pub version: Option<String>,
}

async fn get_package(call: ToolCall, input: GetPackageInput) -> Result<PackageDetail, ToolError> {
    let kind = kind_of(&input.package_type)?;
    let found = match input.version {
        Some(version) => {
            packages::get_version(
                call.ctx(),
                call.actor(),
                VersionRef::new(&input.owner, kind, &input.name, version),
            )
            .await?
        }
        None => {
            packages::latest_version(
                call.ctx(),
                call.actor(),
                PackageRef::new(&input.owner, kind, &input.name),
            )
            .await?
        }
    };
    let files = packages::list_files(
        call.ctx(),
        call.actor(),
        VersionRef::new(&input.owner, kind, &input.name, &found.version),
    )
    .await?;
    let host = call.ctx().base_url();
    Ok(PackageDetail {
        version: view(found, &host),
        files: files.into_iter().map(PackageFileView::from).collect(),
    })
}

/// Input of `list_package_versions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPackageVersionsInput {
    /// The owner: a user or organization name.
    pub owner: String,
    /// Only this type; needed with name.
    #[serde(default)]
    pub package_type: Option<String>,
    /// Only this package.
    #[serde(default)]
    pub name: Option<String>,
    /// Only names containing this text.
    #[serde(default)]
    pub query: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most versions on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_package_versions(
    call: ToolCall,
    input: ListPackageVersionsInput,
) -> Result<Listing<PackageVersionView>, ToolError> {
    let kind = input.package_type.as_deref().map(kind_of).transpose()?;
    let host = call.ctx().base_url();
    call.page(
        input.cursor,
        input.limit,
        |page: PageRequest| {
            packages::list_versions(
                call.ctx(),
                call.actor(),
                ListVersions {
                    owner: input.owner.clone(),
                    package_type: kind,
                    name: input.name.clone(),
                    query: input.query.clone(),
                    repository: None,
                    page,
                },
            )
        },
        |v| view(v, &host),
    )
    .await
}

/// What a delete or change tool did.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageDone {
    /// What happened.
    pub message: String,
}

impl ToolOutput for PackageDone {}

/// Input of `delete_package`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeletePackageInput {
    /// The owner: a user or organization name.
    pub owner: String,
    /// The type (`generic`, `container`, ...).
    pub package_type: String,
    /// The package name.
    pub name: String,
    /// The version to delete; omit to delete the whole package.
    #[serde(default)]
    pub version: Option<String>,
    /// What goes, to confirm it: `name` for a whole package, `name@version` for one version. A wrong value
    /// changes nothing.
    pub confirm: String,
}

async fn delete_package(call: ToolCall, input: DeletePackageInput) -> Result<PackageDone, ToolError> {
    let target = match &input.version {
        Some(version) => format!("{}@{version}", input.name),
        None => input.name.clone(),
    };
    check_confirm(&input.confirm, &target)?;
    let kind = kind_of(&input.package_type)?;
    let message = match input.version {
        Some(version) => {
            packages::delete_version(
                call.ctx(),
                call.actor(),
                VersionRef::new(&input.owner, kind, &input.name, version),
            )
            .await?;
            "The version was deleted."
        }
        None => {
            packages::delete_package(
                call.ctx(),
                call.actor(),
                PackageRef::new(&input.owner, kind, &input.name),
            )
            .await?;
            "The package and all its versions were deleted."
        }
    };
    Ok(PackageDone {
        message: message.into(),
    })
}

/// Input of `link_package`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkPackageInput {
    /// The owner: a user or organization name.
    pub owner: String,
    /// The type (`generic`, `container`, ...).
    pub package_type: String,
    /// The package name.
    pub name: String,
    /// The repository to link to (same owner); omit to remove the link.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
}

async fn link_package(call: ToolCall, input: LinkPackageInput) -> Result<PackageView, ToolError> {
    let kind = kind_of(&input.package_type)?;
    let package = packages::link_package(
        call.ctx(),
        call.actor(),
        PackageRef::new(&input.owner, kind, &input.name),
        input.repository.map(RepoRef::from),
    )
    .await?;
    Ok(package.into())
}

/// A cleanup rule.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CleanupRuleView {
    /// The package type the rule applies to.
    pub package_type: String,
    /// Whether the job applies it.
    pub enabled: bool,
    /// Keep the newest this many versions of each package; 0: no such limit.
    #[serde(default)]
    pub keep_count: u32,
    /// Keep versions matching this glob.
    #[serde(default)]
    pub keep_pattern: String,
    /// Remove versions older than this many days; 0: any age.
    #[serde(default)]
    pub remove_days: u32,
    /// Remove only versions matching this glob; empty: any.
    #[serde(default)]
    pub remove_pattern: String,
    /// Match the globs against name:version.
    #[serde(default)]
    pub match_full_name: bool,
}

impl ToolOutput for CleanupRuleView {}

impl From<CleanupRule> for CleanupRuleView {
    fn from(r: CleanupRule) -> Self {
        CleanupRuleView {
            package_type: r.package_type,
            enabled: r.enabled,
            keep_count: r.keep_count,
            keep_pattern: r.keep_pattern,
            remove_days: r.remove_days,
            remove_pattern: r.remove_pattern,
            match_full_name: r.match_full_name,
        }
    }
}

/// The storage of an owner.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageStorage {
    /// Bytes the distinct blobs of the owner's files take.
    pub used: u64,
    /// The quota in bytes; 0: none.
    pub quota: u64,
    /// The cleanup rules.
    pub rules: Vec<CleanupRuleView>,
}

impl ToolOutput for PackageStorage {}

/// Input of `get_package_storage`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwnerInput {
    /// The owner: a user or organization name.
    pub owner: String,
}

async fn get_package_storage(call: ToolCall, input: OwnerInput) -> Result<PackageStorage, ToolError> {
    let usage = packages::get_usage(call.ctx(), call.actor(), &input.owner).await?;
    let rules = packages::list_cleanup_rules(call.ctx(), call.actor(), &input.owner).await?;
    Ok(PackageStorage {
        used: usage.used,
        quota: usage.quota,
        rules: rules.into_iter().map(CleanupRuleView::from).collect(),
    })
}

/// Input of `set_package_cleanup_rule`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetRuleInput {
    /// The owner: a user or organization name.
    pub owner: String,
    /// The rule.
    #[serde(flatten)]
    pub rule: CleanupRuleView,
}

async fn set_package_cleanup_rule(call: ToolCall, input: SetRuleInput) -> Result<CleanupRuleView, ToolError> {
    let rule = packages::set_cleanup_rule(
        call.ctx(),
        call.actor(),
        &input.owner,
        CleanupRule {
            package_type: input.rule.package_type,
            enabled: input.rule.enabled,
            keep_count: input.rule.keep_count,
            keep_pattern: input.rule.keep_pattern,
            remove_days: input.rule.remove_days,
            remove_pattern: input.rule.remove_pattern,
            match_full_name: input.rule.match_full_name,
        },
    )
    .await?;
    Ok(rule.into())
}

/// Input of `set_package_quota`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetQuotaInput {
    /// The owner: a user or organization name.
    pub owner: String,
    /// The quota in bytes; 0 for no limit.
    pub bytes: u64,
}

async fn set_package_quota(call: ToolCall, input: SetQuotaInput) -> Result<PackageStorage, ToolError> {
    packages::set_quota(call.ctx(), call.actor(), &input.owner, input.bytes).await?;
    get_package_storage(call, OwnerInput { owner: input.owner }).await
}
