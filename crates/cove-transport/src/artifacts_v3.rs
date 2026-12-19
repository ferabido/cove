//! The older artifact protocol of the toolkit (`upload-artifact@v1..v3`, `download-artifact@v1..v3`) below
//! `/api/actions_pipeline/_apis/pipelines/workflows/{run}/artifacts`. The rules are in
//! `cove_core::actions::results_v3`; this module reads headers and carries the bytes.

use std::pin::Pin;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use cove_core::actions::results::{self, CALL_BODY_MAX};
use cove_core::actions::results_v3::{self as v3, FileTarget, PIPELINE_BASE};
use cove_core::{Ctx, Error};
use futures_core::Stream;
use serde::Deserialize;

use crate::results::{authenticate, failure, stream_content};

/// The routes of the older artifact protocol.
pub fn router(ctx: Ctx) -> Router {
    let calls = Router::new()
        .route(
            &format!("{PIPELINE_BASE}/{{run}}/artifacts"),
            get(list).post(create).patch(confirm),
        )
        .route(&format!("{PIPELINE_BASE}/{{run}}/artifacts/{{id}}"), get(items))
        .route(
            &format!("{PIPELINE_BASE}/{{run}}/artifacts/{{id}}/download"),
            get(download),
        )
        .layer(DefaultBodyLimit::max(CALL_BODY_MAX));
    let upload = Router::new()
        .route(
            &format!("{PIPELINE_BASE}/{{run}}/artifacts/{{id}}/upload"),
            put(upload),
        )
        .layer(DefaultBodyLimit::disable());
    calls.merge(upload).with_state(ctx)
}

fn json(value: serde_json::Value) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn answer(result: Result<serde_json::Value, Error>) -> Response {
    match result {
        Ok(value) => json(value),
        Err(error) => failure(&error),
    }
}

async fn create(State(ctx): State<Ctx>, Path(run): Path<i64>, headers: HeaderMap, body: Bytes) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    answer(v3::create(&ctx, &auth, run, &body).await)
}

#[derive(Deserialize)]
struct NameParams {
    #[serde(rename = "artifactName")]
    artifact_name: Option<String>,
}

async fn confirm(
    State(ctx): State<Ctx>,
    Path(run): Path<i64>,
    Query(params): Query<NameParams>,
    headers: HeaderMap,
) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    let Some(name) = params.artifact_name else {
        return failure(&Error::invalid("artifact_name", "required"));
    };
    answer(
        v3::confirm(&ctx, &auth, run, &name)
            .await
            .map(|()| serde_json::json!({"message": "success"})),
    )
}

async fn list(State(ctx): State<Ctx>, Path(run): Path<i64>, headers: HeaderMap) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    answer(v3::list(&ctx, &auth, run).await)
}

async fn items(State(ctx): State<Ctx>, Path((run, id)): Path<(i64, i64)>, headers: HeaderMap) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    answer(v3::items(&ctx, &auth, run, id).await)
}

#[derive(Deserialize)]
struct ItemParams {
    #[serde(rename = "itemPath")]
    item_path: Option<String>,
}

async fn download(
    State(ctx): State<Ctx>,
    Path((run, id)): Path<(i64, i64)>,
    Query(params): Query<ItemParams>,
    headers: HeaderMap,
) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    let Some(path) = params.item_path else {
        return failure(&Error::invalid("item_path", "required"));
    };
    match v3::download(&ctx, &auth, run, id, &path).await {
        Ok(content) => stream_content(content, "application/octet-stream"),
        Err(error) => failure(&error),
    }
}

/// `Content-Range: bytes 0-1023/2048` → the first byte.
fn range_start(headers: &HeaderMap) -> u64 {
    headers
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|t| t.strip_prefix("bytes "))
        .and_then(|r| r.split(['-', '/']).next())
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

async fn upload(
    State(ctx): State<Ctx>,
    Path((run, id)): Path<(i64, i64)>,
    Query(params): Query<ItemParams>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let auth = match authenticate(&ctx, &headers).await {
        Ok(auth) => auth,
        Err(error) => return failure(&error),
    };
    let Some(item_path) = params.item_path else {
        return failure(&Error::invalid("item_path", "required"));
    };
    let gzip = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
    let mut writer = match results::begin_chunk(&ctx).await {
        Ok(writer) => writer,
        Err(error) => return failure(&error),
    };
    let mut stream: Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>> =
        Box::pin(body.into_data_stream());
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        let Ok(chunk) = chunk else {
            writer.abort().await;
            return failure(&Error::Internal);
        };
        if let Err(error) = writer.write(&chunk).await {
            return failure(&error);
        }
    }
    let target = FileTarget {
        run,
        id,
        item_path: &item_path,
        gzip,
        start: range_start(&headers),
    };
    answer(
        v3::put_file(&ctx, &auth, target, writer)
            .await
            .map(|()| serde_json::json!({"message": "success"})),
    )
}
