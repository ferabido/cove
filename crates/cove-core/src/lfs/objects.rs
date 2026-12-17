//! The objects: upload, verify, download, and the listing of a repository's objects.

use std::path::PathBuf;

use cove_store::ids::RepoId;
use cove_store::lfs as store;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::{is_oid, lfs_codes, policy, require_enabled};
use crate::actor::Actor;
use crate::attachments::{ByteStream, ObjectReader};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::git_auth::GitAccess;
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Resolver, Wanted};
use crate::repos::{RepoRef, Unit};

fn io_error(error: std::io::Error) -> Error {
    tracing::error!(%error, "an LFS file operation failed");
    Error::Internal
}

/// An upload in progress: [`write`](Self::write) the bytes, [`finish`](Self::finish) checks them against the
/// oid and the size and records the object for the repository. Dropping it removes the staged file.
pub struct ObjectUpload {
    ctx: Ctx,
    repo: RepoId,
    oid: String,
    size: u64,
    path: PathBuf,
    file: Option<tokio::fs::File>,
    hasher: Sha256,
    written: u64,
}

impl std::fmt::Debug for ObjectUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectUpload")
            .field("oid", &self.oid)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Drop for ObjectUpload {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Starts the upload of the object `oid` of `size` bytes to the repository `access` was granted on (for
/// [`Operation::Upload`](super::Operation)). The size limit and the quota are checked here, before a byte
/// is sent.
///
/// Errors: `Conflict` [`lfs_codes::DISABLED`]; `Invalid` on `oid` (`invalid`) and `size` (`too_large`
/// above the object limit, or [`lfs_codes::QUOTA_EXCEEDED`] as a `Conflict`).
pub async fn begin_upload(
    ctx: &Ctx,
    access: &GitAccess,
    oid: &str,
    size: u64,
) -> Result<ObjectUpload, Error> {
    begin_upload_for(ctx, access.repository.id, oid, size).await
}

/// [`begin_upload`] for a repository the caller has decided to write to (a transfer from a remote).
pub(crate) async fn begin_upload_for(
    ctx: &Ctx,
    repo: RepoId,
    oid: &str,
    size: u64,
) -> Result<ObjectUpload, Error> {
    require_enabled(ctx)?;
    if !is_oid(oid) {
        return Err(Error::invalid("oid", codes::INVALID));
    }
    if i64::try_from(size).is_err() {
        return Err(Error::invalid("size", codes::INVALID));
    }
    let policy = policy(ctx);
    if policy.max_object_bytes > 0 && size > policy.max_object_bytes {
        return Err(Error::invalid("size", codes::TOO_LARGE));
    }
    if policy.repository_quota_bytes > 0 {
        let known = store::get(ctx.store().reader(), repo, oid).await?;
        if known.is_none() {
            let (_, used) = store::totals(ctx.store().reader(), repo).await?;
            if (used.max(0) as u64).saturating_add(size) > policy.repository_quota_bytes {
                return Err(Error::conflict(lfs_codes::QUOTA_EXCEEDED));
            }
        }
    }
    let path = ctx.files().object_store().staging_path();
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
    }
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
        .map_err(io_error)?;
    Ok(ObjectUpload {
        ctx: ctx.clone(),
        repo,
        oid: oid.to_owned(),
        size,
        path,
        file: Some(file),
        hasher: Sha256::new(),
        written: 0,
    })
}

impl ObjectUpload {
    /// Adds the next chunk. More bytes than the size announced fail the upload (`Invalid` on `size`,
    /// `incorrect`) and remove what was staged.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        let total = self.written.saturating_add(chunk.len() as u64);
        if total > self.size {
            self.discard().await;
            return Err(Error::invalid("size", codes::INCORRECT));
        }
        let Some(file) = self.file.as_mut() else {
            return Err(Error::Internal);
        };
        self.hasher.update(chunk);
        file.write_all(chunk).await.map_err(io_error)?;
        self.written = total;
        Ok(())
    }

    async fn discard(&mut self) {
        if self.file.take().is_some() {
            let _ = tokio::fs::remove_file(&self.path).await;
        }
    }

    /// Stops the upload and removes what was staged.
    pub async fn abort(mut self) {
        self.discard().await;
    }

    /// Completes the upload: the bytes must be as many as announced and hash to the oid; the object is stored
    /// and the repository records it.
    ///
    /// Errors: `Invalid` on `size` (`incorrect`) and on `oid` (`incorrect`: the content is not the object
    /// the oid names); `Conflict` [`lfs_codes::QUOTA_EXCEEDED`].
    pub async fn finish(mut self) -> Result<(), Error> {
        if self.written != self.size {
            self.discard().await;
            return Err(Error::invalid("size", codes::INCORRECT));
        }
        let Some(mut file) = self.file.take() else {
            return Err(Error::Internal);
        };
        file.flush().await.map_err(io_error)?;
        file.sync_all().await.map_err(io_error)?;
        drop(file);
        let digest = std::mem::take(&mut self.hasher).finalize();
        let key: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        if key != self.oid {
            let _ = tokio::fs::remove_file(&self.path).await;
            return Err(Error::invalid("oid", codes::INCORRECT));
        }
        let result = self.record().await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&self.path).await;
        }
        result
    }

    async fn record(&self) -> Result<(), Error> {
        let ctx = &self.ctx;
        let files = ctx.files();
        // The cleanup of the object store waits while the object is stored and its row written.
        let _shared = files.gate().read().await;
        let mut uow = ctx.write(&Actor::System).await?;
        let policy = policy(ctx);
        if policy.repository_quota_bytes > 0 && store::get(uow.tx(), self.repo, &self.oid).await?.is_none() {
            let (_, used) = store::totals(uow.tx(), self.repo).await?;
            if (used.max(0) as u64).saturating_add(self.size) > policy.repository_quota_bytes {
                return Err(Error::conflict(lfs_codes::QUOTA_EXCEEDED));
            }
        }
        files
            .object_store()
            .put(&self.oid, &self.path)
            .await
            .map_err(io_error)?;
        let now = uow.now();
        store::insert(
            uow.tx(),
            self.repo,
            &self.oid,
            i64::try_from(self.size).unwrap_or(i64::MAX),
            now,
        )
        .await?;
        uow.commit().await?;
        Ok(())
    }
}

/// An object with its content, from [`open_object`].
pub struct ObjectDownload {
    /// The oid.
    pub oid: String,
    /// The size in bytes.
    pub size: u64,
    reader: ObjectReader,
}

impl ObjectDownload {
    /// The content as a stream of chunks (flat memory).
    pub fn into_stream(self) -> ByteStream {
        ByteStream::new(self.reader)
    }

    /// The content as a reader.
    pub fn into_reader(self) -> ObjectReader {
        self.reader
    }
}

impl std::fmt::Debug for ObjectDownload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectDownload")
            .field("oid", &self.oid)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Opens an object the repository holds, whatever the actor: the caller decided the access.
pub(crate) async fn open_in_repository(
    ctx: &Ctx,
    repo: RepoId,
    oid: &str,
) -> Result<Option<ObjectDownload>, Error> {
    if !is_oid(oid) {
        return Ok(None);
    }
    let Some(row) = store::get(ctx.store().reader(), repo, oid).await? else {
        return Ok(None);
    };
    match ctx.files().object_store().open(oid).await {
        Ok(reader) => Ok(Some(ObjectDownload {
            oid: row.oid,
            size: u64::try_from(row.size).unwrap_or(0),
            reader,
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::error!(
                repo = repo.get(),
                "an LFS object is recorded but missing from the store"
            );
            Ok(None)
        }
        Err(error) => Err(io_error(error)),
    }
}

/// Opens the object `oid` of the repository `access` was granted on (for a download).
///
/// Errors: `Conflict` [`lfs_codes::DISABLED`]; `NotFound` for an unknown or malformed oid.
pub async fn open_object(ctx: &Ctx, access: &GitAccess, oid: &str) -> Result<ObjectDownload, Error> {
    require_enabled(ctx)?;
    open_in_repository(ctx, access.repository.id, oid)
        .await?
        .ok_or(Error::NotFound)
}

/// A pre-signed URL the client can download the object from directly, when the object store offers
/// that (S3 with `storage.s3.presign_downloads`) and the repository holds the object; `None`: serve the
/// bytes with [`open_object`]. The URL is valid for the LFS token lifetime.
///
/// Errors: `Conflict` [`lfs_codes::DISABLED`].
pub async fn presigned_download(ctx: &Ctx, access: &GitAccess, oid: &str) -> Result<Option<String>, Error> {
    require_enabled(ctx)?;
    if !is_oid(oid)
        || store::get(ctx.store().reader(), access.repository.id, oid)
            .await?
            .is_none()
    {
        return Ok(None);
    }
    Ok(ctx
        .files()
        .object_store()
        .presigned_url(oid, policy(ctx).token_ttl, None))
}

/// Confirms that the repository holds the object with this size: the verify step after an upload.
///
/// Errors: `NotFound` (not there), `Invalid` on `size` (`incorrect`).
pub async fn verify_object(ctx: &Ctx, access: &GitAccess, oid: &str, size: u64) -> Result<(), Error> {
    require_enabled(ctx)?;
    if !is_oid(oid) {
        return Err(Error::invalid("oid", codes::INVALID));
    }
    let row = store::get(ctx.store().reader(), access.repository.id, oid)
        .await?
        .ok_or(Error::NotFound)?;
    if u64::try_from(row.size) != Ok(size) {
        return Err(Error::invalid("size", codes::INCORRECT));
    }
    Ok(())
}

/// An object of a repository, for lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LfsObject {
    /// The oid.
    pub oid: String,
    /// The size in bytes.
    pub size: u64,
    /// When the repository received it.
    pub created_at: cove_store::Timestamp,
}

/// The objects and bytes of a repository, with the limits that apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LfsSummary {
    /// How many objects.
    pub objects: u64,
    /// Their size in bytes.
    pub bytes: u64,
    /// The quota of the repository in bytes; `None`: unlimited.
    pub quota_bytes: Option<u64>,
    /// The largest object in bytes; `None`: unlimited.
    pub max_object_bytes: Option<u64>,
    /// Whether LFS is served on this instance.
    pub enabled: bool,
}

pub(super) async fn settings_access(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    write: bool,
) -> Result<RepoId, Error> {
    let wanted = if write {
        Wanted::SETTINGS
    } else {
        Wanted::read(Unit::Settings)
    };
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted: access::Authorized = resolver.authorize(Db::Reader(ctx.store()), row, wanted).await?;
    Ok(granted.row().id)
}

/// How much LFS data the repository holds. Needs the settings of the repository (read).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn summary(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<LfsSummary, Error> {
    let id = settings_access(ctx, actor, &repo, false).await?;
    let (objects, bytes) = store::totals(ctx.store().reader(), id).await?;
    let policy = policy(ctx);
    Ok(LfsSummary {
        objects: u64::try_from(objects).unwrap_or(0),
        bytes: u64::try_from(bytes).unwrap_or(0),
        quota_bytes: (policy.repository_quota_bytes > 0).then_some(policy.repository_quota_bytes),
        max_object_bytes: (policy.max_object_bytes > 0).then_some(policy.max_object_bytes),
        enabled: policy.enabled,
    })
}

/// The objects of a repository by oid, a page at a time. Needs the settings of the repository (read).
///
/// Errors: as [`summary`]; `Invalid` on `cursor`.
pub async fn list_objects(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<LfsObject>, Error> {
    let id = settings_access(ctx, actor, &repo, false).await?;
    let after: Option<String> = match &page.cursor {
        Some(cursor) => Some(cursor.decode("lfs_objects")?),
        None => None,
    };
    let limit = page.limit();
    let rows = store::list(ctx.store().reader(), id, after.as_deref(), limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode("lfs_objects", &row.oid),
        |row| LfsObject {
            oid: row.oid,
            size: u64::try_from(row.size).unwrap_or(0),
            created_at: row.created_at,
        },
    ))
}

/// Removes an object from the repository (the row; the bytes go with the cleanup of the object store when
/// no repository holds the object). A pointer in the history that names it can no longer be resolved.
/// Needs the settings of the repository (write).
///
/// Errors: `NotFound` (also for an object the repository does not hold), `Unauthenticated`, `Forbidden`.
pub async fn remove_object(ctx: &Ctx, actor: &Actor, repo: RepoRef, oid: &str) -> Result<(), Error> {
    let id = settings_access(ctx, actor, &repo, true).await?;
    if !is_oid(oid) {
        return Err(Error::NotFound);
    }
    let mut uow = ctx.write(actor).await?;
    if !store::delete(uow.tx(), id, oid).await? {
        return Err(Error::NotFound);
    }
    uow.commit().await?;
    Ok(())
}

/// Whether the repository holds the object `oid` with exactly `size` bytes (and LFS is on): a pointer to it
/// then stands for real content in the code services. Never an error for "no".
pub(crate) async fn holds(ctx: &Ctx, repo: RepoId, oid: &str, size: u64) -> Result<bool, Error> {
    if !policy(ctx).enabled || !is_oid(oid) {
        return Ok(false);
    }
    let row = store::get(ctx.store().reader(), repo, oid).await?;
    Ok(row.is_some_and(|r| u64::try_from(r.size) == Ok(size)))
}

/// Up to `max_bytes` of the object from `offset` on; `None` when the repository does not hold it.
pub(crate) async fn read_object_prefix(
    ctx: &Ctx,
    repo: RepoId,
    oid: &str,
    offset: u64,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, Error> {
    use tokio::io::AsyncReadExt;
    let Some(download) = open_in_repository(ctx, repo, oid).await? else {
        return Ok(None);
    };
    let mut reader = download.into_reader();
    // Readers are sequential: skip by reading into a sink.
    let skipped = tokio::io::copy(&mut (&mut reader).take(offset), &mut tokio::io::sink())
        .await
        .map_err(io_error)?;
    if skipped < offset {
        return Ok(Some(Vec::new()));
    }
    let mut out = Vec::new();
    (&mut reader)
        .take(max_bytes)
        .read_to_end(&mut out)
        .await
        .map_err(io_error)?;
    Ok(Some(out))
}

/// A reader of `length` bytes of the object from `offset`; `None` when the repository does not hold it.
pub(crate) async fn open_range(
    ctx: &Ctx,
    repo: RepoId,
    oid: &str,
    offset: u64,
    length: u64,
) -> Result<Option<ObjectReader>, Error> {
    use tokio::io::AsyncReadExt;
    let Some(download) = open_in_repository(ctx, repo, oid).await? else {
        return Ok(None);
    };
    let mut reader = download.into_reader();
    if offset > 0 {
        tokio::io::copy(&mut (&mut reader).take(offset), &mut tokio::io::sink())
            .await
            .map_err(io_error)?;
    }
    Ok(Some(Box::new(reader.take(length))))
}
