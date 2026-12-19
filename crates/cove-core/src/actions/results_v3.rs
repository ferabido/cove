//! The older artifact protocol (versions 1 to 3 of the toolkit's `actions/upload-artifact` and
//! `actions/download-artifact`), which Gitea serves below `/api/actions_pipeline/_apis/pipelines/workflows`.
//! It shares storage, retention and limits with the version 4 service of [`super::results`].
//!
//! Provenance: the routes and messages follow Gitea's `routers/api/actions/artifacts.go` (MIT, see
//! THIRD-PARTY-NOTICES.md); the toolkit (`upload-http-client.ts`, `download-http-client.ts`) is the contract.
//!
//! | Step | Call (all with the runtime token as bearer; `{run}` is the run id of the token) |
//! |---|---|
//! | create | `POST .../{run}/artifacts` with `{"Type":"actions_storage","Name":..,"RetentionDays":..}` answers `fileContainerResourceUrl` |
//! | upload a file | `PUT <container>?itemPath=<name>/<relative path>` with `Content-Range` (and `Content-Encoding: gzip` when the toolkit compressed it); a big file comes in several ranges |
//! | confirm | `PATCH .../{run}/artifacts?artifactName=<name>` |
//! | list | `GET .../{run}/artifacts` answers `{count, value: [{name, fileContainerResourceUrl}]}` |
//! | download | `GET <container>?itemPath=<name>` lists `{path, itemType, contentLocation}`, then `GET <contentLocation>` per file |
//!
//! # Storage
//!
//! A version 3 artifact has many files, the shared storage one object per artifact. The pieces of an upload
//! are staging chunks like those of version 4 (their block id carries `g` or `p` for gzip or plain, the
//! range start and the path). Confirming joins them into a zip file of stored (uncompressed) entries,
//! decompressing what the toolkit gzipped, and keeps the offset and size of every file in the artifact's
//! `block_list` column, so that a single file is read by skipping to its offset. People download the same
//! zip as for a version 4 artifact.

use std::io::{SeekFrom, Write as _};

use cove_store::actions::artifacts as store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::results::{
    ArtifactContent, ChunkWriter, ResultsAuth, Signed, begin_upload, io_error, put_chunk, remove_files,
};
use super::settings;
use crate::attachments;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

/// The path below the application where the toolkit looks (`ACTIONS_RUNTIME_URL` ends with
/// `/api/actions_pipeline/`).
pub const PIPELINE_BASE: &str = "/api/actions_pipeline/_apis/pipelines/workflows";
/// The most files of one artifact (a zip file without extensions holds 65535 entries).
const FILES_MAX: usize = 65_000;
/// The longest path of a file inside an artifact.
const PATH_MAX: usize = 1024;

#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    offset: u64,
    size: u64,
}

fn bad(field: &'static str) -> Error {
    Error::invalid(field, codes::INVALID)
}

fn check_run(auth: &ResultsAuth, run: i64) -> Result<(), Error> {
    if run == auth.run.get() {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}

fn container_url(ctx: &Ctx, run: i64, id: i64) -> String {
    format!(
        "{}{PIPELINE_BASE}/{run}/artifacts/{id}",
        ctx.base_url().trim_end_matches('/')
    )
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `POST .../{run}/artifacts`: makes (or resets) the artifact and answers where to upload its files.
///
/// Errors: `Forbidden` (a run that is not the task's), `Invalid`.
pub async fn create(ctx: &Ctx, auth: &ResultsAuth, run: i64, body: &[u8]) -> Result<Value, Error> {
    check_run(auth, run)?;
    let message: Value = serde_json::from_slice(body).map_err(|_| bad("body"))?;
    let name = ["Name", "name"]
        .iter()
        .find_map(|k| message.get(*k))
        .and_then(Value::as_str)
        .ok_or_else(|| bad("name"))?;
    let days = ["RetentionDays", "retentionDays"]
        .iter()
        .find_map(|k| message.get(*k))
        .and_then(Value::as_i64)
        .filter(|d| *d > 0);
    let id = begin_upload(ctx, auth, name, days).await?;
    Ok(json!({
        "fileContainerResourceUrl": format!("{}/upload", container_url(ctx, run, id)),
        "name": name,
        "type": "actions_storage",
    }))
}

/// A file path inside an artifact, relative to its name, cleaned (`/` separators, no `.` or `..`).
fn relative_path(name: &str, item_path: &str) -> Result<String, Error> {
    let item = item_path.replace('\\', "/");
    let rest = item
        .strip_prefix(name)
        .and_then(|r| r.strip_prefix('/'))
        .ok_or_else(|| bad("item_path"))?;
    if rest.is_empty() || rest.len() > PATH_MAX {
        return Err(bad("item_path"));
    }
    let mut parts = Vec::new();
    for part in rest.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.chars().any(char::is_control) {
            return Err(bad("item_path"));
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err(bad("item_path"));
    }
    Ok(parts.join("/"))
}

async fn uploading(ctx: &Ctx, auth: &ResultsAuth, run: i64, id: i64) -> Result<store::ArtifactRow, Error> {
    check_run(auth, run)?;
    store::get(ctx.store().reader(), id)
        .await?
        .filter(|r| r.run_id == auth.run && r.task_id == auth.task && r.status == "uploading")
        .ok_or(Error::NotFound)
}

/// Where a range of a file goes.
#[derive(Clone, Copy, Debug)]
pub struct FileTarget<'a> {
    /// The run id of the URL.
    pub run: i64,
    /// The artifact id of the URL.
    pub id: i64,
    /// The `itemPath` query: `<name>/<relative path>`.
    pub item_path: &'a str,
    /// Whether the stream is gzip (`Content-Encoding`).
    pub gzip: bool,
    /// The first byte of the range.
    pub start: u64,
}

/// `PUT <container>?itemPath=..`: stores one range of a file (`start` is the first byte of the range in the
/// stream the toolkit sends, which is gzip when `gzip`). The same range again replaces the earlier one.
///
/// Errors: `Forbidden`, `NotFound`, `Invalid` (`item_path`, too large).
pub async fn put_file(
    ctx: &Ctx,
    auth: &ResultsAuth,
    target: FileTarget<'_>,
    writer: ChunkWriter,
) -> Result<(), Error> {
    let FileTarget {
        run,
        id,
        item_path,
        gzip,
        start,
    } = target;
    let row = match uploading(ctx, auth, run, id).await {
        Ok(row) => row,
        Err(error) => {
            writer.abort().await;
            return Err(error);
        }
    };
    let path = match relative_path(&row.name, item_path) {
        Ok(path) => path,
        Err(error) => {
            writer.abort().await;
            return Err(error);
        }
    };
    let block = format!("{}:{start:016x}:{path}", if gzip { 'g' } else { 'p' });
    let signed = Signed {
        auth: *auth,
        artifact_name: row.name,
    };
    put_chunk(ctx, &signed, "block", Some(&block), writer).await
}

struct Piece {
    start: u64,
    gzip: bool,
    path: String,
    chunk: store::ChunkRow,
}

fn parse_block(chunk: &store::ChunkRow) -> Option<Piece> {
    let (flag, rest) = chunk.block_id.split_once(':')?;
    let (start, path) = rest.split_once(':')?;
    Some(Piece {
        start: u64::from_str_radix(start, 16).ok()?,
        gzip: flag == "g",
        path: path.to_owned(),
        chunk: chunk.clone(),
    })
}

/// The files of an upload with their pieces in order: by path, the newest piece of a start wins, and the
/// pieces must follow one another without a gap.
fn group(chunks: &[store::ChunkRow]) -> Result<Vec<(String, bool, Vec<store::ChunkRow>)>, Error> {
    let mut pieces: Vec<Piece> = chunks.iter().filter_map(parse_block).collect();
    // Chunks come in arrival order; a stable sort by (path, start) keeps the newest last for equal starts.
    pieces.sort_by(|a, b| (&a.path, a.start).cmp(&(&b.path, b.start)));
    let mut files: Vec<(String, bool, Vec<store::ChunkRow>)> = Vec::new();
    let mut index = 0;
    while index < pieces.len() {
        let path = pieces[index].path.clone();
        let gzip = pieces[index].gzip;
        let mut list: Vec<store::ChunkRow> = Vec::new();
        let mut end = 0_u64;
        while index < pieces.len() && pieces[index].path == path {
            let piece = &pieces[index];
            let newer = pieces
                .get(index + 1)
                .is_some_and(|n| n.path == path && n.start == piece.start);
            index += 1;
            if newer {
                continue;
            }
            if piece.start != end {
                return Err(Error::invalid("content_range", codes::INCORRECT));
            }
            end += piece.chunk.size.max(0) as u64;
            list.push(piece.chunk.clone());
        }
        files.push((path, gzip, list));
    }
    Ok(files)
}

/// The DOS date and time of a zip entry for a moment.
fn dos_time(ctx: &Ctx) -> (u16, u16) {
    let secs = ctx.now().as_unix_millis().div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let date = ((year - 1980).clamp(0, 127) as u16) << 9 | (month as u16) << 5 | day as u16;
    let time = ((rest / 3600) as u16) << 11 | (((rest % 3600) / 60) as u16) << 5 | ((rest % 60) / 2) as u16;
    (date, time)
}

/// Writes one entry (stored) of `chunks` into the zip and returns its crc, size and data offset.
async fn write_entry(
    out: &mut tokio::fs::File,
    path: &str,
    gzip: bool,
    chunks: &[store::ChunkRow],
    stamp: (u16, u16),
    budget: &mut u64,
) -> Result<(u32, u64, u64, u64), Error> {
    let header_at = out.stream_position().await.map_err(io_error)?;
    if header_at >= u64::from(u32::MAX) {
        return Err(Error::invalid("file", codes::TOO_LARGE));
    }
    let mut header = Vec::with_capacity(30 + path.len());
    header.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
    header.extend_from_slice(&20_u16.to_le_bytes());
    header.extend_from_slice(&0x0800_u16.to_le_bytes());
    header.extend_from_slice(&0_u16.to_le_bytes());
    header.extend_from_slice(&stamp.1.to_le_bytes());
    header.extend_from_slice(&stamp.0.to_le_bytes());
    header.extend_from_slice(&[0; 12]);
    header.extend_from_slice(&(path.len() as u16).to_le_bytes());
    header.extend_from_slice(&0_u16.to_le_bytes());
    header.extend_from_slice(path.as_bytes());
    out.write_all(&header).await.map_err(io_error)?;
    let data_at = header_at + header.len() as u64;

    let mut crc = flate2::Crc::new();
    let mut size = 0_u64;
    let mut decoder = gzip.then(|| flate2::write::GzDecoder::new(Vec::new()));
    let mut buffer = vec![0_u8; 64 * 1024];
    for chunk in chunks {
        let mut file = tokio::fs::File::open(&chunk.path).await.map_err(io_error)?;
        loop {
            let n = file.read(&mut buffer).await.map_err(io_error)?;
            if n == 0 {
                break;
            }
            let plain: Vec<u8>;
            let bytes: &[u8] = if let Some(decoder) = decoder.as_mut() {
                decoder
                    .write_all(&buffer[..n])
                    .map_err(|_| Error::invalid("file", codes::INCORRECT))?;
                plain = std::mem::take(decoder.get_mut());
                &plain
            } else {
                &buffer[..n]
            };
            if bytes.len() as u64 > *budget {
                return Err(Error::invalid("file", codes::TOO_LARGE));
            }
            *budget -= bytes.len() as u64;
            crc.update(bytes);
            size += bytes.len() as u64;
            out.write_all(bytes).await.map_err(io_error)?;
        }
    }
    if let Some(mut decoder) = decoder {
        decoder
            .try_finish()
            .map_err(|_| Error::invalid("file", codes::INCORRECT))?;
        let rest = std::mem::take(decoder.get_mut());
        if rest.len() as u64 > *budget {
            return Err(Error::invalid("file", codes::TOO_LARGE));
        }
        *budget -= rest.len() as u64;
        crc.update(&rest);
        size += rest.len() as u64;
        out.write_all(&rest).await.map_err(io_error)?;
    }
    if size >= u64::from(u32::MAX) {
        return Err(Error::invalid("file", codes::TOO_LARGE));
    }
    let end = out.stream_position().await.map_err(io_error)?;
    // Patch the crc and the sizes into the header, then go back to the end.
    let mut patch = Vec::with_capacity(12);
    patch.extend_from_slice(&crc.sum().to_le_bytes());
    patch.extend_from_slice(&(size as u32).to_le_bytes());
    patch.extend_from_slice(&(size as u32).to_le_bytes());
    out.seek(SeekFrom::Start(header_at + 14))
        .await
        .map_err(io_error)?;
    out.write_all(&patch).await.map_err(io_error)?;
    out.seek(SeekFrom::Start(end)).await.map_err(io_error)?;
    Ok((crc.sum(), size, data_at, header_at))
}

struct Written {
    path: String,
    crc: u32,
    size: u64,
    offset: u64,
    header_at: u64,
}

async fn write_directory(
    out: &mut tokio::fs::File,
    files: &[Written],
    stamp: (u16, u16),
) -> Result<(), Error> {
    let start = out.stream_position().await.map_err(io_error)?;
    if start >= u64::from(u32::MAX) {
        return Err(Error::invalid("file", codes::TOO_LARGE));
    }
    let mut dir = Vec::new();
    for file in files {
        dir.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        dir.extend_from_slice(&20_u16.to_le_bytes());
        dir.extend_from_slice(&20_u16.to_le_bytes());
        dir.extend_from_slice(&0x0800_u16.to_le_bytes());
        dir.extend_from_slice(&0_u16.to_le_bytes());
        dir.extend_from_slice(&stamp.1.to_le_bytes());
        dir.extend_from_slice(&stamp.0.to_le_bytes());
        dir.extend_from_slice(&file.crc.to_le_bytes());
        dir.extend_from_slice(&(file.size as u32).to_le_bytes());
        dir.extend_from_slice(&(file.size as u32).to_le_bytes());
        dir.extend_from_slice(&(file.path.len() as u16).to_le_bytes());
        dir.extend_from_slice(&[0; 8]);
        dir.extend_from_slice(&0_u32.to_le_bytes());
        dir.extend_from_slice(&(file.header_at as u32).to_le_bytes());
        dir.extend_from_slice(file.path.as_bytes());
    }
    let mut end = Vec::new();
    end.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    end.extend_from_slice(&[0; 4]);
    end.extend_from_slice(&(files.len() as u16).to_le_bytes());
    end.extend_from_slice(&(files.len() as u16).to_le_bytes());
    end.extend_from_slice(&(dir.len() as u32).to_le_bytes());
    end.extend_from_slice(&(start as u32).to_le_bytes());
    end.extend_from_slice(&0_u16.to_le_bytes());
    out.write_all(&dir).await.map_err(io_error)?;
    out.write_all(&end).await.map_err(io_error)?;
    out.flush().await.map_err(io_error)?;
    out.sync_all().await.map_err(io_error)
}

/// `PATCH .../{run}/artifacts?artifactName=..`: the toolkit has uploaded every file; join them.
///
/// Errors: `Forbidden`, `NotFound`, `Invalid` (a gap in a file, a file that is not gzip, too large).
pub async fn confirm(ctx: &Ctx, auth: &ResultsAuth, run: i64, name: &str) -> Result<(), Error> {
    check_run(auth, run)?;
    let row = store::get_by_name(ctx.store().reader(), auth.run, name)
        .await?
        .filter(|r| r.task_id == auth.task)
        .ok_or(Error::NotFound)?;
    if row.status == "available" {
        return Ok(());
    }
    let chunks = store::chunks(ctx.store().reader(), row.id).await?;
    let files = group(&chunks)?;
    if files.is_empty() {
        return Err(Error::invalid("name", codes::REQUIRED));
    }
    if files.len() > FILES_MAX {
        return Err(Error::invalid("file", codes::TOO_LARGE));
    }
    let staging = attachments::blob_staging_path(ctx).await?;
    let built = build_zip(ctx, &staging, &files).await;
    let (written, key, total) = match built {
        Ok(done) => done,
        Err(error) => {
            let _ = tokio::fs::remove_file(&staging).await;
            return Err(error);
        }
    };
    let manifest: Vec<Entry> = written
        .into_iter()
        .map(|w| Entry {
            path: w.path,
            offset: w.offset,
            size: w.size,
        })
        .collect();
    let manifest = serde_json::to_string(&manifest).map_err(|_| Error::Internal)?;
    let _gate = attachments::blob_gate(ctx).await;
    attachments::blob_put(ctx, &key, &staging).await?;
    let mut tx = ctx.store().write().await?;
    let paths = store::delete_chunks(&mut tx, row.id).await?;
    store::finish(&mut tx, row.id, &key, total as i64, ctx.now()).await?;
    store::set_block_list(&mut tx, row.id, &manifest, ctx.now()).await?;
    tx.commit().await?;
    remove_files(paths).await;
    Ok(())
}

async fn build_zip(
    ctx: &Ctx,
    staging: &std::path::Path,
    files: &[(String, bool, Vec<store::ChunkRow>)],
) -> Result<(Vec<Written>, String, u64), Error> {
    let mut out = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(staging)
        .await
        .map_err(io_error)?;
    let stamp = dos_time(ctx);
    let mut budget = u64::from(settings::load(ctx).await?.artifact_max_mb) * 1024 * 1024;
    let mut written = Vec::new();
    for (path, gzip, chunks) in files {
        let (crc, size, offset, header_at) =
            write_entry(&mut out, path, *gzip, chunks, stamp, &mut budget).await?;
        written.push(Written {
            path: path.clone(),
            crc,
            size,
            offset,
            header_at,
        });
    }
    write_directory(&mut out, &written, stamp).await?;
    let total = out.stream_position().await.map_err(io_error)?;
    // The object key is the hash of the whole file.
    out.seek(SeekFrom::Start(0)).await.map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let n = out.read(&mut buffer).await.map_err(io_error)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    let key: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((written, key, total))
}

/// `GET .../{run}/artifacts`: the finished artifacts of the run.
pub async fn list(ctx: &Ctx, auth: &ResultsAuth, run: i64) -> Result<Value, Error> {
    check_run(auth, run)?;
    let rows = store::list_for_run(ctx.store().reader(), auth.run, true, 1000).await?;
    let value: Vec<Value> = rows
        .iter()
        .map(|r| json!({"name": r.name, "fileContainerResourceUrl": container_url(ctx, run, r.id)}))
        .collect();
    Ok(json!({"count": value.len(), "value": value}))
}

async fn available(ctx: &Ctx, auth: &ResultsAuth, run: i64, id: i64) -> Result<store::ArtifactRow, Error> {
    check_run(auth, run)?;
    store::get(ctx.store().reader(), id)
        .await?
        .filter(|r| r.run_id == auth.run && r.status == "available")
        .ok_or(Error::NotFound)
}

fn manifest(row: &store::ArtifactRow) -> Vec<Entry> {
    row.block_list
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default()
}

/// `GET <container>`: the files of one artifact.
pub async fn items(ctx: &Ctx, auth: &ResultsAuth, run: i64, id: i64) -> Result<Value, Error> {
    let row = available(ctx, auth, run, id).await?;
    let value: Vec<Value> = manifest(&row)
        .into_iter()
        .map(|e| {
            let path = format!("{}/{}", row.name, e.path);
            json!({
                "containerId": id,
                "scopeIdentifier": "00000000-0000-0000-0000-000000000000",
                "path": path,
                "itemType": "file",
                "status": "created",
                "fileLength": e.size,
                "fileId": id,
                "contentLocation": format!("{}/download?itemPath={}", container_url(ctx, run, id), encode(&path)),
            })
        })
        .collect();
    Ok(json!({"count": value.len(), "value": value}))
}

/// `GET <container>/download?itemPath=..`: the content of one file.
///
/// Errors: `Forbidden`, `NotFound`.
pub async fn download(
    ctx: &Ctx,
    auth: &ResultsAuth,
    run: i64,
    id: i64,
    item_path: &str,
) -> Result<ArtifactContent, Error> {
    let row = available(ctx, auth, run, id).await?;
    let path = relative_path(&row.name, item_path).map_err(|_| Error::NotFound)?;
    let entry = manifest(&row)
        .into_iter()
        .find(|e| e.path == path)
        .ok_or(Error::NotFound)?;
    let key = row.blob_sha256.ok_or(Error::Internal)?;
    let mut reader = attachments::blob_open(ctx, &key).await?;
    let skipped = tokio::io::copy(&mut (&mut reader).take(entry.offset), &mut tokio::io::sink())
        .await
        .map_err(io_error)?;
    if skipped != entry.offset {
        return Err(Error::Internal);
    }
    Ok(ArtifactContent::new(
        entry.size,
        Box::new(reader.take(entry.size)),
    ))
}
