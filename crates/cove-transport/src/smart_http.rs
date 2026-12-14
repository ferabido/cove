//! Smart HTTP for git (E06.2: fetch). `GET /{owner}/{repo}.git/info/refs?service=git-upload-pack` and
//! `POST /{owner}/{repo}.git/git-upload-pack`; the path without `.git` works too (as in Gitea).
//!
//! This module translates HTTP into [`cove_core::git_http`] and back: headers, status codes, content
//! types, the request body as a stream (gzip is decoded by the serving lane) and the response body as a
//! stream with back-pressure. It decides nothing about access: [`auth::authorize`] (E06.4) does, and its
//! refusals (401 with a challenge, 404, 403, 429, 503) are returned as they are.

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_core::Ctx;
use cove_core::git_auth::GitNeed;
use cove_core::git_http::{self, UploadRequest, body_from_stream};
use cove_core::repos::RepoRef;
use std::net::SocketAddr;

use crate::auth;
use serde::Deserialize;

const ADVERTISEMENT_TYPE: &str = "application/x-git-upload-pack-advertisement";
const RESULT_TYPE: &str = "application/x-git-upload-pack-result";
const REQUEST_TYPE: &str = "application/x-git-upload-pack-request";

/// The routes of smart HTTP, to be merged into the application's router.
pub fn router(ctx: Ctx) -> Router {
    Router::new()
        .route("/{owner}/{repo}/info/refs", get(info_refs))
        .route(
            "/{owner}/{repo}/git-upload-pack",
            axum::routing::post(upload_pack),
        )
        .with_state(ctx)
}

#[derive(Deserialize)]
struct InfoRefsQuery {
    service: Option<String>,
}

/// The repository name of the path: without the optional `.git`.
fn repo_name(segment: &str) -> &str {
    segment.strip_suffix(".git").unwrap_or(segment)
}

fn git_protocol(headers: &HeaderMap) -> Option<String> {
    headers
        .get("git-protocol")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

async fn info_refs(
    State(ctx): State<Ctx>,
    Path((owner, repo)): Path<(String, String)>,
    Query(query): Query<InfoRefsQuery>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    match query.service.as_deref() {
        Some("git-upload-pack") => {}
        // The dumb protocol is not served, and a push is E06.3.
        _ => return plain(StatusCode::FORBIDDEN, "smart HTTP only\n"),
    }
    let access = match auth::authorize(
        &ctx,
        &headers,
        Some(peer.ip()),
        RepoRef::name(owner, repo_name(&repo)),
        GitNeed::Fetch,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    let request = UploadRequest::advertise(git_protocol(&headers));
    match git_http::upload_pack(&ctx, &access, request).await {
        Ok(response) => stream_response(ADVERTISEMENT_TYPE, response),
        Err(e) => auth::error_response(&ctx, &e),
    }
}

async fn upload_pack(
    State(ctx): State<Ctx>,
    Path((owner, repo)): Path<(String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or("").trim());
    if content_type != Some(REQUEST_TYPE) {
        return plain(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported content type\n");
    }
    let gzip = match headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "identity") => false,
        Some("gzip" | "x-gzip") => true,
        Some(_) => {
            return plain(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported content encoding\n",
            );
        }
    };
    let access = match auth::authorize(
        &ctx,
        &headers,
        Some(peer.ip()),
        RepoRef::name(owner, repo_name(&repo)),
        GitNeed::Fetch,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    let request = UploadRequest::rpc(
        git_protocol(&headers),
        gzip,
        body_from_stream(body.into_data_stream()),
    );
    match git_http::upload_pack(&ctx, &access, request).await {
        Ok(response) => stream_response(RESULT_TYPE, response),
        Err(e) => auth::error_response(&ctx, &e),
    }
}

/// The answer: the content type, no caching, the body streamed from the serving lane. Dropping the body
/// (the client disconnected) cancels the pack generation.
fn stream_response(content_type: &'static str, response: git_http::UploadResponse) -> Response {
    let mut response = Response::new(Body::from_stream(response.into_stream()));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    no_cache(headers);
    response
}

fn no_cache(headers: &mut HeaderMap) {
    headers.insert(
        header::EXPIRES,
        HeaderValue::from_static("Fri, 01 Jan 1980 00:00:00 GMT"),
    );
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, max-age=0, must-revalidate"),
    );
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    let mut response = (status, text).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    no_cache(response.headers_mut());
    response
}
