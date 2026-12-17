//! Git LFS objects in transfers with other servers (E19.5): imports, pull mirrors and push mirrors.
//!
//! Git moves the pointers; the objects they name live on the remote's LFS server. After an import or a pull
//! the objects the repository's pointers name and the repository does not hold are fetched from the remote
//! (batch API, basic transfer); before a push to a mirror the objects the remote lacks are uploaded. The
//! remote's LFS URL is derived from its git URL as the git-lfs client does (`<url>.git/info/lfs`), with
//! the credentials of the mirror. Only `http` and `https` remotes take part: an SSH remote would need
//! `git-lfs-authenticate` over SSH, which the server does not speak as a client.
//!
//! The HTTP itself is [`LfsTransfer`], supplied by the wiring (no HTTP client in this crate); it applies the
//! same address guard as webhooks. A failure of one object is logged and does not fail the synchronisation:
//! the next one tries again. `cove-core` runs no process.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use cove_git::code::LfsPointers;
use cove_store::ids::RepoId;
use cove_store::lfs as store;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::objects::{begin_upload_for, open_in_repository};
use super::{is_oid, policy};
use crate::attachments::ObjectReader;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::hooks::{BoxFuture, WebhookError};

const MEDIA: &str = "application/vnd.git-lfs+json";
const MAX_COMMITS: usize = 200_000;
const MAX_ENTRIES: usize = 20_000_000;
const SCAN_TIMEOUT: Duration = Duration::from_secs(600);
const API_TIMEOUT: Duration = Duration::from_secs(60);
const OBJECT_TIMEOUT: Duration = Duration::from_secs(3600);
const BATCH: usize = 100;
const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// A request with a small body, for the batch and verify calls.
#[derive(Clone, Debug)]
pub struct TransferRequest {
    /// `GET` or `POST`.
    pub method: &'static str,
    /// The absolute URL.
    pub url: String,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
    /// The whole request takes at most this long.
    pub timeout: Duration,
    /// The most bytes of the answer to keep.
    pub max_response_bytes: usize,
}

/// The answer to a [`TransferRequest`].
#[derive(Clone, Debug)]
pub struct TransferResponse {
    /// The status code.
    pub status: u16,
    /// The body (cut at `max_response_bytes`).
    pub body: Vec<u8>,
}

/// The HTTP of Git LFS transfers with other servers. The implementation refuses the addresses webhooks
/// refuse, follows no redirects and uses no proxy.
pub trait LfsTransfer: Send + Sync + 'static {
    /// Sends a request with a small body and returns the answer whatever its status.
    fn request(&self, request: TransferRequest) -> BoxFuture<'_, Result<TransferResponse, WebhookError>>;

    /// Downloads `url` into the file `destination` (created, truncated); at most `max_bytes`. A status other
    /// than 200 is an error.
    fn download(
        &self,
        url: String,
        headers: Vec<(String, String)>,
        destination: PathBuf,
        max_bytes: u64,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<(), WebhookError>>;

    /// Uploads `size` bytes from `source` with `PUT` and returns the status.
    fn upload(
        &self,
        url: String,
        headers: Vec<(String, String)>,
        source: ObjectReader,
        size: u64,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<u16, WebhookError>>;
}

/// The LFS server of a remote.
#[derive(Clone, Debug)]
pub(crate) struct Remote {
    base: String,
    authorization: Option<String>,
}

impl Remote {
    /// The LFS endpoint of the git remote `url`; `None` for anything but `http(s)`.
    pub(crate) fn of(url: &str, credentials: Option<(&str, &str)>) -> Option<Self> {
        let parsed = url::Url::parse(url).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let mut base = parsed.as_str().trim_end_matches('/').to_owned();
        if !base.ends_with(".git") {
            base.push_str(".git");
        }
        base.push_str("/info/lfs");
        let authorization = credentials.map(|(user, password)| {
            use base64ct::Encoding;
            format!(
                "Basic {}",
                base64ct::Base64::encode_string(format!("{user}:{password}").as_bytes())
            )
        });
        Some(Self { base, authorization })
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut headers = vec![
            ("Accept".to_owned(), MEDIA.to_owned()),
            ("Content-Type".to_owned(), MEDIA.to_owned()),
        ];
        if let Some(value) = &self.authorization {
            headers.push(("Authorization".to_owned(), value.clone()));
        }
        headers
    }
}

/// What a transfer did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// Objects transferred.
    pub objects: u64,
    /// Their size in bytes.
    pub bytes: u64,
    /// Objects that could not be transferred (logged).
    pub failed: u64,
}

fn enabled(ctx: &Ctx) -> bool {
    policy(ctx).enabled && ctx.lfs_transfer().is_some()
}

async fn pointers(ctx: &Ctx, repo: RepoId) -> Result<Vec<(String, u64)>, String> {
    let scan = ctx
        .repos()
        .lfs_pointers(
            repo.get(),
            LfsPointers {
                max_commits: MAX_COMMITS,
                max_entries: MAX_ENTRIES,
            },
            library_deadline(SCAN_TIMEOUT),
        )
        .await
        .map_err(|e| format!("cannot read the pointers of the repository: {e}"))?;
    Ok(scan.pointers)
}

async fn held(ctx: &Ctx, repo: RepoId, pointers: &[(String, u64)]) -> Result<HashSet<String>, String> {
    let mut held = HashSet::new();
    for chunk in pointers.chunks(500) {
        let oids: Vec<String> = chunk.iter().map(|(oid, _)| oid.clone()).collect();
        let rows = store::get_many(ctx.store().reader(), repo, &oids)
            .await
            .map_err(|e| e.to_string())?;
        held.extend(rows.into_iter().map(|r| r.oid));
    }
    Ok(held)
}

async fn batch(
    transfer: &dyn LfsTransfer,
    remote: &Remote,
    operation: &str,
    objects: &[(String, u64)],
) -> Result<Vec<Value>, String> {
    let body = json!({
        "operation": operation,
        "transfers": ["basic"],
        "objects": objects.iter().map(|(oid, size)| json!({"oid": oid, "size": size})).collect::<Vec<_>>(),
    });
    let answer = transfer
        .request(TransferRequest {
            method: "POST",
            url: format!("{}/objects/batch", remote.base),
            headers: remote.headers(),
            body: body.to_string().into_bytes(),
            timeout: API_TIMEOUT,
            max_response_bytes: MAX_ANSWER,
        })
        .await
        .map_err(|e| e.message)?;
    if answer.status != 200 {
        return Err(format!("the LFS server answered {}", answer.status));
    }
    let value: Value =
        serde_json::from_slice(&answer.body).map_err(|_| "the LFS server's answer is not JSON".to_owned())?;
    Ok(value
        .get("objects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

fn action(object: &Value, name: &str) -> Option<(String, Vec<(String, String)>)> {
    let action = object.get("actions")?.get(name)?;
    let href = action.get("href")?.as_str()?.to_owned();
    let headers = action
        .get("header")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    Some((href, headers))
}

/// Fetches the objects the repository's pointers name and it does not hold from `remote`.
///
/// Errors: the reason as text (the pointers cannot be read, the LFS server is unreachable or refuses).
pub(crate) async fn fetch(ctx: &Ctx, repo: RepoId, remote: &Remote) -> Result<Moved, String> {
    let mut moved = Moved::default();
    if !enabled(ctx) {
        return Ok(moved);
    }
    let Some(transfer) = ctx.lfs_transfer() else {
        return Ok(moved);
    };
    let all = pointers(ctx, repo).await?;
    let have = held(ctx, repo, &all).await?;
    let missing: Vec<(String, u64)> = all
        .into_iter()
        .filter(|(oid, size)| !have.contains(oid) && is_oid(oid) && i64::try_from(*size).is_ok())
        .collect();
    let limit = policy(ctx).max_object_bytes;
    for chunk in missing.chunks(BATCH) {
        for object in batch(transfer.as_ref(), remote, "download", chunk).await? {
            let (Some(oid), Some(size)) = (
                object.get("oid").and_then(Value::as_str),
                object.get("size").and_then(Value::as_u64),
            ) else {
                continue;
            };
            let Some((href, headers)) = action(&object, "download") else {
                tracing::info!(repo = %repo, oid, "the remote does not offer an LFS object");
                moved.failed += 1;
                continue;
            };
            match fetch_one(ctx, transfer.as_ref(), repo, oid, size, href, headers, limit).await {
                Ok(()) => {
                    moved.objects += 1;
                    moved.bytes += size;
                }
                Err(error) => {
                    tracing::warn!(repo = %repo, oid, %error, "cannot fetch an LFS object");
                    moved.failed += 1;
                }
            }
        }
    }
    Ok(moved)
}

#[allow(clippy::too_many_arguments, reason = "one object's transfer")]
async fn fetch_one(
    ctx: &Ctx,
    transfer: &dyn LfsTransfer,
    repo: RepoId,
    oid: &str,
    size: u64,
    href: String,
    headers: Vec<(String, String)>,
    limit: u64,
) -> Result<(), String> {
    let mut staged = begin_upload_for(ctx, repo, oid, size)
        .await
        .map_err(|e| e.to_string())?;
    let temp = ctx.files().object_store().staging_path();
    if let Some(dir) = temp.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| e.to_string())?;
    }
    let max = if limit > 0 { limit.min(size) } else { size };
    let result = transfer
        .download(href, headers, temp.clone(), max, OBJECT_TIMEOUT)
        .await;
    let outcome = async {
        result.map_err(|e| e.message)?;
        let mut file = tokio::fs::File::open(&temp).await.map_err(|e| e.to_string())?;
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            let n = file.read(&mut buffer).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            staged.write(&buffer[..n]).await.map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    }
    .await;
    let _ = tokio::fs::remove_file(&temp).await;
    match outcome {
        Ok(()) => staged.finish().await.map_err(|e| e.to_string()),
        Err(error) => {
            staged.abort().await;
            Err(error)
        }
    }
}

/// Uploads the objects the repository holds and its pointers name to `remote`, as far as the remote lacks
/// them.
///
/// Errors: the reason as text.
pub(crate) async fn push(ctx: &Ctx, repo: RepoId, remote: &Remote) -> Result<Moved, String> {
    let mut moved = Moved::default();
    if !enabled(ctx) {
        return Ok(moved);
    }
    let Some(transfer) = ctx.lfs_transfer() else {
        return Ok(moved);
    };
    let all = pointers(ctx, repo).await?;
    let have = held(ctx, repo, &all).await?;
    let ours: Vec<(String, u64)> = all.into_iter().filter(|(oid, _)| have.contains(oid)).collect();
    for chunk in ours.chunks(BATCH) {
        for object in batch(transfer.as_ref(), remote, "upload", chunk).await? {
            let (Some(oid), Some(size)) = (
                object.get("oid").and_then(Value::as_str),
                object.get("size").and_then(Value::as_u64),
            ) else {
                continue;
            };
            let Some((href, headers)) = action(&object, "upload") else {
                // The remote has it already (or refused it per object).
                continue;
            };
            let verify = action(&object, "verify");
            match push_one(
                ctx,
                transfer.as_ref(),
                repo,
                remote,
                oid,
                size,
                (href, headers),
                verify,
            )
            .await
            {
                Ok(()) => {
                    moved.objects += 1;
                    moved.bytes += size;
                }
                Err(error) => {
                    tracing::warn!(repo = %repo, oid, %error, "cannot upload an LFS object");
                    moved.failed += 1;
                }
            }
        }
    }
    Ok(moved)
}

#[allow(clippy::too_many_arguments, reason = "one object's transfer")]
async fn push_one(
    ctx: &Ctx,
    transfer: &dyn LfsTransfer,
    repo: RepoId,
    remote: &Remote,
    oid: &str,
    size: u64,
    upload: (String, Vec<(String, String)>),
    verify: Option<(String, Vec<(String, String)>)>,
) -> Result<(), String> {
    let object = open_in_repository(ctx, repo, oid)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the object is not stored")?;
    let status = transfer
        .upload(upload.0, upload.1, object.into_reader(), size, OBJECT_TIMEOUT)
        .await
        .map_err(|e| e.message)?;
    if !(200..300).contains(&status) {
        return Err(format!("the LFS server answered {status}"));
    }
    if let Some((href, mut headers)) = verify {
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("Content-Type".to_owned(), MEDIA.to_owned()));
        }
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
            headers.push(("Accept".to_owned(), MEDIA.to_owned()));
        }
        let answer = transfer
            .request(TransferRequest {
                method: "POST",
                url: href,
                headers,
                body: json!({"oid": oid, "size": size}).to_string().into_bytes(),
                timeout: API_TIMEOUT,
                max_response_bytes: 64 * 1024,
            })
            .await
            .map_err(|e| e.message)?;
        if !(200..300).contains(&answer.status) {
            return Err(format!(
                "the LFS server answered {} to the verification",
                answer.status
            ));
        }
    }
    let _ = remote;
    Ok(())
}

/// Fetches the objects of `repo` from the git remote `url` (after an import or a pull). Failures are logged:
/// the synchronisation that moved the commits has succeeded.
pub(crate) async fn fetch_after_transfer(
    ctx: &Ctx,
    repo: RepoId,
    url: &str,
    credentials: Option<(&str, &str)>,
) {
    let Some(remote) = Remote::of(url, credentials) else {
        return;
    };
    match fetch(ctx, repo, &remote).await {
        Ok(moved) if moved.failed > 0 => {
            tracing::warn!(repo = %repo, failed = moved.failed, fetched = moved.objects, "some LFS objects could not be fetched");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(repo = %repo, %error, "cannot fetch the LFS objects of a remote"),
    }
}

/// Uploads the objects of `repo` to the git remote `url` (before a push mirror pushes the commits).
pub(crate) async fn push_before_transfer(
    ctx: &Ctx,
    repo: RepoId,
    url: &str,
    credentials: Option<(&str, &str)>,
) {
    let Some(remote) = Remote::of(url, credentials) else {
        return;
    };
    match push(ctx, repo, &remote).await {
        Ok(moved) if moved.failed > 0 => {
            tracing::warn!(repo = %repo, failed = moved.failed, sent = moved.objects, "some LFS objects could not be uploaded");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(repo = %repo, %error, "cannot upload the LFS objects to a remote"),
    }
}
