//! The cache service (E22.9): the REST protocol `actions/cache` speaks to `ACTIONS_CACHE_URL` (the
//! `_apis/artifactcache` routes of `act_runner`'s cache server, which a runner can be pointed at with
//! `cache.external_server`). Provenance: the routes, bodies and answers follow the cache handler of Gitea's
//! `act` (MIT, `pkg/artifactcache/handler.go`, see THIRD-PARTY-NOTICES.md); the toolkit is the contract.
//!
//! | Call | Meaning |
//! |---|---|
//! | `GET cache?keys=a,b&version=v` | the newest entry of the version whose key is `a`, else starts with `a`, then `b` ...; `204` for none |
//! | `POST caches` `{key, version, cacheSize}` | reserve an entry; answers `{cacheId}`; `409` when the key and version exist |
//! | `PATCH caches/{id}` with `Content-Range` | write a piece at its offset |
//! | `POST caches/{id}` `{size}` | commit: the file is stored as an object and the entry can be found |
//! | `GET artifacts/{id}` | the content, by a signed URL the lookup returned |
//!
//! Entries belong to a repository (every job of it may read and write them; a run waiting for approval,
//! a pull request from another repository, may read but not write). The content is an object of the
//! store shared with attachments. An entry is removed after [`ActionsSettings::cache_retention_days`] days
//! without use; a repository keeps at most [`ActionsSettings::cache_limit_mb`], the least recently used
//! entries go first (also at the moment a reservation would not fit).
//!
//! [`ActionsSettings::cache_retention_days`]: super::settings::ActionsSettings::cache_retention_days
//! [`ActionsSettings::cache_limit_mb`]: super::settings::ActionsSettings::cache_limit_mb

use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::Timestamp;
use cove_store::actions::caches as store;
use cove_store::ids::RepoId;
use ring::hmac;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::results::{ArtifactContent, ResultsAuth};
use super::settings;
use crate::attachments;
use crate::auth_sources::secrets as sealing;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

/// The path below which the toolkit's cache routes live.
pub const CACHE_PATH: &str = "/_apis/artifactcache";
const URL_LIFETIME: Duration = Duration::from_secs(3600);
const RESERVATION_STALE: Duration = Duration::from_secs(3600);
const KEY_MAX: usize = 512;

/// A cache hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheHit {
    /// The key of the entry found (the longest match the lookup keys give).
    pub key: String,
    /// The signed URL of the content.
    pub archive_location: String,
}

async fn url_key(ctx: &Ctx) -> Result<hmac::Key, Error> {
    let instance = sealing::instance_key(ctx).await?;
    let root = hmac::Key::new(hmac::HMAC_SHA256, &instance);
    let derived = hmac::sign(&root, b"ferabido-cove actions cache v1");
    Ok(hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref()))
}

async fn sign(ctx: &Ctx, repository: RepoId, id: i64, expires: i64) -> Result<String, Error> {
    let message = format!("{}\n{id}\n{expires}", repository.get());
    Ok(Base64UrlUnpadded::encode_string(
        hmac::sign(&url_key(ctx).await?, message.as_bytes()).as_ref(),
    ))
}

fn lower(key: &str) -> Result<String, Error> {
    if key.is_empty() || key.len() > KEY_MAX || key.contains(',') || key.chars().any(char::is_control) {
        return Err(Error::invalid("key", codes::INVALID));
    }
    Ok(key.to_lowercase())
}

/// Looks an entry up (`keys` in the order of preference).
///
/// Errors: `Invalid` on `keys`.
pub async fn find(
    ctx: &Ctx,
    auth: &ResultsAuth,
    keys: &[String],
    version: &str,
) -> Result<Option<CacheHit>, Error> {
    if keys.is_empty() || keys.len() > 10 {
        return Err(Error::invalid("keys", codes::INVALID));
    }
    let db = ctx.store().reader();
    for key in keys {
        let key = lower(key)?;
        let found = match store::find_exact(db, auth.repository, &key, version).await? {
            Some(row) => Some(row),
            None => store::find_prefix(db, auth.repository, &key, version).await?,
        };
        let Some(row) = found else { continue };
        let expires = ctx.now().as_unix_millis() / 1000 + URL_LIFETIME.as_secs() as i64;
        let signature = sign(ctx, auth.repository, row.id, expires).await?;
        let mut tx = ctx.store().write().await?;
        store::touch(&mut tx, row.id, ctx.now()).await?;
        tx.commit().await?;
        return Ok(Some(CacheHit {
            archive_location: format!(
                "{}/api/actions_pipeline{CACHE_PATH}/artifacts/{}?repository={}&expires={expires}&sig={signature}",
                ctx.base_url().trim_end_matches('/'),
                row.id,
                row.repository_id.get(),
            ),
            key: row.key,
        }));
    }
    Ok(None)
}

/// Reserves an entry and returns its id.
///
/// Errors: `Forbidden` for a run that waits for approval; `Conflict` [`codes::ALREADY_EXISTS`] when the
/// key and version exist; `Invalid` on `key`, or on `size` (`too_large`, over what a repository may keep).
pub async fn reserve(
    ctx: &Ctx,
    auth: &ResultsAuth,
    key: &str,
    version: &str,
    size: i64,
) -> Result<i64, Error> {
    let run = cove_store::actions::runs::get_run(ctx.store().reader(), auth.run)
        .await?
        .ok_or(Error::Unauthenticated)?;
    if run.need_approval {
        return Err(Error::Forbidden);
    }
    let key = lower(key)?;
    if version.is_empty() || version.len() > 255 {
        return Err(Error::invalid("version", codes::INVALID));
    }
    let limit = i64::from(settings::load(ctx).await?.cache_limit_mb) * 1024 * 1024;
    if size > limit {
        return Err(Error::invalid("size", codes::TOO_LARGE));
    }
    if store::find_exact(ctx.store().reader(), auth.repository, &key, version)
        .await?
        .is_some()
    {
        return Err(Error::conflict(codes::ALREADY_EXISTS));
    }
    make_room(ctx, auth.repository, size.max(0), limit).await?;
    let path = attachments::blob_staging_path(ctx).await?;
    tokio::fs::File::create(&path).await.map_err(io_error)?;
    let mut tx = ctx.store().write().await?;
    let id = store::reserve(
        &mut tx,
        auth.repository,
        &key,
        version,
        size.max(0),
        &path.to_string_lossy(),
        ctx.now(),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Deletes the least recently used entries of a repository until `extra` more bytes fit in `limit`.
async fn make_room(ctx: &Ctx, repository: RepoId, extra: i64, limit: i64) -> Result<(), Error> {
    let (_, used) = store::usage(ctx.store().reader(), Some(repository)).await?;
    let mut over = used + extra - limit;
    if over <= 0 {
        return Ok(());
    }
    for row in store::list_by_use(ctx.store().reader(), repository, 1000).await? {
        if over <= 0 {
            break;
        }
        if !row.complete {
            continue;
        }
        over -= row.size;
        drop_entry(ctx, row.id).await?;
    }
    Ok(())
}

async fn drop_entry(ctx: &Ctx, id: i64) -> Result<(), Error> {
    let mut tx = ctx.store().write().await?;
    let staged = store::delete(&mut tx, id).await?;
    tx.commit().await?;
    if let Some(path) = staged {
        let _ = tokio::fs::remove_file(path).await;
    }
    Ok(())
}

fn io_error(error: std::io::Error) -> Error {
    tracing::error!(%error, "a cache file operation failed");
    Error::Internal
}

/// A piece of a cache entry while its bytes arrive.
pub struct CacheWriter {
    file: tokio::fs::File,
    written: u64,
    limit: u64,
}

impl CacheWriter {
    /// Adds bytes.
    ///
    /// Errors: `Invalid` on `size` (`too_large`).
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.written += bytes.len() as u64;
        if self.written > self.limit {
            return Err(Error::invalid("size", codes::TOO_LARGE));
        }
        self.file.write_all(bytes).await.map_err(io_error)
    }

    /// Ends the piece.
    pub async fn finish(mut self) -> Result<(), Error> {
        self.file.flush().await.map_err(io_error)
    }
}

/// Opens the file of a reserved entry at `start` to write a piece into it.
///
/// Errors: `Forbidden` for a run waiting for approval; `NotFound` for an entry that is not reserved here;
/// `Conflict` for one that is committed.
pub async fn begin_write(ctx: &Ctx, auth: &ResultsAuth, id: i64, start: u64) -> Result<CacheWriter, Error> {
    let row = store::get(ctx.store().reader(), auth.repository, id)
        .await?
        .ok_or(Error::NotFound)?;
    if row.complete {
        return Err(Error::conflict(codes::ALREADY_EXISTS));
    }
    let path = row.staging_path.ok_or(Error::Internal)?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .await
        .map_err(io_error)?;
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(io_error)?;
    let limit = u64::from(settings::load(ctx).await?.cache_limit_mb) * 1024 * 1024;
    let mut tx = ctx.store().write().await?;
    store::touch(&mut tx, id, ctx.now()).await?;
    tx.commit().await?;
    Ok(CacheWriter {
        file,
        written: start,
        limit,
    })
}

/// Commits an entry: its file becomes an object and the entry can be found. `size` is what the toolkit
/// sends; when it is positive the file must have exactly that size.
///
/// Errors: `NotFound`, `Conflict` (already committed), `Invalid` on `size` (`incorrect`).
pub async fn commit(ctx: &Ctx, auth: &ResultsAuth, id: i64, size: i64) -> Result<(), Error> {
    let row = store::get(ctx.store().reader(), auth.repository, id)
        .await?
        .ok_or(Error::NotFound)?;
    if row.complete {
        return Err(Error::conflict(codes::ALREADY_EXISTS));
    }
    let path = std::path::PathBuf::from(row.staging_path.ok_or(Error::Internal)?);
    let mut file = tokio::fs::File::open(&path).await.map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut total = 0_i64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).await.map_err(io_error)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        total += n as i64;
    }
    drop(file);
    if size > 0 && size != total {
        return Err(Error::invalid("size", codes::INCORRECT));
    }
    let key: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let _gate = attachments::blob_gate(ctx).await;
    attachments::blob_put(ctx, &key, &path).await?;
    let mut tx = ctx.store().write().await?;
    store::commit(&mut tx, id, &key, total, ctx.now()).await?;
    tx.commit().await?;
    Ok(())
}

/// Opens the content a signed archive URL names.
///
/// Errors: `Unauthenticated` for a wrong or expired signature; `NotFound`.
pub async fn open_archive(
    ctx: &Ctx,
    repository: i64,
    id: i64,
    expires: i64,
    signature: &str,
) -> Result<ArtifactContent, Error> {
    let repository = RepoId::new(repository);
    let given = Base64UrlUnpadded::decode_vec(signature).map_err(|_| Error::Unauthenticated)?;
    let message = format!("{}\n{id}\n{expires}", repository.get());
    let expected = hmac::sign(&url_key(ctx).await?, message.as_bytes());
    if !bool::from(expected.as_ref().ct_eq(&given)) || expires < ctx.now().as_unix_millis() / 1000 {
        return Err(Error::Unauthenticated);
    }
    let row = store::get(ctx.store().reader(), repository, id)
        .await?
        .filter(|r| r.complete)
        .ok_or(Error::NotFound)?;
    let key = row.blob_sha256.ok_or(Error::Internal)?;
    let reader = attachments::blob_open(ctx, &key).await?;
    let mut tx = ctx.store().write().await?;
    store::touch(&mut tx, id, ctx.now()).await?;
    tx.commit().await?;
    Ok(ArtifactContent::new(row.size.max(0) as u64, reader))
}

/// Removes entries unused for the retention time, reservations nobody committed and what does not fit the
/// limit of a repository. Returns how many entries it removed.
pub async fn cleanup_caches(ctx: &Ctx) -> Result<u32, Error> {
    let config = settings::load(ctx).await?;
    let now = ctx.now();
    let ago = |d: Duration| Timestamp::from_unix_millis(now.as_unix_millis() - d.as_millis() as i64);
    let unused = ago(Duration::from_secs(
        u64::from(config.cache_retention_days) * 24 * 3600,
    ));
    let mut removed = 0;
    loop {
        let rows = store::unused(ctx.store().reader(), unused, ago(RESERVATION_STALE), 200).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            drop_entry(ctx, row.id).await?;
            removed += 1;
        }
    }
    let limit = i64::from(config.cache_limit_mb) * 1024 * 1024;
    let mut after = RepoId::new(0);
    loop {
        let repositories = store::repositories_with_caches(ctx.store().reader(), after, 100).await?;
        let Some(last) = repositories.last().copied() else {
            break;
        };
        for repository in repositories {
            let (_, used) = store::usage(ctx.store().reader(), Some(repository)).await?;
            if used > limit {
                make_room(ctx, repository, 0, limit).await?;
                removed += 1;
            }
        }
        after = last;
    }
    Ok(removed)
}

// ---- the JSON forms the HTTP layer hands through ----

/// [`find`] for the query of the toolkit (`keys` comma separated); the JSON answer, `None` for a miss.
pub async fn find_json(
    ctx: &Ctx,
    auth: &ResultsAuth,
    keys: &str,
    version: &str,
) -> Result<Option<Vec<u8>>, Error> {
    let keys: Vec<String> = keys.split(',').map(str::to_owned).collect();
    let Some(hit) = find(ctx, auth, &keys, version).await? else {
        return Ok(None);
    };
    serde_json::to_vec(&serde_json::json!({
        "result": "hit",
        "archiveLocation": hit.archive_location,
        "cacheKey": hit.key,
    }))
    .map(Some)
    .map_err(|_| Error::Internal)
}

/// [`reserve`] for the body `{key, version, cacheSize}`; the JSON answer `{cacheId}`.
pub async fn reserve_json(ctx: &Ctx, auth: &ResultsAuth, body: &[u8]) -> Result<Vec<u8>, Error> {
    #[derive(serde::Deserialize)]
    struct Body {
        key: String,
        version: String,
        #[serde(rename = "cacheSize", default)]
        cache_size: Option<i64>,
    }
    let request: Body = serde_json::from_slice(body).map_err(|_| Error::invalid("body", codes::INVALID))?;
    let id = reserve(
        ctx,
        auth,
        &request.key,
        &request.version,
        request.cache_size.unwrap_or(0),
    )
    .await?;
    Ok(format!("{{\"cacheId\":{id}}}").into_bytes())
}

/// [`commit`] for the body `{size}`; the JSON answer.
pub async fn commit_json(ctx: &Ctx, auth: &ResultsAuth, id: i64, body: &[u8]) -> Result<Vec<u8>, Error> {
    #[derive(serde::Deserialize, Default)]
    struct Body {
        #[serde(default)]
        size: i64,
    }
    let size = serde_json::from_slice::<Body>(body).unwrap_or_default().size;
    commit(ctx, auth, id, size).await?;
    Ok(b"{}".to_vec())
}
