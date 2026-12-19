//! What the jobs of a run call besides the runner protocol (E22.8, E22.9): the artifact service of the
//! toolkit's `upload-artifact` and `download-artifact` (version 4: Twirp with JSON bodies and signed URLs)
//! and the cache service of `actions/cache` (`_apis/artifactcache`). The rules are in
//! `cove_core::actions::results` and `::cache`; this module carries the bytes.
//!
//! The routes exist below `/twirp/...` and `/_apis/artifactcache/...` and again below
//! `/api/actions_pipeline` (where `ACTIONS_RUNTIME_URL` points): a runner is configured with either.
//! The calls carry `Authorization: Bearer <runtime token>`; the signed URLs of blob transfers carry their
//! own signature.

use std::pin::Pin;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use cove_core::actions::cache::{self, CACHE_PATH};
use cove_core::actions::results::{self, ARTIFACT_SERVICE, CALL_BODY_MAX, ResultsAuth, SignedQuery};
use cove_core::{Ctx, Error};
use futures_core::Stream;
use serde::Deserialize;

/// The prefix `ACTIONS_RUNTIME_URL` points to.
pub const PIPELINE_PREFIX: &str = "/api/actions_pipeline";

/// The routes of the artifact and cache services, to be merged into the application's router.
pub fn router(ctx: Ctx) -> Router {
    let mut router = Router::new();
    for prefix in ["", PIPELINE_PREFIX] {
        let calls = Router::new()
            .route(
                &format!("{prefix}{ARTIFACT_SERVICE}/{{method}}"),
                post(artifact_call),
            )
            .route(&format!("{prefix}{CACHE_PATH}/cache"), get(cache_find))
            .route(&format!("{prefix}{CACHE_PATH}/caches"), post(cache_reserve))
            .route(&format!("{prefix}{CACHE_PATH}/caches/{{id}}"), post(cache_commit))
            .route(&format!("{prefix}{CACHE_PATH}/clean"), post(cache_clean))
            .layer(DefaultBodyLimit::max(CALL_BODY_MAX));
        let blobs = Router::new()
            .route(
                &format!("{prefix}{ARTIFACT_SERVICE}/UploadArtifact"),
                put(artifact_upload),
            )
            .route(
                &format!("{prefix}{ARTIFACT_SERVICE}/DownloadArtifact"),
                get(artifact_download),
            )
            .route(
                &format!("{prefix}{CACHE_PATH}/caches/{{id}}"),
                patch(cache_upload),
            )
            .route(
                &format!("{prefix}{CACHE_PATH}/artifacts/{{id}}"),
                get(cache_download),
            )
            .layer(DefaultBodyLimit::disable());
        router = router.merge(calls).merge(blobs);
    }
    router
        .with_state(ctx.clone())
        .merge(crate::artifacts_v3::router(ctx))
}

pub(crate) fn failure(error: &Error) -> Response {
    let (status, code) = match error {
        Error::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        Error::Forbidden => (StatusCode::FORBIDDEN, "permission_denied"),
        Error::Unauthenticated => (StatusCode::UNAUTHORIZED, "unauthenticated"),
        Error::Conflict { .. } => (StatusCode::CONFLICT, "already_exists"),
        Error::Invalid { .. } => (StatusCode::BAD_REQUEST, "invalid_argument"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        format!("{{\"code\":\"{code}\",\"msg\":\"{code}\",\"error\":\"{code}\"}}"),
    )
        .into_response()
}

fn json(bytes: Vec<u8>) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        bytes,
    )
        .into_response()
}

pub(crate) async fn authenticate(ctx: &Ctx, headers: &HeaderMap) -> Result<ResultsAuth, Error> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(Error::Unauthenticated)?;
    results::authenticate(ctx, bearer.trim()).await
}

async fn artifact_call(
    State(ctx): State<Ctx>,
    Path(method): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    match results::artifact_call(&ctx, &auth, &method, &body).await {
        Ok(bytes) => json(bytes),
        Err(error) => failure(&error),
    }
}

#[derive(Deserialize)]
struct SignedParams {
    sig: Option<String>,
    expires: Option<String>,
    #[serde(rename = "artifactName")]
    artifact_name: Option<String>,
    #[serde(rename = "taskID")]
    task_id: Option<String>,
    comp: Option<String>,
    blockid: Option<String>,
}

impl SignedParams {
    fn signed(&self) -> Result<SignedQuery, Error> {
        Ok(SignedQuery {
            sig: self.sig.clone().ok_or(Error::Unauthenticated)?,
            expires: self.expires.clone().ok_or(Error::Unauthenticated)?,
            artifact_name: self.artifact_name.clone().ok_or(Error::Unauthenticated)?,
            task_id: self.task_id.clone().ok_or(Error::Unauthenticated)?,
        })
    }
}

/// The next chunk of a request body, or `None` at its end.
async fn next_chunk(
    stream: &mut Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>>,
) -> Option<Result<Bytes, axum::Error>> {
    std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

async fn artifact_upload(State(ctx): State<Ctx>, Query(params): Query<SignedParams>, body: Body) -> Response {
    let signed = match params.signed() {
        Ok(query) => match results::verify_signed(&ctx, "UploadArtifact", &query).await {
            Ok(signed) => signed,
            Err(error) => return failure(&error),
        },
        Err(error) => return failure(&error),
    };
    let comp = params.comp.as_deref().unwrap_or("").to_ascii_lowercase();
    let mut stream: Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>> =
        Box::pin(body.into_data_stream());
    if comp == "blocklist" {
        let mut xml = Vec::new();
        while let Some(chunk) = next_chunk(&mut stream).await {
            let Ok(chunk) = chunk else {
                return failure(&Error::Internal);
            };
            xml.extend_from_slice(&chunk);
            if xml.len() > CALL_BODY_MAX {
                return failure(&Error::invalid("body", "too_large"));
            }
        }
        return match results::put_block_list(&ctx, &signed, &xml).await {
            Ok(()) => (
                StatusCode::CREATED,
                [(header::CONTENT_TYPE, "application/json")],
                "\"created\"",
            )
                .into_response(),
            Err(error) => failure(&error),
        };
    }
    let mut writer = match results::begin_chunk(&ctx).await {
        Ok(writer) => writer,
        Err(error) => return failure(&error),
    };
    while let Some(chunk) = next_chunk(&mut stream).await {
        let Ok(chunk) = chunk else {
            writer.abort().await;
            return failure(&Error::Internal);
        };
        if let Err(error) = writer.write(&chunk).await {
            return failure(&error);
        }
    }
    let comp = if comp == "block" || comp == "appendblock" {
        "block"
    } else {
        ""
    };
    match results::put_chunk(&ctx, &signed, comp, params.blockid.as_deref(), writer).await {
        Ok(()) => (
            StatusCode::CREATED,
            [(header::CONTENT_TYPE, "application/json")],
            "\"appended\"",
        )
            .into_response(),
        Err(error) => failure(&error),
    }
}

async fn artifact_download(State(ctx): State<Ctx>, Query(params): Query<SignedParams>) -> Response {
    let signed = match params.signed() {
        Ok(query) => match results::verify_signed(&ctx, "DownloadArtifact", &query).await {
            Ok(signed) => signed,
            Err(error) => return failure(&error),
        },
        Err(error) => return failure(&error),
    };
    match results::open_download(&ctx, &signed).await {
        Ok(content) => stream_content(content, "application/zip"),
        Err(error) => failure(&error),
    }
}

pub(crate) fn stream_content(content: results::ArtifactContent, content_type: &'static str) -> Response {
    let length = content.size;
    let mut response = Response::new(Body::from_stream(content.into_stream()));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    response
}

// ---- the cache ----

#[derive(Deserialize)]
struct FindParams {
    keys: Option<String>,
    version: Option<String>,
}

async fn cache_find(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    Query(params): Query<FindParams>,
) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    match cache::find_json(
        &ctx,
        &auth,
        params.keys.as_deref().unwrap_or(""),
        params.version.as_deref().unwrap_or(""),
    )
    .await
    {
        Ok(Some(bytes)) => json(bytes),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failure(&error),
    }
}

async fn cache_reserve(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    match cache::reserve_json(&ctx, &auth, &body).await {
        Ok(bytes) => json(bytes),
        Err(error) => failure(&error),
    }
}

/// `Content-Range: bytes 0-1048575/*` → the first byte.
fn range_start(headers: &HeaderMap) -> Option<u64> {
    let text = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    let range = text.strip_prefix("bytes ")?;
    range.split(['-', '/']).next()?.trim().parse().ok()
}

async fn cache_upload(
    State(ctx): State<Ctx>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    let Some(start) = range_start(&headers) else {
        return failure(&Error::invalid("content_range", "invalid"));
    };
    let mut writer = match cache::begin_write(&ctx, &auth, id, start).await {
        Ok(writer) => writer,
        Err(error) => return failure(&error),
    };
    let mut stream: Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>> =
        Box::pin(body.into_data_stream());
    while let Some(chunk) = next_chunk(&mut stream).await {
        let Ok(chunk) = chunk else {
            return failure(&Error::Internal);
        };
        if let Err(error) = writer.write(&chunk).await {
            return failure(&error);
        }
    }
    match writer.finish().await {
        Ok(()) => json(b"{}".to_vec()),
        Err(error) => failure(&error),
    }
}

async fn cache_commit(
    State(ctx): State<Ctx>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    match cache::commit_json(&ctx, &auth, id, &body).await {
        Ok(bytes) => json(bytes),
        Err(error) => failure(&error),
    }
}

async fn cache_clean(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    match authenticate(&ctx, &headers).await {
        Ok(_) => json(b"{}".to_vec()),
        Err(error) => failure(&error),
    }
}

#[derive(Deserialize)]
struct ArchiveParams {
    repository: i64,
    expires: i64,
    sig: String,
}

async fn cache_download(
    State(ctx): State<Ctx>,
    Path(id): Path<i64>,
    Query(params): Query<ArchiveParams>,
) -> Response {
    match cache::open_archive(&ctx, params.repository, id, params.expires, &params.sig).await {
        Ok(content) => stream_content(content, "application/octet-stream"),
        Err(error) => failure(&error),
    }
}
