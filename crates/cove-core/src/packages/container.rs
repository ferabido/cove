//! The container registry (E23.2): the functions behind the OCI distribution API (`/v2/`, in
//! `cove-transport`). Developer documentation: `docs/dev/packages.md`.
//!
//! # Model
//!
//! An image `owner/name` is a package of type `container` of the owner. Its blobs (layers, configs) are
//! files of the internal version `_upload` with the composite key `_blob`, named by their digest
//! (`sha256:...`). Each tag is a version; its files are the manifest (composite key `_manifest`, named by
//! the digest) and one `_blob` file for every blob the manifest names. A manifest pushed by digest makes a
//! version named by the digest. Deleting a manifest by digest deletes every version that holds it. A
//! blob of `_upload` that no manifest names is removed by the cleanup job after a day.
//!
//! # Deviations
//!
//! Tags are matched without regard to case (as Gitea does: the version is stored in lowercase for the
//! lookup, the case as pushed is kept). Only `sha256` digests are accepted. A blob that a manifest still
//! names cannot be deleted (`Unsupported`). Docker schema 1 manifests are refused.
//! Ported from Gitea (MIT): the URL layout and the internal-version idea of `routers/api/packages/container`
//! and `services/packages/container`, see THIRD-PARTY-NOTICES.md.

use cove_store::ids::{PackageVersionId, UserId};
use cove_store::packages::{self as store, BlobRow, FileRow, PackageRow, VersionRow};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::blobs::{Existing, FileSpec, add_staged_file, check_quota, open_object};
use super::{BlobWriter, PackageType, Resolved, StagedBlob, lower, resolve_owner};
use crate::actor::{Access, Actor};
use crate::attachments::io_error;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, PackageChange};

/// The internal version that holds the blobs of an image.
pub const UPLOAD_VERSION: &str = "_upload";
/// The composite key of blob files.
pub const BLOB_KEY: &str = "_blob";
/// The composite key of manifest files.
pub const MANIFEST_KEY: &str = "_manifest";

/// The largest manifest accepted, in bytes.
pub const MANIFEST_MAX: usize = 4 * 1024 * 1024;

/// Media types of manifests this registry accepts.
const MANIFEST_TYPES: [&str; 4] = [
    "application/vnd.docker.distribution.manifest.v2+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.oci.image.index.v1+json",
];

/// What went wrong, in the terms of the OCI distribution API's error codes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContainerError {
    /// An error of the services: authentication, rate limits, internal.
    Core(Error),
    /// `NAME_INVALID`.
    NameInvalid,
    /// `NAME_UNKNOWN`: no such image, or none the actor may see.
    NameUnknown,
    /// `BLOB_UNKNOWN`.
    BlobUnknown,
    /// `BLOB_UPLOAD_UNKNOWN`.
    UploadUnknown,
    /// `DIGEST_INVALID`.
    DigestInvalid,
    /// `MANIFEST_BLOB_UNKNOWN`: the manifest names a blob or manifest the image does not have.
    ManifestBlobUnknown,
    /// `MANIFEST_INVALID`.
    ManifestInvalid,
    /// `MANIFEST_UNKNOWN`.
    ManifestUnknown,
    /// `SIZE_INVALID`: the upload is too large.
    SizeInvalid,
    /// `TAG_INVALID`.
    TagInvalid,
    /// `UNSUPPORTED`.
    Unsupported,
    /// `DENIED`: the actor sees the image but may not change it.
    Denied,
    /// The offset of a chunk is not where the upload stands.
    RangeInvalid {
        /// How many bytes the upload has.
        size: u64,
    },
}

impl From<Error> for ContainerError {
    fn from(error: Error) -> Self {
        match error {
            Error::Forbidden => ContainerError::Denied,
            Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::TOO_LARGE) => {
                ContainerError::SizeInvalid
            }
            other => ContainerError::Core(other),
        }
    }
}

impl From<cove_store::StoreError> for ContainerError {
    fn from(error: cove_store::StoreError) -> Self {
        ContainerError::Core(error.into())
    }
}

/// An image: `owner/name`, where the name may have slashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    /// The owner's name.
    pub owner: String,
    /// The image name below the owner.
    pub image: String,
}

impl ImageRef {
    /// Reads `owner/name` (the part of the URL between `/v2/` and the endpoint).
    ///
    /// Errors: `NameInvalid`.
    pub fn parse(path: &str) -> Result<ImageRef, ContainerError> {
        let (owner, image) = path.split_once('/').ok_or(ContainerError::NameInvalid)?;
        if owner.is_empty() || !image.split('/').all(component_ok) || path.len() > 255 {
            return Err(ContainerError::NameInvalid);
        }
        Ok(ImageRef {
            owner: owner.to_owned(),
            image: image.to_owned(),
        })
    }

    /// `owner/name`.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.image)
    }
}

/// One path component of an image name: `[a-z0-9]+(?:(?:[._]|__|[-]*)[a-z0-9]+)*`.
fn component_ok(component: &str) -> bool {
    let bytes = component.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
    {
        return false;
    }
    if bytes
        .iter()
        .any(|b| b.is_ascii_uppercase() || !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
    {
        return false;
    }
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_alphanumeric() {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && !bytes[at].is_ascii_alphanumeric() {
            at += 1;
        }
        let run = &component[start..at];
        if !(run == "." || run == "_" || run == "__" || run.bytes().all(|b| b == b'-')) {
            return false;
        }
    }
    true
}

/// Whether `tag` is a valid tag: `[A-Za-z0-9_][A-Za-z0-9._-]{0,127}`.
pub fn tag_ok(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && (bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The digest in `text` (`sha256:` and 64 lowercase hexadecimal digits), or `None`.
pub fn parse_digest(text: &str) -> Option<&str> {
    let hex = text.strip_prefix("sha256:")?;
    (hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(text)
}

/// The image's package for `access`, and the owner.
async fn find_image(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    access: Access,
) -> Result<(Resolved, Option<PackageRow>), ContainerError> {
    if !image.image.split('/').all(component_ok) {
        return Err(ContainerError::NameInvalid);
    }
    let owner = match resolve_owner(ctx, actor, &image.owner, access).await {
        Ok(owner) => owner,
        Err(Error::NotFound) => return Err(ContainerError::NameUnknown),
        Err(other) => return Err(other.into()),
    };
    let package = store::find_package(
        ctx.store().reader(),
        owner.row.id,
        PackageType::Container.as_str(),
        &lower(&image.image),
    )
    .await?;
    Ok((owner, package))
}

async fn existing_image(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    access: Access,
) -> Result<(Resolved, PackageRow), ContainerError> {
    match find_image(ctx, actor, image, access).await? {
        (owner, Some(package)) => Ok((owner, package)),
        _ => Err(ContainerError::NameUnknown),
    }
}

/// A blob of an image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BlobInfo {
    /// The digest.
    pub digest: String,
    /// The size in bytes.
    pub size: u64,
}

fn blob_info(file: &FileRow) -> BlobInfo {
    BlobInfo {
        digest: file.name.clone(),
        size: u64::try_from(file.size).unwrap_or(0),
    }
}

/// The size of a blob of an image.
///
/// Errors: `NameUnknown`, `BlobUnknown`, `DigestInvalid`, `Core`.
pub async fn blob_stat(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    digest: &str,
) -> Result<BlobInfo, ContainerError> {
    let digest = parse_digest(digest).ok_or(ContainerError::DigestInvalid)?;
    let (_, package) = existing_image(ctx, actor, image, Access::Read).await?;
    let file = store::find_package_file(ctx.store().reader(), package.id, digest, BLOB_KEY)
        .await?
        .ok_or(ContainerError::BlobUnknown)?;
    Ok(blob_info(&file))
}

/// Opens a blob of an image.
///
/// Errors: as [`blob_stat`].
pub async fn blob_open(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    digest: &str,
) -> Result<(BlobInfo, crate::attachments::ByteStream), ContainerError> {
    let digest = parse_digest(digest).ok_or(ContainerError::DigestInvalid)?;
    let (_, package) = existing_image(ctx, actor, image, Access::Read).await?;
    let file = store::find_package_file(ctx.store().reader(), package.id, digest, BLOB_KEY)
        .await?
        .ok_or(ContainerError::BlobUnknown)?;
    Ok((
        blob_info(&file),
        crate::attachments::ByteStream::new(open_object(ctx, &file.sha256).await?),
    ))
}

/// The internal version of an image, made when missing.
async fn upload_version(
    uow: &mut crate::uow::UnitOfWork,
    package: &PackageRow,
    creator: Option<UserId>,
) -> Result<VersionRow, ContainerError> {
    if let Some(found) = store::find_version(uow.tx(), package.id, UPLOAD_VERSION).await? {
        return Ok(found);
    }
    let now = uow.now();
    let id = store::insert_version(
        uow.tx(),
        &store::NewVersion {
            package: package.id,
            version: UPLOAD_VERSION,
            lower_version: UPLOAD_VERSION,
            creator,
            internal: true,
            metadata: "{}",
            now,
        },
    )
    .await?;
    Ok(store::get_version(uow.tx(), id).await?.ok_or(Error::Internal)?)
}

/// Makes a file of `version` for an existing blob (nothing when the version has the file already).
#[allow(clippy::too_many_arguments)]
async fn link_blob(
    uow: &mut crate::uow::UnitOfWork,
    owner: UserId,
    version: PackageVersionId,
    blob: &BlobRow,
    name: &str,
    composite: &str,
    content_type: &str,
    lead: bool,
) -> Result<FileRow, ContainerError> {
    if let Some(found) = store::find_file(uow.tx(), version, &lower(name), composite).await? {
        return Ok(found);
    }
    check_quota(uow.tx(), owner, Some(blob), u64::try_from(blob.size).unwrap_or(0)).await?;
    let now = uow.now();
    let id = store::insert_file(
        uow.tx(),
        &store::NewFile {
            version,
            blob: blob.id,
            name,
            lower_name: &lower(name),
            composite_key: composite,
            content_type,
            is_lead: lead,
            now,
        },
    )
    .await?;
    Ok(store::get_file(uow.tx(), id).await?.ok_or(Error::Internal)?)
}

/// A started upload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UploadSession {
    /// The name in URLs.
    pub uuid: String,
    /// The bytes it has.
    pub size: u64,
}

/// The result of starting an upload.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Started {
    /// The blob of a mount request was linked: nothing to upload.
    Mounted(BlobInfo),
    /// A session; send the bytes to it.
    Session(UploadSession),
}

fn new_uuid() -> Result<String, Error> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Internal)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Starts an upload for an image (the image is made when it is new), or with `mount` (a digest and the
/// image it comes from) links a blob the actor may read.
///
/// Errors: `NameInvalid`, `NameUnknown`, `Denied`, `DigestInvalid`, `Core`.
pub async fn start_upload(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    mount: Option<(&str, &ImageRef)>,
) -> Result<Started, ContainerError> {
    let (owner, package) = find_image(ctx, actor, image, Access::Write).await?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let package = match package {
        Some(found) => found,
        None => {
            let id = store::insert_package(
                uow.tx(),
                owner.row.id,
                PackageType::Container.as_str(),
                &image.image,
                &lower(&image.image),
                now,
            )
            .await?;
            store::get_package(uow.tx(), id).await?.ok_or(Error::Internal)?
        }
    };
    if let Some((digest, from)) = mount {
        let digest = parse_digest(digest).ok_or(ContainerError::DigestInvalid)?;
        if let Ok((_, source)) = existing_image(ctx, actor, from, Access::Read).await
            && let Some(file) = store::find_package_file(uow.tx(), source.id, digest, BLOB_KEY).await?
        {
            let blob = store::get_blob_by_sha256(uow.tx(), &file.sha256)
                .await?
                .ok_or(Error::Internal)?;
            let version = upload_version(&mut uow, &package, actor.user_id()).await?;
            let linked = link_blob(
                &mut uow,
                owner.row.id,
                version.id,
                &blob,
                digest,
                BLOB_KEY,
                "",
                false,
            )
            .await?;
            uow.commit().await?;
            let _ = linked;
            return Ok(Started::Mounted(BlobInfo {
                digest: digest.to_owned(),
                size: u64::try_from(blob.size).unwrap_or(0),
            }));
        }
    }
    let writer = BlobWriter::new(ctx, None).await?;
    let path = writer.path().to_string_lossy().into_owned();
    writer.pause().await?;
    let uuid = new_uuid()?;
    store::insert_upload(uow.tx(), &uuid, package.id, actor.user_id(), &path, now).await?;
    uow.commit().await?;
    Ok(Started::Session(UploadSession { uuid, size: 0 }))
}

async fn find_session(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    uuid: &str,
) -> Result<(Resolved, PackageRow, store::UploadRow), ContainerError> {
    let (owner, package) = existing_image(ctx, actor, image, Access::Write).await?;
    let row = store::get_upload(ctx.store().reader(), uuid)
        .await?
        .filter(|row| row.package_id == package.id)
        .ok_or(ContainerError::UploadUnknown)?;
    Ok((owner, package, row))
}

/// How far an upload is.
///
/// Errors: `NameUnknown`, `UploadUnknown`, `Denied`, `Core`.
pub async fn upload_status(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    uuid: &str,
) -> Result<UploadSession, ContainerError> {
    let (_, _, row) = find_session(ctx, actor, image, uuid).await?;
    Ok(UploadSession {
        uuid: row.uuid,
        size: u64::try_from(row.size).unwrap_or(0),
    })
}

/// An upload session that bytes are added to in one request.
pub struct UploadWriter {
    ctx: Ctx,
    actor: Actor,
    owner: Resolved,
    package: PackageRow,
    row: store::UploadRow,
    writer: BlobWriter,
}

impl std::fmt::Debug for UploadWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadWriter")
            .field("uuid", &self.row.uuid)
            .finish_non_exhaustive()
    }
}

/// Opens an upload session to add bytes. With `offset` (a `Content-Range` start) the session must be at
/// exactly that size.
///
/// Errors: `NameUnknown`, `UploadUnknown`, `Denied`, `RangeInvalid`, `Core`.
pub async fn open_upload(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    uuid: &str,
    offset: Option<u64>,
) -> Result<UploadWriter, ContainerError> {
    let (owner, package, row) = find_session(ctx, actor, image, uuid).await?;
    let size = u64::try_from(row.size).unwrap_or(0);
    if offset.is_some_and(|o| o != size) {
        return Err(ContainerError::RangeInvalid { size });
    }
    let writer = BlobWriter::new(ctx, Some((row.staging.clone().into(), size))).await?;
    Ok(UploadWriter {
        ctx: ctx.clone(),
        actor: actor.clone(),
        owner,
        package,
        row,
        writer,
    })
}

impl UploadWriter {
    /// Adds a chunk. Over the size limit the session is dropped.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), ContainerError> {
        if let Err(error) = self.writer.write(chunk).await {
            self.drop_session().await;
            return Err(error.into());
        }
        Ok(())
    }

    async fn drop_session(&mut self) {
        self.writer.discard().await;
        if let Ok(mut uow) = self.ctx.write(&Actor::System).await {
            let _ = store::delete_upload(uow.tx(), self.row.id).await;
            let _ = uow.commit().await;
        }
    }

    /// Ends the request and keeps the session: records how many bytes it has.
    pub async fn pause(self) -> Result<UploadSession, ContainerError> {
        let UploadWriter { ctx, writer, row, .. } = self;
        let size = writer.pause().await?;
        let mut uow = ctx.write(&Actor::System).await?;
        let now = uow.now();
        store::set_upload_size(uow.tx(), row.id, i64::try_from(size).unwrap_or(i64::MAX), now).await?;
        uow.commit().await?;
        Ok(UploadSession { uuid: row.uuid, size })
    }

    /// Cancels the session and removes what it staged.
    pub async fn cancel(mut self) -> Result<(), ContainerError> {
        self.drop_session().await;
        Ok(())
    }

    /// Completes the upload: checks the digest and stores the blob as a file of the image. The session
    /// is over afterwards, also when the digest does not match.
    ///
    /// Errors: `DigestInvalid` (not a digest, or the content has another), `Core` with
    /// `Conflict` [`codes::QUOTA_EXCEEDED`].
    pub async fn finish(mut self, digest: &str) -> Result<BlobInfo, ContainerError> {
        let Some(expected) = parse_digest(digest).map(str::to_owned) else {
            self.drop_session().await;
            return Err(ContainerError::DigestInvalid);
        };
        let session = self.row.id;
        let UploadWriter {
            ctx,
            actor,
            owner,
            package,
            writer,
            ..
        } = self;
        let staged: StagedBlob = writer.finish().await?;
        let dropped = async |ctx: &Ctx| -> Result<(), ContainerError> {
            let mut uow = ctx.write(&Actor::System).await?;
            store::delete_upload(uow.tx(), session).await?;
            uow.commit().await?;
            Ok(())
        };
        if format!("sha256:{}", staged.sha256) != expected {
            dropped(&ctx).await?;
            return Err(ContainerError::DigestInvalid);
        }
        let size = staged.size;
        let added = add_staged_file(
            &ctx,
            &actor,
            &owner,
            FileSpec {
                kind: PackageType::Container,
                package: &package.name,
                version: UPLOAD_VERSION,
                internal: true,
                metadata: "{}",
                filename: &expected,
                composite_key: BLOB_KEY,
                content_type: "application/octet-stream",
                lead: false,
                existing: Existing::Keep,
            },
            &staged,
        )
        .await;
        dropped(&ctx).await?;
        added?;
        Ok(BlobInfo {
            digest: expected,
            size,
        })
    }
}

/// A manifest as pushed or pulled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestContent {
    /// The digest of the content.
    pub digest: String,
    /// The media type.
    pub media_type: String,
    /// The content.
    pub content: Vec<u8>,
}

/// What a manifest push made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ManifestInfo {
    /// The digest of the content.
    pub digest: String,
    /// The media type.
    pub media_type: String,
}

fn descriptors<'a>(manifest: &'a Value, key: &str) -> Vec<&'a Value> {
    manifest
        .get(key)
        .and_then(Value::as_array)
        .map(|list| list.iter().collect())
        .unwrap_or_default()
}

/// Pushes a manifest by tag or by digest.
///
/// Errors: `NameInvalid`, `Denied`, `TagInvalid`, `DigestInvalid` (a digest reference that is not the
/// content's), `ManifestInvalid`, `ManifestBlobUnknown`, `Core` with `Conflict`
/// [`codes::QUOTA_EXCEEDED`].
pub async fn put_manifest(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    reference: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<ManifestInfo, ContainerError> {
    let by_digest = reference.starts_with("sha256:");
    if by_digest {
        parse_digest(reference).ok_or(ContainerError::DigestInvalid)?;
    } else if !tag_ok(reference) {
        return Err(ContainerError::TagInvalid);
    }
    if body.len() > MANIFEST_MAX || body.is_empty() {
        return Err(ContainerError::ManifestInvalid);
    }
    let manifest: Value = serde_json::from_slice(body).map_err(|_| ContainerError::ManifestInvalid)?;
    let declared = manifest.get("mediaType").and_then(Value::as_str);
    let header = content_type.map(|t| t.split(';').next().unwrap_or("").trim());
    let media_type = match (declared, header) {
        (Some(d), Some(h)) if d != h => return Err(ContainerError::ManifestInvalid),
        (Some(d), _) => d,
        (None, Some(h)) => h,
        (None, None) => return Err(ContainerError::ManifestInvalid),
    }
    .to_owned();
    if !MANIFEST_TYPES.contains(&media_type.as_str()) {
        return Err(ContainerError::ManifestInvalid);
    }
    let is_index = media_type.ends_with("index.v1+json") || media_type.ends_with("manifest.list.v2+json");
    if is_index != manifest.get("manifests").is_some_and(Value::is_array) {
        return Err(ContainerError::ManifestInvalid);
    }
    if !is_index && !manifest.get("layers").is_some_and(Value::is_array) {
        return Err(ContainerError::ManifestInvalid);
    }

    let staged = StagedBlob::from_bytes(ctx, body).await?;
    let digest = format!("sha256:{}", staged.sha256);
    if by_digest && reference != digest {
        return Err(ContainerError::DigestInvalid);
    }

    let (owner, package) = find_image(ctx, actor, image, Access::Write).await?;
    let files = ctx.files();
    let _shared = files.gate().read().await;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let package = match package {
        Some(found) => found,
        None => {
            let id = store::insert_package(
                uow.tx(),
                owner.row.id,
                PackageType::Container.as_str(),
                &image.image,
                &lower(&image.image),
                now,
            )
            .await?;
            store::get_package(uow.tx(), id).await?.ok_or(Error::Internal)?
        }
    };

    // What the manifest names must be in the image: blobs for an image manifest, manifests for an index.
    let mut wanted: Vec<(String, &'static str)> = Vec::new();
    if is_index {
        for entry in descriptors(&manifest, "manifests") {
            let d = entry.get("digest").and_then(Value::as_str).and_then(parse_digest);
            wanted.push((d.ok_or(ContainerError::ManifestInvalid)?.to_owned(), MANIFEST_KEY));
        }
    } else {
        let config = manifest
            .get("config")
            .and_then(|c| c.get("digest"))
            .and_then(Value::as_str);
        let layers = descriptors(&manifest, "layers");
        for d in config.into_iter().chain(
            layers
                .iter()
                .filter(|l| {
                    l.get("urls")
                        .is_none_or(|u| u.as_array().is_none_or(Vec::is_empty))
                })
                .filter_map(|l| l.get("digest").and_then(Value::as_str)),
        ) {
            wanted.push((
                parse_digest(d).ok_or(ContainerError::ManifestInvalid)?.to_owned(),
                BLOB_KEY,
            ));
        }
    }
    let mut referenced: Vec<(FileRow, &'static str)> = Vec::new();
    for (wanted_digest, key) in &wanted {
        let found = store::find_package_file(uow.tx(), package.id, wanted_digest, key)
            .await?
            .ok_or(ContainerError::ManifestBlobUnknown)?;
        referenced.push((found, key));
    }

    let lower_version = lower(reference);
    let (version, created) = match store::find_version(uow.tx(), package.id, &lower_version).await? {
        Some(found) if !found.is_internal => {
            // A tag pushed again: the new manifest replaces the files of the old one.
            for file in store::list_files(uow.tx(), found.id, 10_000).await? {
                store::delete_file(uow.tx(), file.id).await?;
            }
            (found, false)
        }
        Some(_) => return Err(ContainerError::TagInvalid),
        None => {
            let id = store::insert_version(
                uow.tx(),
                &store::NewVersion {
                    package: package.id,
                    version: reference,
                    lower_version: &lower_version,
                    creator: actor.user_id(),
                    internal: false,
                    metadata: "{}",
                    now,
                },
            )
            .await?;
            (
                store::get_version(uow.tx(), id).await?.ok_or(Error::Internal)?,
                true,
            )
        }
    };

    let known = store::get_blob_by_sha256(uow.tx(), &staged.sha256).await?;
    check_quota(uow.tx(), owner.row.id, known.as_ref(), staged.size).await?;
    files
        .object_store()
        .put(&staged.sha256, staged.path())
        .await
        .map_err(io_error)?;
    let blob = store::insert_blob(
        uow.tx(),
        &store::NewBlob {
            sha256: &staged.sha256,
            size: i64::try_from(staged.size).unwrap_or(i64::MAX),
            md5: &staged.md5,
            sha1: &staged.sha1,
            sha512: &staged.sha512,
            now,
        },
    )
    .await?;
    let manifest_file = link_blob(
        &mut uow,
        owner.row.id,
        version.id,
        &blob,
        &digest,
        MANIFEST_KEY,
        &media_type,
        true,
    )
    .await?;
    if let Some(subject) = manifest
        .get("subject")
        .and_then(|s| s.get("digest"))
        .and_then(Value::as_str)
    {
        store::set_property(
            uow.tx(),
            "file",
            manifest_file.id.get(),
            "container.subject",
            subject,
        )
        .await?;
    }
    let artifact_type = manifest.get("artifactType").and_then(Value::as_str).or_else(|| {
        manifest
            .get("config")
            .and_then(|c| c.get("mediaType"))
            .and_then(Value::as_str)
    });
    if let Some(artifact_type) = artifact_type {
        store::set_property(
            uow.tx(),
            "file",
            manifest_file.id.get(),
            "container.artifact_type",
            artifact_type,
        )
        .await?;
    }
    for (file, key) in &referenced {
        if *key == BLOB_KEY {
            let blob = store::get_blob_by_sha256(uow.tx(), &file.sha256)
                .await?
                .ok_or(Error::Internal)?;
            link_blob(
                &mut uow,
                owner.row.id,
                version.id,
                &blob,
                &file.name,
                BLOB_KEY,
                "application/octet-stream",
                false,
            )
            .await?;
        }
    }
    let metadata = json!({
        "digest": digest,
        "media_type": media_type,
        "kind": if is_index { "index" } else { "image" },
        "size": body.len(),
        "references": wanted.len(),
    });
    store::set_version_metadata(uow.tx(), version.id, &metadata.to_string()).await?;
    if created {
        uow.publish(Event::PackageCreated(PackageChange::new(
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
    Ok(ManifestInfo { digest, media_type })
}

async fn manifest_file(ctx: &Ctx, package: &PackageRow, reference: &str) -> Result<FileRow, ContainerError> {
    let file = if reference.starts_with("sha256:") {
        let digest = parse_digest(reference).ok_or(ContainerError::DigestInvalid)?;
        store::find_package_file(ctx.store().reader(), package.id, digest, MANIFEST_KEY).await?
    } else {
        if !tag_ok(reference) {
            return Err(ContainerError::TagInvalid);
        }
        match store::find_version(ctx.store().reader(), package.id, &lower(reference)).await? {
            Some(version) if !version.is_internal => {
                let files = store::list_files(ctx.store().reader(), version.id, 10_000).await?;
                files.into_iter().find(|f| f.composite_key == MANIFEST_KEY)
            }
            _ => None,
        }
    };
    file.ok_or(ContainerError::ManifestUnknown)
}

/// Reads a manifest by tag or digest.
///
/// Errors: `NameUnknown`, `ManifestUnknown`, `TagInvalid`, `DigestInvalid`, `Core`.
pub async fn get_manifest(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    reference: &str,
) -> Result<ManifestContent, ContainerError> {
    let (_, package) = existing_image(ctx, actor, image, Access::Read).await?;
    let file = manifest_file(ctx, &package, reference).await?;
    let mut reader = open_object(ctx, &file.sha256).await?;
    let mut content = Vec::new();
    (&mut reader)
        .take(MANIFEST_MAX as u64 + 1)
        .read_to_end(&mut content)
        .await
        .map_err(io_error)?;
    Ok(ManifestContent {
        digest: file.name,
        media_type: file.content_type,
        content,
    })
}

/// The digest and media type of a manifest, without its content.
///
/// Errors: as [`get_manifest`].
pub async fn stat_manifest(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    reference: &str,
) -> Result<(ManifestInfo, u64), ContainerError> {
    let (_, package) = existing_image(ctx, actor, image, Access::Read).await?;
    let file = manifest_file(ctx, &package, reference).await?;
    Ok((
        ManifestInfo {
            digest: file.name,
            media_type: file.content_type,
        },
        u64::try_from(file.size).unwrap_or(0),
    ))
}

/// Deletes a manifest: by tag the tag's version, by digest every version that holds the manifest.
///
/// Errors: `NameUnknown`, `ManifestUnknown`, `Denied`, `Core`.
pub async fn delete_manifest(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    reference: &str,
) -> Result<(), ContainerError> {
    let (owner, package) = existing_image(ctx, actor, image, Access::Write).await?;
    let versions: Vec<VersionRow> = if reference.starts_with("sha256:") {
        let digest = parse_digest(reference).ok_or(ContainerError::DigestInvalid)?;
        store::versions_with_file(ctx.store().reader(), package.id, digest, MANIFEST_KEY).await?
    } else {
        if !tag_ok(reference) {
            return Err(ContainerError::TagInvalid);
        }
        store::find_version(ctx.store().reader(), package.id, &lower(reference))
            .await?
            .filter(|v| !v.is_internal)
            .into_iter()
            .collect()
    };
    if versions.is_empty() {
        return Err(ContainerError::ManifestUnknown);
    }
    let mut uow = ctx.write(actor).await?;
    for version in versions {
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

/// Deletes a blob of an image; one that a manifest names stays (`Unsupported`).
///
/// Errors: `NameUnknown`, `BlobUnknown`, `Unsupported`, `Denied`, `Core`.
pub async fn delete_blob(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    digest: &str,
) -> Result<(), ContainerError> {
    let digest = parse_digest(digest).ok_or(ContainerError::DigestInvalid)?;
    let (_, package) = existing_image(ctx, actor, image, Access::Write).await?;
    let file = store::find_package_file(ctx.store().reader(), package.id, digest, BLOB_KEY)
        .await?
        .ok_or(ContainerError::BlobUnknown)?;
    if store::blob_referenced_by_public_version(ctx.store().reader(), package.id, file.blob_id).await? {
        return Err(ContainerError::Unsupported);
    }
    let mut uow = ctx.write(actor).await?;
    store::delete_file(uow.tx(), file.id).await?;
    uow.commit().await?;
    Ok(())
}

/// A page of tags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TagList {
    /// The image name.
    pub name: String,
    /// The tags, in order.
    pub tags: Vec<String>,
    /// Whether more follow.
    pub more: bool,
}

/// The tags of an image, `n` at most, after `last`.
///
/// Errors: `NameUnknown`, `Core`.
pub async fn list_tags(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    n: Option<u32>,
    last: Option<&str>,
) -> Result<TagList, ContainerError> {
    let (_, package) = existing_image(ctx, actor, image, Access::Read).await?;
    let limit = n.unwrap_or(1000).min(1000);
    if limit == 0 {
        return Ok(TagList {
            name: image.full_name(),
            tags: Vec::new(),
            more: false,
        });
    }
    let rows = store::tag_versions(ctx.store().reader(), package.id, last, limit + 1).await?;
    let more = rows.len() > limit as usize;
    Ok(TagList {
        name: image.full_name(),
        tags: rows.into_iter().take(limit as usize).map(|r| r.version).collect(),
        more,
    })
}

/// The images the actor may see, `n` at most, after `last` (`owner/name` in lowercase).
///
/// Errors: `Core`.
pub async fn catalog(
    ctx: &Ctx,
    actor: &Actor,
    n: Option<u32>,
    last: Option<&str>,
) -> Result<(Vec<String>, bool), ContainerError> {
    match actor {
        Actor::DeployKey(_) => return Err(Error::Forbidden.into()),
        Actor::Token(_) => actor.require_scope(super::scope(Access::Read))?,
        Actor::Anonymous if ctx.instance().require_sign_in => return Err(Error::Unauthenticated.into()),
        _ => {}
    }
    let visible = match actor {
        Actor::System => store::Visible::All,
        Actor::User(user) if user.is_admin() => store::Visible::All,
        Actor::Token(token) if token.is_admin() => store::Visible::All,
        Actor::User(user) => store::Visible::SignedIn(user.id()),
        Actor::Token(token) => store::Visible::SignedIn(token.user()),
        _ => store::Visible::Public,
    };
    let limit = n.unwrap_or(100).min(1000);
    if limit == 0 {
        return Ok((Vec::new(), false));
    }
    let after = last.map(|l| (l.to_lowercase(), 0_i64));
    let rows = store::catalog(
        ctx.store().reader(),
        store::CatalogFilter {
            kind: PackageType::Container.as_str(),
            visible,
            after: after.as_ref().map(|(n, i)| (n.as_str(), *i)),
            limit: limit + 1,
        },
    )
    .await?;
    let more = rows.len() > limit as usize;
    Ok((
        rows.into_iter()
            .take(limit as usize)
            .map(|r| format!("{}/{}", r.owner_name, r.name))
            .collect(),
        more,
    ))
}

/// A descriptor in an image index of referrers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    /// The media type.
    pub media_type: String,
    /// The digest.
    pub digest: String,
    /// The size in bytes.
    pub size: u64,
    /// The artifact type, when the manifest has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_type: Option<String>,
}

/// The manifests of an image whose `subject` is `digest`, at most 500.
///
/// Errors: `NameUnknown`, `DigestInvalid`, `Core`.
pub async fn referrers(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    digest: &str,
    artifact_type: Option<&str>,
) -> Result<Vec<Descriptor>, ContainerError> {
    let digest = parse_digest(digest).ok_or(ContainerError::DigestInvalid)?;
    let (_, package) = existing_image(ctx, actor, image, Access::Read).await?;
    let files = store::files_with_property(
        ctx.store().reader(),
        package.id,
        "container.subject",
        digest,
        MANIFEST_KEY,
        500,
    )
    .await?;
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for file in files {
        if !seen.insert(file.name.clone()) {
            continue;
        }
        let properties = store::properties(ctx.store().reader(), "file", file.id.get()).await?;
        let kind = properties
            .into_iter()
            .find(|p| p.name == "container.artifact_type")
            .map(|p| p.value);
        if artifact_type.is_some_and(|wanted| kind.as_deref() != Some(wanted)) {
            continue;
        }
        found.push(Descriptor {
            media_type: file.content_type,
            digest: file.name,
            size: u64::try_from(file.size).unwrap_or(0),
            artifact_type: kind,
        });
    }
    Ok(found)
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn names_and_tags() {
        for ok in ["a", "ab-c", "a.b", "a_b", "a__b", "a--b", "x1/y2"] {
            assert!(ImageRef::parse(&format!("o/{ok}")).is_ok(), "{ok}");
        }
        for bad in ["", "A", "a..b", "a._b", "-a", "a-", "a___b", "a//b", "a b"] {
            assert!(ImageRef::parse(&format!("o/{bad}")).is_err(), "{bad}");
        }
        assert!(ImageRef::parse("justone").is_err());
        assert!(tag_ok("latest") && tag_ok("v1.2-rc_1") && tag_ok("_x"));
        assert!(!tag_ok("") && !tag_ok(".x") && !tag_ok("a:b") && !tag_ok(&"x".repeat(129)));
        let digest = format!("sha256:{}", "a".repeat(64));
        assert!(parse_digest(&digest).is_some());
        assert!(parse_digest("sha256:ABC").is_none() && parse_digest("md5:abc").is_none());
    }
}
