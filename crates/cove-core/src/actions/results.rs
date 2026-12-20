//! What the jobs of a run call over HTTP besides the runner protocol (E22.8, E22.9): the artifact service
//! of the toolkit's `upload-artifact` / `download-artifact` (version 4, a Twirp service with JSON bodies) and
//! the authentication both it and the cache service use.
//!
//! # The runtime token
//!
//! `act_runner` hands the job's step processes `ACTIONS_RUNTIME_TOKEN`, which it reads from the task's
//! context key `gitea_runtime_token` ([`runtime_token`] makes it). It is a JWT (HS256) whose claim
//! `scp` is `Actions.Results:<run id>:<job id>`: the toolkit reads the two ids from there and sends them
//! back as `workflow_run_backend_id` and `workflow_job_run_backend_id`. The server checks the signature
//! (a key derived from the instance key) and that the task still runs; the job token (`cvjt_...`) is
//! accepted too, as Gitea accepts the task token for older runners.
//!
//! # The artifact service
//!
//! Provenance: the calls and messages follow Gitea's `routers/api/actions/artifactsv4.go` (MIT, see
//! THIRD-PARTY-NOTICES.md); the toolkit is the contract.
//!
//! | Step | Call |
//! |---|---|
//! | upload | `CreateArtifact` answers a signed URL; `PUT <url>&comp=block&blockid=...` per block (Azure blob style), `comp=blocklist` with the block order as XML; `FinalizeArtifact` with size and `sha256:` hash |
//! | download | `ListArtifacts`, `GetSignedArtifactURL` answers a signed URL; `GET <url>` is the content (a zip) |
//! | delete | `DeleteArtifact` |
//!
//! The signed URLs carry `sig` (HMAC), `expires` and the task id, and need no `Authorization` (the toolkit
//! sends none to blob storage). An artifact belongs to a run; its content is an object of the store shared
//! with attachments.

use std::path::PathBuf;
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::Timestamp;
use cove_store::actions::artifacts as store;
use cove_store::actions::runs as runs_store;
use cove_store::ids::{ActionJobId, ActionRunId, ActionTaskId, RepoId};
use ring::hmac;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::tasks::JOB_TOKEN_PREFIX;
use super::{hash_secret, settings};
use crate::attachments::{self, ObjectReader};
use crate::auth_sources::secrets as sealing;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

/// The path of the artifact service (the toolkit appends the method).
pub const ARTIFACT_SERVICE: &str = "/twirp/github.actions.results.api.v1.ArtifactService";
/// The largest JSON body of a call and of a block list.
pub const CALL_BODY_MAX: usize = 1024 * 1024;
/// How long a runtime token and a signed URL are valid.
const TOKEN_LIFETIME: Duration = Duration::from_secs(24 * 3600);
const URL_LIFETIME: Duration = Duration::from_secs(3600);
/// The most chunks one upload may have.
pub const CHUNKS_MAX: i64 = 100_000;
/// An upload nobody touched for this long is dropped.
const UPLOAD_STALE: Duration = Duration::from_secs(24 * 3600);

/// Who a call is for: a running task and what it belongs to.
#[derive(Clone, Copy, Debug)]
pub struct ResultsAuth {
    /// The task.
    pub task: ActionTaskId,
    /// Its run.
    pub run: ActionRunId,
    /// Its job.
    pub job: ActionJobId,
    /// The repository.
    pub repository: RepoId,
}

async fn signing_key(ctx: &Ctx) -> Result<hmac::Key, Error> {
    let instance = sealing::instance_key(ctx).await?;
    let root = hmac::Key::new(hmac::HMAC_SHA256, &instance);
    let derived = hmac::sign(&root, b"ferabido-cove actions results v1");
    Ok(hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref()))
}

/// The value of `ACTIONS_RUNTIME_TOKEN` for a task: a JWT, valid while the task runs (and at most a day).
pub async fn runtime_token(
    ctx: &Ctx,
    task: ActionTaskId,
    run: ActionRunId,
    job: ActionJobId,
) -> Result<String, Error> {
    let now = ctx.now().as_unix_millis() / 1000;
    let claims = json!({
        "nbf": now,
        "exp": now + TOKEN_LIFETIME.as_secs() as i64,
        "scp": format!("Actions.Results:{}:{}", run.get(), job.get()),
        "ac": "[{\"Scope\":\"\",\"Permission\":3}]",
        "TaskID": task.get(),
        "RunID": run.get(),
        "JobID": job.get(),
    });
    let header = Base64UrlUnpadded::encode_string(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = Base64UrlUnpadded::encode_string(claims.to_string().as_bytes());
    let signing_input = format!("{header}.{payload}");
    let signature = hmac::sign(&signing_key(ctx).await?, signing_input.as_bytes());
    Ok(format!(
        "{signing_input}.{}",
        Base64UrlUnpadded::encode_string(signature.as_ref())
    ))
}

async fn running_task(ctx: &Ctx, id: i64) -> Result<ResultsAuth, Error> {
    let task = runs_store::get_task(ctx.store().reader(), ActionTaskId::new(id))
        .await?
        .filter(|t| t.status == "running")
        .ok_or(Error::Unauthenticated)?;
    Ok(ResultsAuth {
        task: task.id,
        run: task.run_id,
        job: task.job_id,
        repository: task.repository_id,
    })
}

/// Who the bearer token of a call is: a runtime token or a job token of a running task.
///
/// Errors: `Unauthenticated` for anything else, whatever was wrong.
pub async fn authenticate(ctx: &Ctx, bearer: &str) -> Result<ResultsAuth, Error> {
    if bearer.starts_with(JOB_TOKEN_PREFIX) {
        let task = runs_store::get_task_by_token(ctx.store().reader(), &hash_secret(bearer))
            .await?
            .filter(|t| t.status == "running")
            .ok_or(Error::Unauthenticated)?;
        return Ok(ResultsAuth {
            task: task.id,
            run: task.run_id,
            job: task.job_id,
            repository: task.repository_id,
        });
    }
    let mut parts = bearer.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Error::Unauthenticated);
    };
    let signature = Base64UrlUnpadded::decode_vec(signature).map_err(|_| Error::Unauthenticated)?;
    hmac::verify(
        &signing_key(ctx).await?,
        format!("{header}.{payload}").as_bytes(),
        &signature,
    )
    .map_err(|_| Error::Unauthenticated)?;
    let claims: Value = Base64UrlUnpadded::decode_vec(payload)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(Error::Unauthenticated)?;
    let now = ctx.now().as_unix_millis() / 1000;
    if claims["exp"].as_i64().is_none_or(|exp| exp < now)
        || claims["nbf"].as_i64().is_none_or(|nbf| nbf > now)
    {
        return Err(Error::Unauthenticated);
    }
    running_task(ctx, claims["TaskID"].as_i64().ok_or(Error::Unauthenticated)?).await
}

// ---- signed URLs ----

/// What a signed URL carries.
#[derive(Clone, Debug)]
pub struct SignedQuery {
    /// The signature.
    pub sig: String,
    /// Until when (Unix seconds).
    pub expires: String,
    /// The artifact's name.
    pub artifact_name: String,
    /// The task.
    pub task_id: String,
}

fn url_message(endpoint: &str, expires: &str, name: &str, task: &str) -> String {
    format!("{endpoint}\n{expires}\n{name}\n{task}")
}

async fn signed_url(ctx: &Ctx, endpoint: &str, name: &str, task: ActionTaskId) -> Result<String, Error> {
    let expires = (ctx.now().as_unix_millis() / 1000 + URL_LIFETIME.as_secs() as i64).to_string();
    let task_text = task.get().to_string();
    let signature = hmac::sign(
        &signing_key(ctx).await?,
        url_message(endpoint, &expires, name, &task_text).as_bytes(),
    );
    Ok(format!(
        "{}{ARTIFACT_SERVICE}/{endpoint}?sig={}&expires={expires}&artifactName={}&taskID={task_text}",
        ctx.base_url().trim_end_matches('/'),
        Base64UrlUnpadded::encode_string(signature.as_ref()),
        percent_encode(name),
    ))
}

fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A verified signed URL: the task it was made for and the artifact it names.
#[derive(Clone, Debug)]
pub struct Signed {
    /// The task.
    pub auth: ResultsAuth,
    /// The artifact's name.
    pub artifact_name: String,
}

/// Checks a signed URL of `endpoint` (`UploadArtifact` or `DownloadArtifact`).
///
/// Errors: `Unauthenticated` for a wrong signature, an expired link or a task that does not run.
pub async fn verify_signed(ctx: &Ctx, endpoint: &str, query: &SignedQuery) -> Result<Signed, Error> {
    let signature = Base64UrlUnpadded::decode_vec(&query.sig).map_err(|_| Error::Unauthenticated)?;
    let message = url_message(endpoint, &query.expires, &query.artifact_name, &query.task_id);
    let expected = hmac::sign(&signing_key(ctx).await?, message.as_bytes());
    if !bool::from(expected.as_ref().ct_eq(&signature)) {
        return Err(Error::Unauthenticated);
    }
    let expires: i64 = query.expires.parse().map_err(|_| Error::Unauthenticated)?;
    if expires < ctx.now().as_unix_millis() / 1000 {
        return Err(Error::Unauthenticated);
    }
    let task: i64 = query.task_id.parse().map_err(|_| Error::Unauthenticated)?;
    Ok(Signed {
        auth: running_task(ctx, task).await?,
        artifact_name: query.artifact_name.clone(),
    })
}

// ---- the JSON calls ----

/// A field of a protobuf-JSON message by its snake_case or camelCase name.
fn field<'a>(message: &'a Value, snake: &str) -> Option<&'a Value> {
    if let Some(value) = message.get(snake) {
        return Some(value);
    }
    let mut camel = String::new();
    let mut upper = false;
    for c in snake.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            camel.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            camel.push(c);
        }
    }
    message.get(camel.as_str())
}

/// A 64-bit integer, which protobuf-JSON writes as a string (a number is accepted too).
fn int(value: &Value) -> Option<i64> {
    let value = value.get("value").unwrap_or(value);
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

fn text(value: &Value) -> Option<&str> {
    value.get("value").unwrap_or(value).as_str()
}

fn bad(field: &'static str) -> Error {
    Error::invalid(field, codes::INVALID)
}

/// Whether `name` is a name the toolkit accepts for an artifact.
pub(crate) fn clean_artifact_name(name: &str) -> Result<&str, Error> {
    if name.is_empty() {
        return Err(Error::invalid("name", codes::REQUIRED));
    }
    if name.len() > 255 {
        return Err(Error::invalid("name", codes::TOO_LONG));
    }
    if name.chars().any(|c| c.is_control() || "\"\\/:<>|*?".contains(c)) {
        return Err(bad("name"));
    }
    Ok(name)
}

fn require_run(auth: &ResultsAuth, message: &Value) -> Result<(), Error> {
    let run = field(message, "workflow_run_backend_id")
        .and_then(int)
        .ok_or_else(|| bad("workflow_run_backend_id"))?;
    if run == auth.run.get() {
        Ok(())
    } else {
        Err(bad("workflow_run_backend_id"))
    }
}

fn timestamp_text(time: Timestamp) -> String {
    time.to_string()
}

/// Handles one call of the artifact service (`method` is the last path segment) and returns the JSON
/// answer.
///
/// Errors: `Unauthenticated`, `NotFound` (an artifact that is not there), `Invalid` (the body or a field),
/// `Conflict`.
pub async fn artifact_call(
    ctx: &Ctx,
    auth: &ResultsAuth,
    method: &str,
    body: &[u8],
) -> Result<Vec<u8>, Error> {
    let message: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(body).map_err(|_| bad("body"))?
    };
    require_run(auth, &message)?;
    let answer = match method {
        "CreateArtifact" => create_artifact(ctx, auth, &message).await?,
        "FinalizeArtifact" => finalize_artifact(ctx, auth, &message).await?,
        "ListArtifacts" => list_artifacts(ctx, auth, &message).await?,
        "GetSignedArtifactURL" => {
            let name = field(&message, "name")
                .and_then(text)
                .ok_or_else(|| bad("name"))?;
            let row = store::get_by_name(ctx.store().reader(), auth.run, name)
                .await?
                .filter(|r| r.status == "available")
                .ok_or(Error::NotFound)?;
            json!({"signedUrl": signed_url(ctx, "DownloadArtifact", &row.name, auth.task).await?})
        }
        "DeleteArtifact" => {
            let name = field(&message, "name")
                .and_then(text)
                .ok_or_else(|| bad("name"))?;
            let row = store::get_by_name(ctx.store().reader(), auth.run, name)
                .await?
                .ok_or(Error::NotFound)?;
            remove_rows(ctx, row.id).await?;
            json!({"ok": true, "artifactId": row.id.to_string()})
        }
        _ => return Err(Error::NotFound),
    };
    serde_json::to_vec(&answer).map_err(|_| Error::Internal)
}

async fn create_artifact(ctx: &Ctx, auth: &ResultsAuth, message: &Value) -> Result<Value, Error> {
    let name = clean_artifact_name(field(message, "name").and_then(text).ok_or_else(|| bad("name"))?)?;
    let requested = field(message, "expires_at")
        .and_then(text)
        .and_then(|t| t.parse::<Timestamp>().ok())
        .map(|at| (at.as_unix_millis() - ctx.now().as_unix_millis()) / (24 * 3600 * 1000));
    let id = begin_upload(ctx, auth, name, requested).await?;
    let url = signed_url(ctx, "UploadArtifact", name, auth.task).await?;
    Ok(json!({"ok": true, "signedUploadUrl": format!("{url}&artifactID={id}")}))
}

/// Starts (or, for a rerun, resets) the upload of the artifact `name` of the task's run and returns its id.
/// `requested_days` asks for less retention than the instance keeps; never for more.
pub(crate) async fn begin_upload(
    ctx: &Ctx,
    auth: &ResultsAuth,
    name: &str,
    requested_days: Option<i64>,
) -> Result<i64, Error> {
    let name = clean_artifact_name(name)?;
    let config = settings::load(ctx).await?;
    let now = ctx.now();
    let max_days = i64::from(config.artifact_retention_days);
    let days = requested_days.map_or(max_days, |days| days.clamp(1, max_days));
    let expires = Timestamp::from_unix_millis(now.as_unix_millis() + days * 24 * 3600 * 1000);
    let mut tx = ctx.store().write().await?;
    let (id, old) = store::begin(&mut tx, auth.repository, auth.run, auth.task, name, expires, now).await?;
    tx.commit().await?;
    remove_files(old).await;
    Ok(id)
}

/// The pieces of an upload in their final order: by the block list when there is one, else as they came.
fn ordered(chunks: Vec<store::ChunkRow>, block_list: Option<&str>) -> Result<Vec<store::ChunkRow>, Error> {
    let Some(list) = block_list else {
        return Ok(chunks);
    };
    let ids: Vec<String> = serde_json::from_str(list).map_err(|_| Error::Internal)?;
    let mut out = Vec::new();
    for id in ids {
        // The newest piece of a block id wins.
        let chunk = chunks
            .iter()
            .rev()
            .find(|c| c.block_id == id)
            .ok_or_else(|| Error::invalid("block_list", codes::UNKNOWN))?;
        out.push(chunk.clone());
    }
    Ok(out)
}

async fn finalize_artifact(ctx: &Ctx, auth: &ResultsAuth, message: &Value) -> Result<Value, Error> {
    let name = field(message, "name").and_then(text).ok_or_else(|| bad("name"))?;
    let announced = field(message, "size").and_then(int);
    let hash = field(message, "hash")
        .and_then(text)
        .and_then(|h| h.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase);
    let row = store::get_by_name(ctx.store().reader(), auth.run, name)
        .await?
        .filter(|r| r.task_id == auth.task)
        .ok_or(Error::NotFound)?;
    if row.status != "uploading" {
        return Err(Error::conflict(codes::ALREADY_EXISTS));
    }
    let chunks = ordered(
        store::chunks(ctx.store().reader(), row.id).await?,
        row.block_list.as_deref(),
    )?;
    if chunks.is_empty() {
        return Err(Error::invalid("name", codes::REQUIRED));
    }
    // Join the pieces into one file while hashing it.
    let path = attachments::blob_staging_path(ctx).await?;
    let result = join(&chunks, &path).await;
    let (key, size) = match result {
        Ok(done) => done,
        Err(error) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(error);
        }
    };
    if announced.is_some_and(|n| n != size as i64) || hash.as_deref().is_some_and(|h| h != key) {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(Error::invalid("hash", codes::INCORRECT));
    }
    let _gate = attachments::blob_gate(ctx).await;
    attachments::blob_put(ctx, &key, &path).await?;
    let mut tx = ctx.store().write().await?;
    let paths = store::delete_chunks(&mut tx, row.id).await?;
    store::finish(&mut tx, row.id, &key, size as i64, ctx.now()).await?;
    tx.commit().await?;
    remove_files(paths).await;
    Ok(json!({"ok": true, "artifactId": row.id.to_string()}))
}

async fn join(chunks: &[store::ChunkRow], into: &std::path::Path) -> Result<(String, u64), Error> {
    let mut out = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(into)
        .await
        .map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    for chunk in chunks {
        let mut file = tokio::fs::File::open(&chunk.path).await.map_err(io_error)?;
        loop {
            let n = file.read(&mut buffer).await.map_err(io_error)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            out.write_all(&buffer[..n]).await.map_err(io_error)?;
            total += n as u64;
        }
    }
    out.flush().await.map_err(io_error)?;
    out.sync_all().await.map_err(io_error)?;
    let key: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((key, total))
}

async fn list_artifacts(ctx: &Ctx, auth: &ResultsAuth, message: &Value) -> Result<Value, Error> {
    let name_filter = field(message, "name_filter").and_then(text);
    let id_filter = field(message, "id_filter").and_then(int);
    let rows = store::list_for_run(ctx.store().reader(), auth.run, true, 1000).await?;
    let artifacts: Vec<Value> = rows
        .into_iter()
        .filter(|r| name_filter.is_none_or(|n| n == r.name) && id_filter.is_none_or(|i| i == r.id))
        .map(|r| {
            json!({
                "workflowRunBackendId": auth.run.get().to_string(),
                "workflowJobRunBackendId": auth.job.get().to_string(),
                "databaseId": r.id.to_string(),
                "name": r.name,
                "size": r.size.to_string(),
                "createdAt": timestamp_text(r.created_at),
            })
        })
        .collect();
    Ok(json!({"artifacts": artifacts}))
}

pub(crate) fn io_error(error: std::io::Error) -> Error {
    tracing::error!(%error, "an artifact file operation failed");
    Error::Internal
}

pub(crate) async fn remove_files(paths: Vec<String>) {
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Deletes an artifact row and the staging files of an unfinished upload. The object stays until the
/// cleanup finds that no row uses it.
pub(crate) async fn remove_rows(ctx: &Ctx, id: i64) -> Result<(), Error> {
    let mut tx = ctx.store().write().await?;
    let paths = store::delete(&mut tx, id).await?;
    tx.commit().await?;
    remove_files(paths).await;
    Ok(())
}

// ---- uploading pieces and downloading ----

/// A piece of an upload while its bytes arrive.
pub struct ChunkWriter {
    path: PathBuf,
    file: Option<tokio::fs::File>,
    size: u64,
    limit: u64,
}

/// Starts a piece. The limit is the size an artifact may have.
pub async fn begin_chunk(ctx: &Ctx) -> Result<ChunkWriter, Error> {
    let path = attachments::blob_staging_path(ctx).await?;
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
        .map_err(io_error)?;
    let limit = u64::from(settings::load(ctx).await?.artifact_max_mb) * 1024 * 1024;
    Ok(ChunkWriter {
        path,
        file: Some(file),
        size: 0,
        limit,
    })
}

impl ChunkWriter {
    /// Adds bytes. Over the size limit the piece is dropped and the call fails.
    ///
    /// Errors: `Invalid` on `file` (`too_large`).
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.size += bytes.len() as u64;
        if self.size > self.limit {
            self.discard().await;
            return Err(Error::invalid("file", codes::TOO_LARGE));
        }
        let file = self.file.as_mut().ok_or(Error::Internal)?;
        file.write_all(bytes).await.map_err(io_error)
    }

    async fn discard(&mut self) {
        if self.file.take().is_some() {
            let _ = tokio::fs::remove_file(&self.path).await;
        }
    }

    /// Drops the piece.
    pub async fn abort(mut self) {
        self.discard().await;
    }
}

/// Stores a piece of the artifact the signed URL names. `comp` is `block` or `appendBlock` (or empty for
/// a whole blob, which replaces what came before); `block_id` is the block's id when the client names
/// one.
///
/// Errors: `NotFound` (no such upload, or one of another task), `Invalid`, `Conflict`.
pub async fn put_chunk(
    ctx: &Ctx,
    signed: &Signed,
    comp: &str,
    block_id: Option<&str>,
    mut writer: ChunkWriter,
) -> Result<(), Error> {
    let Some(file) = writer.file.take() else {
        return Err(Error::Internal);
    };
    file.sync_all().await.map_err(io_error)?;
    drop(file);
    let path = writer.path.clone();
    let size = writer.size;
    let outcome = store_chunk_row(ctx, signed, comp, block_id, &path, size).await;
    match outcome {
        Ok(old) => {
            remove_files(old).await;
            Ok(())
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(error)
        }
    }
}

async fn store_chunk_row(
    ctx: &Ctx,
    signed: &Signed,
    comp: &str,
    block_id: Option<&str>,
    path: &std::path::Path,
    size: u64,
) -> Result<Vec<String>, Error> {
    let limit = i64::from(settings::load(ctx).await?.artifact_max_mb) * 1024 * 1024;
    let mut tx = ctx.store().write().await?;
    let row = store::get_by_name(&mut tx, signed.auth.run, &signed.artifact_name)
        .await?
        .filter(|r| r.task_id == signed.auth.task && r.status == "uploading")
        .ok_or(Error::NotFound)?;
    let mut old = Vec::new();
    if comp.is_empty() {
        old = store::delete_chunks(&mut tx, row.id).await?;
    }
    if store::chunk_count(&mut tx, row.id).await? >= CHUNKS_MAX
        || store::chunk_bytes(&mut tx, row.id).await? + size as i64 > limit
    {
        return Err(Error::invalid("file", codes::TOO_LARGE));
    }
    store::add_chunk(
        &mut tx,
        row.id,
        block_id.unwrap_or(""),
        size as i64,
        &path.to_string_lossy(),
        ctx.now(),
    )
    .await?;
    tx.commit().await?;
    Ok(old)
}

/// The block ids an XML block list names, in order (`Latest`, `Committed` and `Uncommitted` entries).
fn parse_block_list(xml: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[..close];
        rest = &rest[close + 1..];
        if matches!(tag, "Latest" | "Committed" | "Uncommitted")
            && let Some(end) = rest.find('<')
        {
            ids.push(rest[..end].trim().to_owned());
            rest = &rest[end..];
        }
    }
    ids
}

/// Stores the order of the blocks of an upload (`comp=blocklist`).
///
/// Errors: `NotFound`, `Invalid` on `body`.
pub async fn put_block_list(ctx: &Ctx, signed: &Signed, xml: &[u8]) -> Result<(), Error> {
    let xml = std::str::from_utf8(xml).map_err(|_| bad("body"))?;
    let ids = parse_block_list(xml);
    let mut tx = ctx.store().write().await?;
    let row = store::get_by_name(&mut tx, signed.auth.run, &signed.artifact_name)
        .await?
        .filter(|r| r.task_id == signed.auth.task && r.status == "uploading")
        .ok_or(Error::NotFound)?;
    let list = serde_json::to_string(&ids).map_err(|_| Error::Internal)?;
    store::set_block_list(&mut tx, row.id, &list, ctx.now()).await?;
    tx.commit().await?;
    Ok(())
}

/// The content of a finished artifact.
pub struct ArtifactContent {
    /// Its size in bytes.
    pub size: u64,
    reader: ObjectReader,
}

impl ArtifactContent {
    /// The content as a stream of chunks.
    pub fn into_stream(self) -> attachments::ByteStream {
        attachments::ByteStream::new(self.reader)
    }

    pub(crate) fn new(size: u64, reader: ObjectReader) -> Self {
        Self { size, reader }
    }
}

impl std::fmt::Debug for ArtifactContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactContent")
            .field("size", &self.size)
            .finish()
    }
}

/// Opens the artifact a signed download URL names.
///
/// Errors: `NotFound`.
pub async fn open_download(ctx: &Ctx, signed: &Signed) -> Result<ArtifactContent, Error> {
    let row = store::get_by_name(ctx.store().reader(), signed.auth.run, &signed.artifact_name)
        .await?
        .filter(|r| r.status == "available")
        .ok_or(Error::NotFound)?;
    let key = row.blob_sha256.ok_or(Error::Internal)?;
    let reader = attachments::blob_open(ctx, &key).await?;
    Ok(ArtifactContent::new(row.size.max(0) as u64, reader))
}

/// Drops uploads nobody finished and artifacts past their retention. Returns how many it dropped.
pub async fn cleanup_artifacts(ctx: &Ctx) -> Result<u32, Error> {
    let now = ctx.now();
    let mut dropped = 0;
    let stale_before = Timestamp::from_unix_millis(now.as_unix_millis() - UPLOAD_STALE.as_millis() as i64);
    loop {
        let mut rows = store::stale_uploads(ctx.store().reader(), stale_before, 200).await?;
        rows.extend(store::expired(ctx.store().reader(), now, 200).await?);
        if rows.is_empty() {
            break;
        }
        for row in rows {
            remove_rows(ctx, row.id).await?;
            dropped += 1;
        }
    }
    Ok(dropped)
}
