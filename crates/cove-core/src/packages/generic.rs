//! Generic packages (E23.3): files by package name, version and file name, as Gitea's generic registry
//! serves them (`PUT/GET/DELETE /api/packages/{owner}/generic/{package}/{version}/{filename}`, in
//! `cove-transport`). A package that is no format of its own: archives, binaries, anything.
//!
//! Names and file names are letters, digits and `. _ - +` (up to 255 bytes); a version has no whitespace,
//! control characters or slashes. An upload streams ([`begin_upload`], [`GenericUpload::write`],
//! [`GenericUpload::finish`]): the permission and the names are checked before the first byte, the size
//! limit and the quota while bytes arrive and when the file is stored. A file name that the version has
//! already is a `Conflict` ([`codes::ALREADY_EXISTS`]); delete it first.

use cove_store::packages as store;

use super::blobs::{Existing, FileSpec, add_staged_file, open_object};
use super::{
    BlobWriter, FileDownload, PackageFile, PackageType, Resolved, lower, plain_name_ok, resolve_owner,
    version_ok,
};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, PackageChange};

/// A file of a generic package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenericFile {
    /// The owner's name.
    pub owner: String,
    /// The package name.
    pub package: String,
    /// The version.
    pub version: String,
    /// The file name.
    pub filename: String,
}

impl GenericFile {
    /// A reference.
    pub fn new(
        owner: impl Into<String>,
        package: impl Into<String>,
        version: impl Into<String>,
        filename: impl Into<String>,
    ) -> Self {
        Self {
            owner: owner.into(),
            package: package.into(),
            version: version.into(),
            filename: filename.into(),
        }
    }

    fn validate(&self) -> Result<(), Error> {
        let mut v = Validation::new();
        v.check(
            "package",
            if plain_name_ok(&self.package) {
                Ok(())
            } else {
                Err(codes::INVALID)
            },
        );
        v.check(
            "version",
            if version_ok(&self.version) {
                Ok(())
            } else {
                Err(codes::INVALID)
            },
        );
        v.check(
            "filename",
            if plain_name_ok(&self.filename) {
                Ok(())
            } else {
                Err(codes::INVALID)
            },
        );
        v.finish()
    }
}

/// An upload of one file in progress.
pub struct GenericUpload {
    ctx: Ctx,
    actor: Actor,
    owner: Resolved,
    target: GenericFile,
    content_type: String,
    writer: BlobWriter,
}

impl std::fmt::Debug for GenericUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenericUpload")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// Starts an upload: checks that the actor may publish for the owner, that the names are valid and that the
/// file does not exist yet.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `package`, `version`, `filename`;
/// `Conflict` [`codes::ALREADY_EXISTS`].
pub async fn begin_upload(
    ctx: &Ctx,
    actor: &Actor,
    target: GenericFile,
    content_type: Option<String>,
) -> Result<GenericUpload, Error> {
    let owner = resolve_owner(ctx, actor, &target.owner, Access::Write).await?;
    target.validate()?;
    if let Some(package) = store::find_package(
        ctx.store().reader(),
        owner.row.id,
        PackageType::Generic.as_str(),
        &lower(&target.package),
    )
    .await?
        && let Some(version) =
            store::find_version(ctx.store().reader(), package.id, &lower(&target.version)).await?
        && store::find_file(ctx.store().reader(), version.id, &lower(&target.filename), "")
            .await?
            .is_some()
    {
        return Err(Error::conflict(codes::ALREADY_EXISTS));
    }
    let writer = BlobWriter::new(ctx, None).await?;
    Ok(GenericUpload {
        ctx: ctx.clone(),
        actor: actor.clone(),
        owner,
        target,
        content_type: content_type
            .filter(|t| !t.trim().is_empty() && t.len() <= 255 && !t.chars().any(char::is_control))
            .unwrap_or_else(|| "application/octet-stream".to_owned()),
        writer,
    })
}

impl GenericUpload {
    /// Adds the next chunk (see [`BlobWriter::write`]).
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.writer.write(chunk).await
    }

    /// Stops the upload and removes what was staged.
    pub async fn abort(mut self) {
        self.writer.discard().await;
    }

    /// Completes the upload and stores the file. An empty file is accepted (as Gitea does).
    ///
    /// Errors: `Conflict` [`codes::QUOTA_EXCEEDED`], [`codes::ALREADY_EXISTS`].
    pub async fn finish(self) -> Result<PackageFile, Error> {
        let GenericUpload {
            ctx,
            actor,
            owner,
            target,
            content_type,
            writer,
        } = self;
        let staged = writer.finish().await?;
        let added = add_staged_file(
            &ctx,
            &actor,
            &owner,
            FileSpec {
                kind: PackageType::Generic,
                package: &target.package,
                version: &target.version,
                internal: false,
                metadata: "{}",
                filename: &target.filename,
                composite_key: "",
                content_type: &content_type,
                lead: false,
                existing: Existing::Conflict,
            },
            &staged,
        )
        .await?;
        Ok(added.into())
    }
}

/// Uploads a file that is in memory.
///
/// Errors: as [`begin_upload`] and [`GenericUpload::finish`].
pub async fn upload_bytes(
    ctx: &Ctx,
    actor: &Actor,
    target: GenericFile,
    content_type: Option<String>,
    content: &[u8],
) -> Result<PackageFile, Error> {
    let mut upload = begin_upload(ctx, actor, target, content_type).await?;
    upload.write(content).await?;
    upload.finish().await
}

async fn find(
    ctx: &Ctx,
    actor: &Actor,
    target: &GenericFile,
    access: Access,
) -> Result<(Resolved, store::PackageRow, store::VersionRow, store::FileRow), Error> {
    let owner = resolve_owner(ctx, actor, &target.owner, access).await?;
    let package = store::find_package(
        ctx.store().reader(),
        owner.row.id,
        PackageType::Generic.as_str(),
        &lower(&target.package),
    )
    .await?
    .ok_or(Error::NotFound)?;
    let version = store::find_version(ctx.store().reader(), package.id, &lower(&target.version))
        .await?
        .ok_or(Error::NotFound)?;
    let file = store::find_file(ctx.store().reader(), version.id, &lower(&target.filename), "")
        .await?
        .ok_or(Error::NotFound)?;
    Ok((owner, package, version, file))
}

/// Opens a file; counts the download.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn download(ctx: &Ctx, actor: &Actor, target: GenericFile) -> Result<FileDownload, Error> {
    let (_, _, version, file) = find(ctx, actor, &target, Access::Read).await?;
    let reader = open_object(ctx, &file.sha256).await?;
    let mut uow = ctx.write(&Actor::System).await?;
    store::count_download(uow.tx(), version.id).await?;
    uow.commit().await?;
    Ok(FileDownload::new(file.into(), reader))
}

/// Deletes a file; the version goes with its last file.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn delete_file(ctx: &Ctx, actor: &Actor, target: GenericFile) -> Result<(), Error> {
    let (owner, package, version, file) = find(ctx, actor, &target, Access::Write).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete_file(uow.tx(), file.id).await?;
    if store::list_files(uow.tx(), version.id, 1).await?.is_empty() {
        store::delete_version(uow.tx(), version.id).await?;
        uow.publish(Event::PackageDeleted(PackageChange::new(
            owner.row.id,
            package.id,
            version.id,
            &package.kind,
            &package.name,
            &version.version,
            package.repository_id,
        )));
    }
    uow.commit().await?;
    Ok(())
}
