//! The package formats of E23.5 to E23.12: npm, Cargo, PyPI, Maven, NuGet, Go, Composer, Helm, Debian, Alpine
//! and RPM, and of #332: Conan, Conda, CRAN and Chef. Every format is a module with the functions its HTTP routes in `cove-transport` call: they check
//! the permission (through `resolve_owner`), read what the client sends, store files
//! and metadata through the one framework of the registry and build the answers the clients expect (indexes,
//! metadata documents). The transport only turns bytes and paths into calls and the results into responses.
//!
//! Developer documentation: `docs/dev/packages.md`. The protocols follow Gitea's behaviour (`modules/packages`,
//! `routers/api/packages`, MIT; see THIRD-PARTY-NOTICES.md).
//!
//! # Common rules
//!
//! * A package is `(owner, type, name)`; names are matched case-insensitively. Every format has its own rules
//!   for names and versions (the validators are in the modules).
//! * Uploads are read into memory up to the instance's upload limit ([`body_limit`]); the transport refuses
//!   larger bodies with 413 before it gets here.
//! * A version that exists is a `Conflict` ([`codes::ALREADY_EXISTS`]) for formats that do not allow
//!   overwriting; deleting a version's last file removes the version.
//! * Metadata of a version (JSON, in `package_versions.metadata`) holds what the indexes need, so serving an
//!   index never opens a file.

pub mod alpine;
pub mod arch;
pub mod cargo;
pub mod chef;
pub mod composer;
pub mod conan;
pub mod conda;
pub mod cran;
pub mod debian;
pub mod go;
pub mod helm;
pub mod maven;
pub mod npm;
pub mod nuget;
pub mod pub_dart;
pub mod pypi;
pub mod rpm;
pub mod rubygems;
pub mod swift;
pub(crate) mod util;
pub mod vagrant;

use cove_store::Timestamp;
use cove_store::packages::{self as store, FileRow};

use super::blobs::{Existing, FileSpec, StagedBlob, add_staged_file, open_object};
use super::{FileDownload, PackageType, Resolved, lower, resolve_owner};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, PackageChange};

/// The largest request body the formats read into memory, in bytes.
pub fn body_limit(ctx: &Ctx) -> usize {
    let limit = crate::limits::upload_limit_bytes(ctx).unwrap_or(2 * 1024 * 1024 * 1024);
    usize::try_from(limit.min(2 * 1024 * 1024 * 1024)).unwrap_or(usize::MAX)
}

/// The most versions an index lists.
pub(crate) const MAX_INDEX_VERSIONS: u32 = 5000;

/// One version with its files, for the indexes.
#[derive(Clone, Debug)]
pub(crate) struct Ver {
    /// The package name as published.
    pub(crate) package: String,
    /// The version as published.
    pub(crate) version: String,
    /// The metadata of the format.
    pub(crate) metadata: serde_json::Value,
    pub(crate) created_at: Timestamp,
    pub(crate) downloads: i64,
    pub(crate) files: Vec<FileRow>,
}

impl Ver {
    pub(crate) fn file(&self, lower_name: &str, key: &str) -> Option<&FileRow> {
        self.files
            .iter()
            .find(|f| f.lower_name == lower_name && f.composite_key == key)
    }

    pub(crate) fn lead(&self) -> Option<&FileRow> {
        self.files
            .iter()
            .find(|f| f.is_lead)
            .or_else(|| self.files.first())
    }
}

/// What to store for one file.
pub(crate) struct Put<'a> {
    pub(crate) package: &'a str,
    pub(crate) version: &'a str,
    /// The metadata of a new version (an existing version keeps its own).
    pub(crate) metadata: &'a serde_json::Value,
    pub(crate) filename: &'a str,
    pub(crate) key: &'a str,
    pub(crate) content_type: &'a str,
    pub(crate) lead: bool,
    pub(crate) existing: Existing,
}

/// The access of one request to the packages of one owner and type.
pub(crate) struct Registry<'a> {
    pub(crate) ctx: &'a Ctx,
    pub(crate) actor: &'a Actor,
    pub(crate) kind: PackageType,
    pub(crate) owner: &'a str,
}

impl<'a> Registry<'a> {
    pub(crate) fn new(ctx: &'a Ctx, actor: &'a Actor, kind: PackageType, owner: &'a str) -> Self {
        Self {
            ctx,
            actor,
            kind,
            owner,
        }
    }

    pub(crate) async fn reader(&self) -> Result<Resolved, Error> {
        resolve_owner(self.ctx, self.actor, self.owner, Access::Read).await
    }

    pub(crate) async fn writer(&self) -> Result<Resolved, Error> {
        resolve_owner(self.ctx, self.actor, self.owner, Access::Write).await
    }

    /// The versions of a package (or of all packages of the type), newest first, with their files.
    pub(crate) async fn versions(&self, owner: &Resolved, package: Option<&str>) -> Result<Vec<Ver>, Error> {
        let lowered = package.map(lower);
        let rows = store::list_versions(
            self.ctx.store().reader(),
            store::ListVersions {
                owner: owner.row.id,
                kind: Some(self.kind.as_str()),
                package: lowered.as_deref(),
                query: None,
                repository: None,
                after: None,
                limit: MAX_INDEX_VERSIONS,
            },
        )
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let files = store::list_files(self.ctx.store().reader(), row.id, 1000).await?;
            out.push(Ver {
                package: row.name,
                version: row.version,
                metadata: serde_json::from_str(&row.metadata).unwrap_or(serde_json::Value::Null),
                created_at: row.created_at,
                downloads: row.download_count,
                files,
            });
        }
        Ok(out)
    }

    /// One version with its files.
    pub(crate) async fn version(&self, owner: &Resolved, package: &str, version: &str) -> Result<Ver, Error> {
        let package_row = store::find_package(
            self.ctx.store().reader(),
            owner.row.id,
            self.kind.as_str(),
            &lower(package),
        )
        .await?
        .ok_or(Error::NotFound)?;
        let row = store::find_version(self.ctx.store().reader(), package_row.id, &lower(version))
            .await?
            .filter(|v| !v.is_internal)
            .ok_or(Error::NotFound)?;
        let files = store::list_files(self.ctx.store().reader(), row.id, 1000).await?;
        Ok(Ver {
            package: package_row.name,
            version: row.version,
            metadata: serde_json::from_str(&row.metadata).unwrap_or(serde_json::Value::Null),
            created_at: row.created_at,
            downloads: row.download_count,
            files,
        })
    }

    /// Stores one file of a version (`bytes` in memory).
    pub(crate) async fn put(&self, owner: &Resolved, put: Put<'_>, bytes: &[u8]) -> Result<FileRow, Error> {
        let staged = StagedBlob::from_bytes(self.ctx, bytes).await?;
        self.put_staged(owner, put, &staged).await
    }

    pub(crate) async fn put_staged(
        &self,
        owner: &Resolved,
        put: Put<'_>,
        staged: &StagedBlob,
    ) -> Result<FileRow, Error> {
        let metadata = put.metadata.to_string();
        add_staged_file(
            self.ctx,
            self.actor,
            owner,
            FileSpec {
                kind: self.kind,
                package: put.package,
                version: put.version,
                internal: false,
                metadata: &metadata,
                filename: put.filename,
                composite_key: put.key,
                content_type: put.content_type,
                lead: put.lead,
                existing: put.existing,
            },
            staged,
        )
        .await
    }

    /// Replaces the metadata of a version.
    pub(crate) async fn set_metadata(
        &self,
        owner: &Resolved,
        package: &str,
        version: &str,
        metadata: &serde_json::Value,
    ) -> Result<(), Error> {
        let (_, found) = self.find(owner, package, version).await?;
        let mut uow = self.ctx.write(self.actor).await?;
        store::set_version_metadata(uow.tx(), found.id, &metadata.to_string()).await?;
        uow.commit().await?;
        Ok(())
    }

    async fn find(
        &self,
        owner: &Resolved,
        package: &str,
        version: &str,
    ) -> Result<(store::PackageRow, store::VersionRow), Error> {
        let package_row = store::find_package(
            self.ctx.store().reader(),
            owner.row.id,
            self.kind.as_str(),
            &lower(package),
        )
        .await?
        .ok_or(Error::NotFound)?;
        let row = store::find_version(self.ctx.store().reader(), package_row.id, &lower(version))
            .await?
            .filter(|v| !v.is_internal)
            .ok_or(Error::NotFound)?;
        Ok((package_row, row))
    }

    /// Opens a file for download and counts it.
    pub(crate) async fn download(
        &self,
        owner: &Resolved,
        package: &str,
        version: &str,
        filename: &str,
        key: &str,
    ) -> Result<FileDownload, Error> {
        let (_, row) = self.find(owner, package, version).await?;
        let file = store::find_file(self.ctx.store().reader(), row.id, &lower(filename), key)
            .await?
            .ok_or(Error::NotFound)?;
        self.open(row.id, file).await
    }

    /// Opens a known file and counts the download.
    pub(crate) async fn open(
        &self,
        version: cove_store::ids::PackageVersionId,
        file: FileRow,
    ) -> Result<FileDownload, Error> {
        let reader = open_object(self.ctx, &file.sha256).await?;
        let mut uow = self.ctx.write(&Actor::System).await?;
        store::count_download(uow.tx(), version).await?;
        uow.commit().await?;
        Ok(FileDownload::new(file.into(), reader))
    }

    /// Opens a file of a version that the caller found in [`Registry::versions`] (counts the download).
    pub(crate) async fn open_in(
        &self,
        owner: &Resolved,
        ver: &Ver,
        file: &FileRow,
    ) -> Result<FileDownload, Error> {
        self.download(owner, &ver.package, &ver.version, &file.name, &file.composite_key)
            .await
    }

    /// Sets a property of a file.
    pub(crate) async fn set_file_property(
        &self,
        file: cove_store::ids::PackageFileId,
        name: &str,
        value: &str,
    ) -> Result<(), Error> {
        let mut uow = self.ctx.write(self.actor).await?;
        store::set_property(uow.tx(), "file", file.get(), name, value).await?;
        uow.commit().await?;
        Ok(())
    }

    /// The value of a property of a file.
    pub(crate) async fn file_property(
        &self,
        file: cove_store::ids::PackageFileId,
        name: &str,
    ) -> Result<Option<String>, Error> {
        Ok(store::properties(self.ctx.store().reader(), "file", file.get())
            .await?
            .into_iter()
            .find(|p| p.name == name)
            .map(|p| p.value))
    }

    /// Deletes a version; the package goes with its last version.
    pub(crate) async fn delete_version(
        &self,
        owner: &Resolved,
        package: &str,
        version: &str,
    ) -> Result<(), Error> {
        let (package_row, row) = self.find(owner, package, version).await?;
        let mut uow = self.ctx.write(self.actor).await?;
        store::delete_version(uow.tx(), row.id).await?;
        uow.publish(Event::PackageDeleted(PackageChange::new(
            owner.row.id,
            package_row.id,
            row.id,
            &package_row.kind,
            &package_row.name,
            &row.version,
            package_row.repository_id,
        )));
        if store::count_public_versions(uow.tx(), package_row.id).await? == 0 {
            store::delete_package(uow.tx(), package_row.id).await?;
        }
        uow.commit().await?;
        Ok(())
    }

    /// Deletes one file of a version; the version goes with its last file.
    pub(crate) async fn delete_file(
        &self,
        owner: &Resolved,
        package: &str,
        version: &str,
        filename: &str,
        key: &str,
    ) -> Result<(), Error> {
        let (_, row) = self.find(owner, package, version).await?;
        let file = store::find_file(self.ctx.store().reader(), row.id, &lower(filename), key)
            .await?
            .ok_or(Error::NotFound)?;
        let mut uow = self.ctx.write(self.actor).await?;
        store::delete_file(uow.tx(), file.id).await?;
        uow.commit().await?;
        if store::list_files(self.ctx.store().reader(), row.id, 1)
            .await?
            .is_empty()
        {
            self.delete_version(owner, package, version).await?;
        }
        Ok(())
    }

    /// Deletes every version of a package.
    pub(crate) async fn delete_package(&self, owner: &Resolved, package: &str) -> Result<(), Error> {
        super::delete_package(
            self.ctx,
            self.actor,
            super::PackageRef::new(&owner.row.name, self.kind, package),
        )
        .await
    }

    pub(crate) async fn package_row(
        &self,
        owner: &Resolved,
        package: &str,
    ) -> Result<store::PackageRow, Error> {
        store::find_package(
            self.ctx.store().reader(),
            owner.row.id,
            self.kind.as_str(),
            &lower(package),
        )
        .await?
        .ok_or(Error::NotFound)
    }

    /// The properties of a package, `name` -> `value`.
    pub(crate) async fn package_properties(
        &self,
        package: &store::PackageRow,
    ) -> Result<Vec<(String, String)>, Error> {
        Ok(
            store::properties(self.ctx.store().reader(), "package", package.id.get())
                .await?
                .into_iter()
                .map(|p| (p.name, p.value))
                .collect(),
        )
    }

    pub(crate) async fn set_package_property(
        &self,
        package: &store::PackageRow,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), Error> {
        let mut uow = self.ctx.write(self.actor).await?;
        match value {
            Some(value) => store::set_property(uow.tx(), "package", package.id.get(), name, value).await?,
            None => {
                store::delete_property(uow.tx(), "package", package.id.get(), name).await?;
            }
        }
        uow.commit().await?;
        Ok(())
    }
}

/// `Conflict` for a version that exists.
pub(crate) fn exists() -> Error {
    Error::conflict(codes::ALREADY_EXISTS)
}

pub(crate) fn invalid(field: &'static str) -> Error {
    Error::invalid(field, codes::INVALID)
}

/// The base URL of the instance without a trailing slash, and the registry root of an owner and a format:
/// `{base}/api/packages/{owner}/{format}`.
pub fn registry_url(ctx: &Ctx, owner: &str, format: &str) -> String {
    format!(
        "{}/api/packages/{}/{format}",
        ctx.base_url().trim_end_matches('/'),
        owner
    )
}

/// The `Read` check of an owner only; the answer of formats whose index is public information
/// (`NotFound` for owners the caller may not see).
pub async fn check_readable(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<(), Error> {
    resolve_owner(ctx, actor, owner, Access::Read).await.map(|_| ())
}
