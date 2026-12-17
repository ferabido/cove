//! Staging uploads, hashing them and making the rows of files and blobs. The bytes go to the object store
//! of the attachments; see [`crate::attachments`] for how objects are shared and cleaned up.

use std::path::PathBuf;

use cove_store::ids::UserId;
use cove_store::packages::{self as store, FileRow};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{PackageType, Resolved, lower};
use crate::actor::Actor;
use crate::attachments::{ByteStream, ObjectReader, io_error};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, PackageChange};

/// The largest blob when the instance sets no limit: 16 GiB.
const HARD_MAX_BYTES: u64 = 16 * 1024 * 1024 * 1024;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A finished upload in the staging area, with its digests. Dropping it removes the staged file (after
/// `add_staged_file` the file is gone already).
#[derive(Debug)]
pub struct StagedBlob {
    path: PathBuf,
    /// SHA-256, lowercase hexadecimal.
    pub sha256: String,
    /// SHA-512, lowercase hexadecimal.
    pub sha512: String,
    /// SHA-1, lowercase hexadecimal.
    pub sha1: String,
    /// MD5, lowercase hexadecimal.
    pub md5: String,
    /// The size in bytes.
    pub size: u64,
}

impl Drop for StagedBlob {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl StagedBlob {
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Stages `content` that is in memory.
    pub(crate) async fn from_bytes(ctx: &Ctx, content: &[u8]) -> Result<StagedBlob, Error> {
        let mut writer = BlobWriter::new(ctx, None).await?;
        writer.write(content).await?;
        writer.finish().await
    }

    /// Hashes a staged file in full (an upload that arrived in several requests).
    pub(crate) async fn from_file(path: PathBuf, owned: bool) -> Result<StagedBlob, Error> {
        let mut file = tokio::fs::File::open(&path).await.map_err(io_error)?;
        let (mut a, mut b, mut c, mut d) = (Sha256::new(), Sha512::new(), Sha1::new(), Md5::new());
        let mut size = 0_u64;
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer).await.map_err(io_error)?;
            if read == 0 {
                break;
            }
            a.update(&buffer[..read]);
            b.update(&buffer[..read]);
            c.update(&buffer[..read]);
            d.update(&buffer[..read]);
            size += read as u64;
        }
        let staged = StagedBlob {
            path,
            sha256: hex(&a.finalize()),
            sha512: hex(&b.finalize()),
            sha1: hex(&c.finalize()),
            md5: hex(&d.finalize()),
            size,
        };
        if !owned {
            // The caller keeps the file of its upload session until the blob is stored: moving the file
            // out of the staging area happens in `add_staged_file`.
        }
        Ok(staged)
    }
}

/// An upload in progress: bytes arrive with [`write`](Self::write), [`finish`](Self::finish) hashes them.
///
/// The size limit (the instance setting `max_upload_size_mb`) is enforced while chunks arrive. Dropping a
/// writer that made its own file removes the file; one made with `resume` leaves it.
pub struct BlobWriter {
    path: PathBuf,
    file: Option<tokio::fs::File>,
    owned: bool,
    hashing: bool,
    hashers: (Sha256, Sha512, Sha1, Md5),
    size: u64,
    limit: u64,
}

impl std::fmt::Debug for BlobWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobWriter")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Drop for BlobWriter {
    fn drop(&mut self) {
        if self.owned && self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl BlobWriter {
    /// Starts a new upload, or with `existing` (the staged file of an upload session and its size) goes on
    /// with it.
    pub(crate) async fn new(ctx: &Ctx, existing: Option<(PathBuf, u64)>) -> Result<BlobWriter, Error> {
        let limit = crate::limits::upload_limit_bytes(ctx).unwrap_or(HARD_MAX_BYTES);
        let (path, size, owned) = match existing {
            Some((path, size)) => (path, size, false),
            None => {
                let path = ctx.files().object_store().staging_path();
                if let Some(dir) = path.parent() {
                    tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
                }
                (path, 0, true)
            }
        };
        let file = if owned {
            tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .await
        } else {
            tokio::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&path)
                .await
        }
        .map_err(io_error)?;
        Ok(BlobWriter {
            path,
            file: Some(file),
            owned,
            hashing: size == 0,
            hashers: (Sha256::new(), Sha512::new(), Sha1::new(), Md5::new()),
            size,
            limit,
        })
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// The bytes written so far, including those of an earlier request of the same session.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Adds the next chunk. The chunk that crosses the limit fails the upload with `Invalid` on `file`
    /// (`too_large`) and removes what was staged.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        let total = self.size.saturating_add(chunk.len() as u64);
        if total > self.limit {
            self.discard().await;
            return Err(Error::invalid("file", codes::TOO_LARGE));
        }
        let Some(file) = self.file.as_mut() else {
            return Err(Error::Internal);
        };
        if self.hashing {
            self.hashers.0.update(chunk);
            self.hashers.1.update(chunk);
            self.hashers.2.update(chunk);
            self.hashers.3.update(chunk);
        }
        file.write_all(chunk).await.map_err(io_error)?;
        self.size = total;
        Ok(())
    }

    /// Removes what was staged, also for a resumed upload.
    pub async fn discard(&mut self) {
        if self.file.take().is_some() {
            let _ = tokio::fs::remove_file(&self.path).await;
        }
    }

    /// Ends this request but keeps the staged file (an upload session goes on in the next request).
    pub(crate) async fn pause(mut self) -> Result<u64, Error> {
        if let Some(mut file) = self.file.take() {
            file.flush().await.map_err(io_error)?;
        }
        Ok(self.size)
    }

    /// Completes the upload: the digests of the whole content.
    pub async fn finish(mut self) -> Result<StagedBlob, Error> {
        let Some(mut file) = self.file.take() else {
            return Err(Error::Internal);
        };
        file.flush().await.map_err(io_error)?;
        file.sync_all().await.map_err(io_error)?;
        drop(file);
        let path = self.path.clone();
        if self.hashing {
            let (a, b, c, d) = std::mem::take(&mut self.hashers);
            return Ok(StagedBlob {
                path,
                sha256: hex(&a.finalize()),
                sha512: hex(&b.finalize()),
                sha1: hex(&c.finalize()),
                md5: hex(&d.finalize()),
                size: self.size,
            });
        }
        StagedBlob::from_file(path, self.owned).await
    }
}

/// How a file that exists already is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Existing {
    /// `Conflict` [`codes::ALREADY_EXISTS`].
    Conflict,
    /// Keep the file as it is.
    Keep,
}

/// Refuses what would take an owner over its quota: `size` bytes of a blob the owner does not use yet.
pub(crate) async fn check_quota(
    tx: &mut cove_store::WriteTx,
    owner: UserId,
    known: Option<&store::BlobRow>,
    size: u64,
) -> Result<(), Error> {
    let quota = u64::try_from(store::quota(&mut *tx, owner).await?).unwrap_or(0);
    if quota == 0 {
        return Ok(());
    }
    let cost = match known {
        Some(blob) if store::owner_has_blob(&mut *tx, owner, blob.id).await? => 0,
        _ => size,
    };
    let used = u64::try_from(store::owner_usage(&mut *tx, owner).await?).unwrap_or(0);
    if used.saturating_add(cost) > quota {
        return Err(Error::conflict(codes::QUOTA_EXCEEDED));
    }
    Ok(())
}

/// What to add: the package, the version and the file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FileSpec<'a> {
    pub(crate) kind: PackageType,
    pub(crate) package: &'a str,
    pub(crate) version: &'a str,
    pub(crate) internal: bool,
    pub(crate) metadata: &'a str,
    pub(crate) filename: &'a str,
    pub(crate) composite_key: &'a str,
    pub(crate) content_type: &'a str,
    pub(crate) lead: bool,
    pub(crate) existing: Existing,
}

/// Stores a staged blob as a file of a version of an owner's package, making the package and the version
/// when they are new. Checks the quota. The staged file is moved into the object store.
///
/// Errors: `Conflict` [`codes::QUOTA_EXCEEDED`], [`codes::ALREADY_EXISTS`] (a file of that name and key).
pub(crate) async fn add_staged_file(
    ctx: &Ctx,
    actor: &Actor,
    owner: &Resolved,
    spec: FileSpec<'_>,
    staged: &StagedBlob,
) -> Result<FileRow, Error> {
    let files = ctx.files();
    let _shared = files.gate().read().await;
    let mut uow = ctx.write(actor).await?;
    let owner_id = owner.row.id;
    let now = uow.now();

    let known = store::get_blob_by_sha256(uow.tx(), &staged.sha256).await?;
    check_quota(uow.tx(), owner_id, known.as_ref(), staged.size).await?;

    let kind = spec.kind.as_str();
    let lower_package = lower(spec.package);
    let package = match store::find_package(uow.tx(), owner_id, kind, &lower_package).await? {
        Some(found) => found,
        None => {
            let id =
                store::insert_package(uow.tx(), owner_id, kind, spec.package, &lower_package, now).await?;
            store::get_package(uow.tx(), id).await?.ok_or(Error::Internal)?
        }
    };
    let lower_version = lower(spec.version);
    let (version, version_created) = match store::find_version(uow.tx(), package.id, &lower_version).await? {
        Some(found) => (found, false),
        None => {
            let id = store::insert_version(
                uow.tx(),
                &store::NewVersion {
                    package: package.id,
                    version: spec.version,
                    lower_version: &lower_version,
                    creator: actor.user_id(),
                    internal: spec.internal,
                    metadata: spec.metadata,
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
    let lower_file = lower(spec.filename);
    if let Some(found) = store::find_file(uow.tx(), version.id, &lower_file, spec.composite_key).await? {
        return match spec.existing {
            Existing::Conflict => Err(Error::conflict(codes::ALREADY_EXISTS)),
            Existing::Keep => Ok(found),
        };
    }

    // The object first: a row never names an object that is not there.
    files
        .object_store()
        .put(&staged.sha256, &staged.path)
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
    let file_id = store::insert_file(
        uow.tx(),
        &store::NewFile {
            version: version.id,
            blob: blob.id,
            name: spec.filename,
            lower_name: &lower_file,
            composite_key: spec.composite_key,
            content_type: spec.content_type,
            is_lead: spec.lead,
            now,
        },
    )
    .await?;
    let file = store::get_file(uow.tx(), file_id).await?.ok_or(Error::Internal)?;
    if version_created && !spec.internal {
        uow.publish(Event::PackageCreated(PackageChange::new(
            owner_id,
            package.id,
            version.id,
            &package.kind,
            &package.name,
            &version.version,
            package.repository_id,
        )));
    }
    uow.commit().await?;
    Ok(file)
}

/// A file with its content, from a download.
pub struct FileDownload {
    /// The file.
    pub file: super::PackageFile,
    reader: ObjectReader,
}

impl FileDownload {
    pub(crate) fn new(file: super::PackageFile, reader: ObjectReader) -> Self {
        Self { file, reader }
    }

    /// The content as a stream of chunks (flat memory).
    pub fn into_stream(self) -> ByteStream {
        ByteStream::new(self.reader)
    }

    /// The content as a reader.
    pub fn into_reader(self) -> ObjectReader {
        self.reader
    }
}

impl std::fmt::Debug for FileDownload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileDownload")
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

/// Opens the object of a blob.
pub(crate) async fn open_object(ctx: &Ctx, sha256: &str) -> Result<ObjectReader, Error> {
    ctx.files().object_store().open(sha256).await.map_err(|error| {
        tracing::error!(%error, "the object of a package blob cannot be opened");
        Error::Internal
    })
}
