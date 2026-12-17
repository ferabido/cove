//! Attachments (E15.1): files that belong to a release, an issue or a comment. Developer documentation:
//! `docs/dev/attachments.md`.
//!
//! - **Storage.** The bytes live in an [`ObjectStore`] (a directory of the data directory; S3 follows in
//!   M47), addressed by the SHA-256 of the content: two uploads of the same bytes share one object. A row
//!   of the table `attachments` names the object, the file name, the media type, the size and the parent.
//! - **Uploads stream.** [`begin_upload`] checks who may upload and returns an [`Upload`]; the caller
//!   [`write`](Upload::write)s chunks (the size limit is enforced while they arrive, so an oversized
//!   upload stops early and nothing stays behind) and [`finish`](Upload::finish)es it. [`upload_bytes`]
//!   is the form for content in memory. A finished upload is **unattached**: only its uploader sees it,
//!   until it is referenced by an issue, a comment (`issues::attach_to_issue`, `attach_to_comment`) or
//!   made a file of a release (`releases::upload_release_asset` does both steps).
//! - **Limits.** The size of one file: the instance setting `max_upload_size_mb` ([`crate::limits`]), and
//!   for issues and comments [`AttachmentPolicy::max_issue_file_bytes`]; the type: for issues and
//!   comments the file name's extension or media type must be in [`AttachmentPolicy::allowed_types`]
//!   (Gitea's list by default), release files may be of any type; the number of files per parent.
//! - **Access follows the parent** ([`download_attachment`]): the files of a release are as readable as the
//!   release (drafts only to writers), those of an issue or comment as the issue (pull requests: the pull
//!   requests unit), an unattached file only by its uploader. Everything else answers `NotFound`, so an
//!   attachment of a private repository is not reachable from outside.
//! - **Cleanup.** [`cleanup_attachments`] (the job [`CLEANUP_JOB`]) removes unattached rows older than a
//!   day, objects that no row uses (and that are older than an hour, so an upload in flight is safe) and
//!   abandoned staging files.

mod object_store;
mod stream;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use cove_store::Timestamp;
use cove_store::attachments::{self as store, AttachmentRow, NewAttachment};
use cove_store::ids::{AttachmentId, CommentId, IssueId, ReleaseId, RepoId, UserId};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

pub use object_store::{BoxFuture, LocalObjectStore, ObjectInfo, ObjectReader, ObjectStore, is_key};
pub use stream::ByteStream;

use crate::actor::{Access, Actor, Scope};
use crate::archives::{ArchivePolicy, ArchiveState};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::repos::access::{self, Db, Resolver, Wanted};
use crate::repos::{RepoRef, Unit};

/// The name of the cleanup job.
pub const CLEANUP_JOB: &str = "attachments.cleanup";

/// How long an unattached upload is kept.
pub const UNATTACHED_TTL: Duration = Duration::from_secs(24 * 3600);

/// How old an object without a row must be before the cleanup removes it.
pub const OBJECT_GRACE: Duration = Duration::from_secs(3600);

/// How old a staging file must be before the cleanup removes it.
const STAGING_GRACE: Duration = Duration::from_secs(6 * 3600);

/// The most files an issue, a pull request or a comment has.
pub const MAX_FILES_PER_ISSUE_PARENT: u32 = 20;

/// The most files a release has.
pub const MAX_FILES_PER_RELEASE: u32 = 100;

/// The largest file when neither the instance nor the policy sets a limit: 4 GiB.
const HARD_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// The longest file name, in bytes.
pub const NAME_MAX_LEN: usize = 255;

/// Gitea's default list of what may be attached to an issue or a comment (`[attachment] ALLOWED_TYPES`).
pub const DEFAULT_ALLOWED_TYPES: &[&str] = &[
    ".avif",
    ".cpuprofile",
    ".csv",
    ".dmp",
    ".docx",
    ".fodg",
    ".fodp",
    ".fods",
    ".fodt",
    ".gif",
    ".gz",
    ".jpeg",
    ".jpg",
    ".json",
    ".jsonc",
    ".log",
    ".md",
    ".mov",
    ".mp4",
    ".odf",
    ".odg",
    ".odp",
    ".ods",
    ".odt",
    ".patch",
    ".pdf",
    ".png",
    ".pptx",
    ".svg",
    ".tgz",
    ".txt",
    ".webm",
    ".webp",
    ".xls",
    ".xlsx",
    ".zip",
];

/// What may be attached to issues and comments, and how large.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentPolicy {
    /// File extensions (`.png`) and media types (`image/png`, `image/*`) allowed on issues and comments;
    /// `*` or `*/*` allows everything. Compared without regard to case.
    pub allowed_types: Vec<String>,
    /// The largest file of an issue or comment, in bytes.
    pub max_issue_file_bytes: u64,
}

impl Default for AttachmentPolicy {
    fn default() -> Self {
        Self {
            allowed_types: DEFAULT_ALLOWED_TYPES.iter().map(|t| (*t).to_owned()).collect(),
            max_issue_file_bytes: 50 * 1024 * 1024,
        }
    }
}

impl AttachmentPolicy {
    /// Whether a file called `name` of media type `content_type` may be attached to an issue.
    pub fn allows(&self, name: &str, content_type: &str) -> bool {
        let extension = name.rfind('.').map(|at| name[at..].to_ascii_lowercase());
        let content_type = content_type.to_ascii_lowercase();
        self.allowed_types.iter().any(|allowed| {
            let allowed = allowed.trim().to_ascii_lowercase();
            if allowed == "*" || allowed == "*/*" {
                true
            } else if allowed.starts_with('.') {
                extension.as_deref() == Some(allowed.as_str())
            } else if let Some(group) = allowed.strip_suffix("/*") {
                content_type.starts_with(&format!("{group}/"))
            } else {
                content_type == allowed
            }
        })
    }
}

/// What the context keeps for the files: the object store, its policy and the archive cache.
pub(crate) struct Files {
    store: Arc<dyn ObjectStore>,
    /// Uploads hold it shared while they store an object and write its row; the cleanup holds it
    /// exclusively while it checks that no row uses an object and deletes it.
    gate: tokio::sync::RwLock<()>,
    policy: AttachmentPolicy,
    archives: ArchiveState,
    lfs: crate::lfs::LfsState,
}

impl Files {
    pub(crate) fn new(
        store: Arc<dyn ObjectStore>,
        policy: AttachmentPolicy,
        archives: ArchivePolicy,
        lfs: crate::lfs::LfsPolicy,
    ) -> Self {
        Self {
            store,
            gate: tokio::sync::RwLock::new(()),
            policy,
            archives: ArchiveState::new(archives),
            lfs: crate::lfs::LfsState::new(lfs),
        }
    }

    /// The object store, shared with the packages.
    pub(crate) fn object_store(&self) -> &Arc<dyn ObjectStore> {
        &self.store
    }

    /// The gate between writers of objects (shared) and the cleanup (exclusive).
    pub(crate) fn gate(&self) -> &tokio::sync::RwLock<()> {
        &self.gate
    }

    pub(crate) fn lfs(&self) -> &crate::lfs::LfsState {
        &self.lfs
    }

    pub(crate) fn archives(&self) -> &ArchiveState {
        &self.archives
    }
}

impl Ctx {
    /// The policy of attachments of issues and comments.
    pub fn attachment_policy(&self) -> &AttachmentPolicy {
        &self.files().policy
    }
}

/// What an attachment is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AttachmentParent {
    /// Nothing yet: an upload that waits to be referenced.
    None,
    /// A file of a release.
    Release {
        /// The release.
        release: ReleaseId,
    },
    /// A file of an issue or pull request (its description).
    Issue {
        /// The issue.
        issue: IssueId,
    },
    /// A file of a comment.
    Comment {
        /// The comment.
        comment: CommentId,
    },
}

/// An attachment as an actor sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Attachment {
    /// The id (the id of a release asset in the REST API).
    pub id: AttachmentId,
    /// The public name in URLs: `/attachments/{uuid}`.
    pub uuid: String,
    /// The repository it belongs to.
    pub repository: RepoId,
    /// The file name (user content).
    pub name: String,
    /// The media type.
    pub content_type: String,
    /// The size in bytes.
    pub size: u64,
    /// Downloads counted (release files).
    pub download_count: u64,
    /// Who uploaded it.
    pub uploader: Option<UserId>,
    /// Where it is attached.
    pub parent: AttachmentParent,
    /// When it was uploaded.
    pub created_at: Timestamp,
}

impl Attachment {
    /// The path of the file on the instance, for links and Markdown: `/attachments/{uuid}`.
    pub fn path(&self) -> String {
        format!("/attachments/{}", self.uuid)
    }
}

impl From<AttachmentRow> for Attachment {
    fn from(row: AttachmentRow) -> Self {
        let parent = match (row.release_id, row.issue_id, row.comment_id) {
            (Some(release), _, _) => AttachmentParent::Release { release },
            (_, Some(issue), _) => AttachmentParent::Issue { issue },
            (_, _, Some(comment)) => AttachmentParent::Comment { comment },
            _ => AttachmentParent::None,
        };
        Attachment {
            id: row.id,
            uuid: row.uuid,
            repository: row.repository_id,
            name: row.name,
            content_type: row.content_type,
            size: u64::try_from(row.size).unwrap_or(0),
            download_count: u64::try_from(row.download_count).unwrap_or(0),
            uploader: row.uploader_id,
            parent,
            created_at: row.created_at,
        }
    }
}

/// What an upload is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadFor {
    /// A file to reference from an issue, a pull request or a comment of the repository.
    Issues,
    /// A file of a release (made by [`crate::releases`]).
    Release(ReleaseId),
}

/// Input of [`begin_upload`].
#[derive(Clone, Debug)]
pub struct BeginUpload {
    /// The repository.
    pub repo: RepoRef,
    /// What the file is for.
    pub purpose: UploadFor,
    /// The file name; a path is cut to its last part.
    pub name: String,
    /// The media type the client gave; guessed from the name and the first bytes when absent or unusable.
    pub content_type: Option<String>,
}

/// A name for a file: the last part of a path, without control characters, trimmed, at most
/// [`NAME_MAX_LEN`] bytes. `None` when nothing usable is left.
pub fn clean_file_name(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut clean: String = last.chars().filter(|c| !c.is_control()).collect();
    clean = clean.trim().to_owned();
    while clean.len() > NAME_MAX_LEN {
        clean.pop();
    }
    if clean.is_empty() || clean == "." || clean == ".." {
        None
    } else {
        Some(clean)
    }
}

/// The media type of a file name, by its extension.
fn type_by_extension(name: &str) -> Option<&'static str> {
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "tar" => "application/x-tar",
        "json" | "jsonc" => "application/json",
        "txt" | "log" | "md" | "patch" | "csv" => "text/plain",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        _ => return None,
    })
}

/// The media type by the first bytes of the content, for the formats that have a signature.
fn type_by_content(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else if head.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if head.starts_with(b"PK\x03\x04") {
        Some("application/zip")
    } else if head.starts_with(&[0x1f, 0x8b]) {
        Some("application/gzip")
    } else {
        None
    }
}

fn usable_type(declared: &str) -> bool {
    let declared = declared.trim();
    !declared.is_empty()
        && declared.len() <= 255
        && declared.contains('/')
        && !declared
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() && c != ' ')
}

/// A random version 4 UUID in lowercase text.
fn new_uuid() -> Result<String, Error> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no random bytes for an attachment id");
        Error::Internal
    })?;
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

/// Whether `text` looks like the UUID of `new_uuid` (lowercase, with hyphens).
pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// An upload in progress: bytes arrive with [`write`](Self::write), [`finish`](Self::finish) stores them.
///
/// Dropping it without finishing removes the staged file.
pub struct Upload {
    ctx: Ctx,
    repo: RepoId,
    uploader: Option<UserId>,
    purpose: UploadFor,
    name: String,
    declared: Option<String>,
    path: PathBuf,
    file: Option<tokio::fs::File>,
    hasher: Sha256,
    size: u64,
    limit: u64,
    head: Vec<u8>,
}

impl std::fmt::Debug for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upload")
            .field("name", &self.name)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The largest file for an upload for `purpose`.
fn size_limit(ctx: &Ctx, purpose: UploadFor) -> u64 {
    let instance = crate::limits::upload_limit_bytes(ctx);
    let own = match purpose {
        UploadFor::Issues => ctx.files().policy.max_issue_file_bytes,
        UploadFor::Release(_) => HARD_MAX_BYTES,
    };
    instance.map_or(own, |limit| limit.min(own))
}

/// Starts an upload for a repository: checks that the actor may upload what `purpose` says and that the
/// name is usable.
///
/// - [`UploadFor::Issues`]: whoever may take part in the issues or pull requests of the repository (a
///   signed-in user who may read it; a token needs `write:issue`).
/// - [`UploadFor::Release`]: whoever may write the releases of the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `name` (`required`, `invalid`).
pub async fn begin_upload(ctx: &Ctx, actor: &Actor, input: BeginUpload) -> Result<Upload, Error> {
    let name = clean_file_name(&input.name).ok_or_else(|| Error::invalid("name", codes::INVALID))?;
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &input.repo).await?;
    let (repo, uploader) = match input.purpose {
        UploadFor::Issues => {
            let (granted, unit) = readable_issue_unit(ctx, &mut resolver, row).await?;
            let user = crate::issues::policy::participate(actor, &granted, unit)?;
            (granted.row().id, Some(user))
        }
        UploadFor::Release(release) => {
            let granted = resolver
                .authorize(Db::Reader(ctx.store()), row, Wanted::write(Unit::Releases))
                .await?;
            actor.require_scope(Scope::Category(Access::Write, Unit::Releases.scope_category()))?;
            let found = cove_store::releases::get(ctx.store().reader(), granted.row().id, release).await?;
            if found.is_none() {
                return Err(Error::NotFound);
            }
            (granted.row().id, actor.user_id())
        }
    };
    let path = ctx.files().store.staging_path();
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
    }
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
        .map_err(io_error)?;
    Ok(Upload {
        ctx: ctx.clone(),
        repo,
        uploader,
        purpose: input.purpose,
        name,
        declared: input.content_type,
        path,
        file: Some(file),
        hasher: Sha256::new(),
        size: 0,
        limit: size_limit(ctx, input.purpose),
        head: Vec::new(),
    })
}

/// The repository checked for reading issues, or pull requests when the issues unit is off.
pub(crate) async fn readable_issue_unit(
    ctx: &Ctx,
    resolver: &mut Resolver<'_>,
    row: Option<cove_store::repos::RepoRow>,
) -> Result<(access::Authorized, Unit), Error> {
    match resolver
        .authorize(Db::Reader(ctx.store()), row.clone(), Wanted::read(Unit::Issues))
        .await
    {
        Ok(granted) => Ok((granted, Unit::Issues)),
        Err(Error::NotFound) if row.is_some() => resolver
            .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::PullRequests))
            .await
            .map(|granted| (granted, Unit::PullRequests)),
        Err(error) => Err(error),
    }
}

pub(crate) fn io_error(error: std::io::Error) -> Error {
    tracing::error!(%error, "an attachment file operation failed");
    Error::Internal
}

impl Upload {
    /// Adds the next chunk. The size limit is enforced here: the chunk that crosses it fails the upload
    /// with `Invalid` on `file` (`too_large`) and the staged bytes are removed.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        let total = self.size.saturating_add(chunk.len() as u64);
        if total > self.limit {
            self.discard().await;
            return Err(Error::invalid("file", codes::TOO_LARGE));
        }
        let Some(file) = self.file.as_mut() else {
            return Err(Error::Internal);
        };
        if self.head.len() < 512 {
            let take = (512 - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
        }
        self.hasher.update(chunk);
        file.write_all(chunk).await.map_err(io_error)?;
        self.size = total;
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

    /// Completes the upload: stores the object and makes the row. An upload for [`UploadFor::Issues`]
    /// stays unattached; one for a release is a file of that release.
    ///
    /// Errors: `Invalid` on `file` (`required` for an empty file, `not_allowed` for a type the policy does
    /// not allow); `Conflict` [`codes::TOO_MANY_ATTACHMENTS`], [`codes::ATTACHMENT_EXISTS`] (a release
    /// has a file of that name already); `NotFound` (the release is gone).
    pub async fn finish(mut self) -> Result<Attachment, Error> {
        if self.size == 0 {
            self.discard().await;
            return Err(Error::invalid("file", codes::REQUIRED));
        }
        let Some(mut file) = self.file.take() else {
            return Err(Error::Internal);
        };
        file.flush().await.map_err(io_error)?;
        file.sync_all().await.map_err(io_error)?;
        drop(file);
        let content_type = match self.declared.as_deref().filter(|t| usable_type(t)) {
            Some(declared) => declared.trim().to_owned(),
            None => type_by_extension(&self.name)
                .or_else(|| type_by_content(&self.head))
                .unwrap_or("application/octet-stream")
                .to_owned(),
        };
        if self.purpose == UploadFor::Issues {
            let sniffed = type_by_content(&self.head).unwrap_or(&content_type);
            if !self.ctx.files().policy.allows(&self.name, &content_type)
                || !self.ctx.files().policy.allows(&self.name, sniffed)
            {
                let _ = tokio::fs::remove_file(&self.path).await;
                return Err(Error::invalid("file", codes::NOT_ALLOWED));
            }
        }
        let digest = std::mem::take(&mut self.hasher).finalize();
        let key: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let result = self.store_row(&key, &content_type).await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&self.path).await;
        }
        result
    }

    async fn store_row(&self, key: &str, content_type: &str) -> Result<Attachment, Error> {
        let ctx = &self.ctx;
        let files = ctx.files();
        let _shared = files.gate.read().await;
        let uuid = new_uuid()?;
        let mut uow = ctx.write(&Actor::System).await?;
        let release = match self.purpose {
            UploadFor::Release(id) => {
                let found = cove_store::releases::get(uow.tx(), self.repo, id).await?;
                if found.is_none() {
                    return Err(Error::NotFound);
                }
                if store::count_for_release(uow.tx(), id).await? >= i64::from(MAX_FILES_PER_RELEASE) {
                    return Err(Error::conflict(codes::TOO_MANY_ATTACHMENTS));
                }
                let taken = store::list_for_release(uow.tx(), id, MAX_FILES_PER_RELEASE).await?;
                if taken.iter().any(|f| f.name == self.name) {
                    return Err(Error::conflict(codes::ATTACHMENT_EXISTS));
                }
                Some(id)
            }
            UploadFor::Issues => None,
        };
        // The object first: a row never names an object that is not there.
        files.store.put(key, &self.path).await.map_err(io_error)?;
        let now = uow.now();
        let id = store::insert(
            uow.tx(),
            &NewAttachment {
                uuid: &uuid,
                repository_id: self.repo,
                uploader_id: self.uploader,
                blob_sha256: key,
                name: &self.name,
                content_type,
                size: i64::try_from(self.size).unwrap_or(i64::MAX),
                release_id: release,
                now,
            },
        )
        .await?;
        let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
        uow.commit().await?;
        Ok(row.into())
    }
}

// ---- the objects as other features use them (Actions artifacts and caches) ----

/// Held shared while a feature stores an object and writes the row that names it, so the cleanup (which
/// holds the gate exclusively while it checks for rows) never removes an object in between.
pub(crate) async fn blob_gate(ctx: &Ctx) -> tokio::sync::RwLockReadGuard<'_, ()> {
    ctx.files().gate.read().await
}

/// A fresh path in the staging area of the object store (its directory is made).
pub(crate) async fn blob_staging_path(ctx: &Ctx) -> Result<std::path::PathBuf, Error> {
    let path = ctx.files().store.staging_path();
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
    }
    Ok(path)
}

/// Takes the finished file `from` as the object `key` (the file is gone afterwards).
pub(crate) async fn blob_put(ctx: &Ctx, key: &str, from: &std::path::Path) -> Result<(), Error> {
    ctx.files().store.put(key, from).await.map_err(io_error)
}

/// Opens the object `key`; `NotFound` when it is gone.
pub(crate) async fn blob_open(ctx: &Ctx, key: &str) -> Result<ObjectReader, Error> {
    match ctx.files().store.open(key).await {
        Ok(reader) => Ok(reader),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(Error::NotFound),
        Err(error) => Err(io_error(error)),
    }
}

/// Uploads content that is in memory: [`begin_upload`], one [`write`](Upload::write), [`finish`](Upload::finish).
pub async fn upload_bytes(
    ctx: &Ctx,
    actor: &Actor,
    input: BeginUpload,
    content: &[u8],
) -> Result<Attachment, Error> {
    let mut upload = begin_upload(ctx, actor, input).await?;
    upload.write(content).await?;
    upload.finish().await
}

/// An attachment with its content, from [`download_attachment`].
pub struct AttachmentDownload {
    /// The attachment.
    pub attachment: Attachment,
    reader: ObjectReader,
}

impl AttachmentDownload {
    /// The content as a stream of chunks (flat memory).
    pub fn into_stream(self) -> ByteStream {
        ByteStream::new(self.reader)
    }

    /// The content as a reader.
    pub fn into_reader(self) -> ObjectReader {
        self.reader
    }
}

impl std::fmt::Debug for AttachmentDownload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachmentDownload")
            .field("attachment", &self.attachment)
            .finish_non_exhaustive()
    }
}

/// What reading an attachment needs, decided from its parent.
async fn check_read(ctx: &Ctx, actor: &Actor, row: &AttachmentRow) -> Result<access::Authorized, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let repo = resolver
        .load(Db::Reader(ctx.store()), &RepoRef::Id(row.repository_id))
        .await?;
    if let Some(release) = row.release_id {
        let granted = resolver
            .authorize(Db::Reader(ctx.store()), repo, Wanted::read(Unit::Releases))
            .await?;
        let found = cove_store::releases::get(ctx.store().reader(), row.repository_id, release)
            .await?
            .ok_or(Error::NotFound)?;
        if found.is_draft && granted.level().allows(Unit::Releases) != Some(Access::Write) {
            return Err(Error::NotFound);
        }
        return Ok(granted);
    }
    let issue = match (row.issue_id, row.comment_id) {
        (Some(issue), _) => Some(issue),
        (_, Some(comment)) => store::issue_of_comment(ctx.store().reader(), comment).await?,
        _ => None,
    };
    match issue {
        Some(issue) => {
            let found = cove_store::issues::get_by_id(ctx.store().reader(), issue)
                .await?
                .ok_or(Error::NotFound)?;
            let kind = crate::issues::IssueKind::from_db(&found.kind)?;
            resolver
                .authorize(Db::Reader(ctx.store()), repo, Wanted::read(kind.unit()))
                .await
        }
        None => {
            // Unattached: only the uploader, who must still see the repository.
            let granted = resolver
                .authorize(Db::Reader(ctx.store()), repo, Wanted::REPOSITORY)
                .await?;
            match (row.uploader_id, access::acting_user(actor)) {
                (Some(uploader), Some(user)) if uploader == user => Ok(granted),
                _ => Err(Error::NotFound),
            }
        }
    }
}

/// The metadata of an attachment the actor may read.
///
/// Errors: `NotFound` for an unknown name and for every attachment the actor may not read (private
/// repositories, drafts, other people's unattached uploads), `Invalid` is never returned for a malformed
/// name: it is `NotFound` too.
pub async fn get_attachment(ctx: &Ctx, actor: &Actor, uuid: &str) -> Result<Attachment, Error> {
    if !is_uuid(uuid) {
        return Err(Error::NotFound);
    }
    let row = store::get_by_uuid(ctx.store().reader(), uuid)
        .await?
        .ok_or(Error::NotFound)?;
    check_read(ctx, actor, &row).await?;
    Ok(row.into())
}

/// Opens the content of an attachment the actor may read. With `count`, a download of a release file is
/// counted.
///
/// Errors: as [`get_attachment`]; `Internal` when the object is missing from the store.
pub async fn download_attachment(
    ctx: &Ctx,
    actor: &Actor,
    uuid: &str,
    count: bool,
) -> Result<AttachmentDownload, Error> {
    if !is_uuid(uuid) {
        return Err(Error::NotFound);
    }
    let row = store::get_by_uuid(ctx.store().reader(), uuid)
        .await?
        .ok_or(Error::NotFound)?;
    check_read(ctx, actor, &row).await?;
    let reader = ctx.files().store.open(&row.blob_sha256).await.map_err(|error| {
        tracing::error!(%error, attachment = row.id.get(), "the object of an attachment cannot be opened");
        Error::Internal
    })?;
    let mut attachment: Attachment = row.clone().into();
    if count && row.release_id.is_some() {
        let mut uow = ctx.write(&Actor::System).await?;
        store::count_download(uow.tx(), row.id).await?;
        uow.commit().await?;
        attachment.download_count += 1;
    }
    Ok(AttachmentDownload { attachment, reader })
}

/// Deletes an attachment: its uploader, and whoever may change what it is attached to (the author of the
/// issue or comment, the writers of the unit; the writers of the releases for a release file). The object
/// stays until the cleanup finds that no row uses it.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
pub async fn delete_attachment(ctx: &Ctx, actor: &Actor, uuid: &str) -> Result<(), Error> {
    if !is_uuid(uuid) {
        return Err(Error::NotFound);
    }
    let row = store::get_by_uuid(ctx.store().reader(), uuid)
        .await?
        .ok_or(Error::NotFound)?;
    let granted = check_read(ctx, actor, &row).await?;
    let unit = authorize_change(ctx, actor, &row, &granted).await?;
    let _ = unit;
    let mut uow = ctx.write(actor).await?;
    store::delete(uow.tx(), row.id).await?;
    uow.commit().await?;
    Ok(())
}

/// Whether the actor may change the attachment: returns the unit it belongs to.
pub(crate) async fn authorize_change(
    ctx: &Ctx,
    actor: &Actor,
    row: &AttachmentRow,
    granted: &access::Authorized,
) -> Result<Unit, Error> {
    if row.release_id.is_some() {
        actor.require_scope(Scope::Category(Access::Write, Unit::Releases.scope_category()))?;
        if granted.level().allows(Unit::Releases) != Some(Access::Write) {
            return Err(Error::Forbidden);
        }
        if granted.row().archived {
            return Err(Error::conflict(codes::REPOSITORY_ARCHIVED));
        }
        return Ok(Unit::Releases);
    }
    let issue = match (row.issue_id, row.comment_id) {
        (Some(issue), _) => Some((issue, None)),
        (_, Some(comment)) => store::issue_of_comment(ctx.store().reader(), comment)
            .await?
            .map(|issue| (issue, Some(comment))),
        _ => None,
    };
    let Some((issue, comment)) = issue else {
        // Unattached: the uploader, who may not be anybody but a user.
        let user = access::acting_user(actor).ok_or(Error::Forbidden)?;
        return if row.uploader_id == Some(user) {
            Ok(Unit::Issues)
        } else {
            Err(Error::Forbidden)
        };
    };
    let found = cove_store::issues::get_by_id(ctx.store().reader(), issue)
        .await?
        .ok_or(Error::NotFound)?;
    let kind = crate::issues::IssueKind::from_db(&found.kind)?;
    let author = match comment {
        Some(comment) => store::comment_author(ctx.store().reader(), comment).await?,
        None => found.author_id,
    };
    // The uploader may always take their own file back; everyone else needs the rights over the content.
    let own = row.uploader_id.is_some() && row.uploader_id == actor.user_id();
    if own {
        crate::issues::policy::participate(actor, granted, kind.unit())?;
    } else {
        crate::issues::policy::change(actor, granted, kind.unit(), author)?;
    }
    Ok(kind.unit())
}

/// Renames an attachment: who may delete it. A name that another file of the same parent has is a
/// `Conflict` [`codes::ATTACHMENT_EXISTS`] (release files only; issue files may share names).
///
/// Errors: as [`delete_attachment`]; `Invalid` on `name`.
pub async fn rename_attachment(
    ctx: &Ctx,
    actor: &Actor,
    uuid: &str,
    name: &str,
) -> Result<Attachment, Error> {
    if !is_uuid(uuid) {
        return Err(Error::NotFound);
    }
    let row = store::get_by_uuid(ctx.store().reader(), uuid)
        .await?
        .ok_or(Error::NotFound)?;
    let granted = check_read(ctx, actor, &row).await?;
    authorize_change(ctx, actor, &row, &granted).await?;
    let name = clean_file_name(name).ok_or_else(|| Error::invalid("name", codes::INVALID))?;
    if let Some(release) = row.release_id {
        let files = store::list_for_release(ctx.store().reader(), release, MAX_FILES_PER_RELEASE).await?;
        if files.iter().any(|f| f.name == name && f.id != row.id) {
            return Err(Error::conflict(codes::ATTACHMENT_EXISTS));
        }
    }
    let mut uow = ctx.write(actor).await?;
    store::rename(uow.tx(), row.id, &name).await?;
    uow.commit().await?;
    let row = store::get(ctx.store().reader(), row.id)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(row.into())
}

/// What one run of [`cleanup_attachments`] removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CleanupReport {
    /// Unattached rows older than [`UNATTACHED_TTL`].
    pub rows: u64,
    /// Objects no row uses.
    pub objects: u64,
    /// Their bytes.
    pub bytes: u64,
    /// Staging files of abandoned uploads.
    pub staging: u64,
}

/// Removes what attachments leave behind: stale unattached rows, objects without a row, staging files.
/// `System` only (the job).
///
/// Errors: `Forbidden` for any other actor; `Internal` when the store fails.
pub async fn cleanup_attachments(ctx: &Ctx, actor: &Actor) -> Result<CleanupReport, Error> {
    cleanup_older_than(ctx, actor, UNATTACHED_TTL, OBJECT_GRACE).await
}

/// [`cleanup_attachments`] with the ages given (tests make everything old).
pub(crate) async fn cleanup_older_than(
    ctx: &Ctx,
    actor: &Actor,
    unattached: Duration,
    grace: Duration,
) -> Result<CleanupReport, Error> {
    if !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    let mut report = CleanupReport::default();
    let before = Timestamp::from_system_time(
        ctx.now()
            .to_system_time()
            .checked_sub(unattached)
            .unwrap_or(SystemTime::UNIX_EPOCH),
    );
    loop {
        let mut uow = ctx.write(actor).await?;
        let done = store::delete_stale_unattached(uow.tx(), before, 500).await?;
        uow.commit().await?;
        report.rows += done;
        if done < 500 {
            break;
        }
    }
    let files = ctx.files();
    let now = SystemTime::now();
    let old = now.checked_sub(grace).unwrap_or(SystemTime::UNIX_EPOCH);
    for shard in 0..=255_u8 {
        let shard = format!("{shard:02x}");
        let objects = files.store.list_shard(&shard).await.map_err(io_error)?;
        for object in objects {
            if object.modified > old {
                continue;
            }
            let _exclusive = files.gate.write().await;
            if store::blob_in_use(ctx.store().reader(), &object.key).await? {
                continue;
            }
            if files.store.delete(&object.key).await.map_err(io_error)? {
                report.objects += 1;
                report.bytes += object.size;
            }
        }
    }
    let stale = if grace.is_zero() {
        now + Duration::from_secs(1)
    } else {
        now.checked_sub(STAGING_GRACE).unwrap_or(SystemTime::UNIX_EPOCH)
    };
    report.staging = files.store.purge_staging(stale).await.map_err(io_error)?;
    Ok(report)
}
