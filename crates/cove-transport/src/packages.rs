//! HTTP of the package registry (E23.2, E23.3): the generic packages of Gitea
//! (`/api/packages/{owner}/generic/{package}/{version}/{filename}`: PUT uploads, GET downloads, DELETE
//! removes) and the container registry of the OCI distribution specification (`/v2/...`).
//!
//! This module translates HTTP into [`cove_core::packages`] and back; it decides nothing. Credentials are
//! read as for git over HTTP (Basic with a password or access token, Bearer); the registry also accepts
//! the short-lived bearer tokens of `GET /v2/token`.
//!
//! # Container registry endpoints
//!
//! | Request | Meaning |
//! |---|---|
//! | `GET /v2/` | version check; `401` with a `Bearer` challenge when no credentials or token were sent |
//! | `GET /v2/token` | credentials (or none) to a bearer token |
//! | `GET /v2/_catalog` | the images the caller may see |
//! | `GET /v2/{name}/tags/list` | tags, `n` and `last` page them (`Link` header) |
//! | `HEAD/GET/DELETE /v2/{name}/manifests/{reference}`, `PUT` | manifests by tag or digest |
//! | `HEAD/GET/DELETE /v2/{name}/blobs/{digest}` | blobs |
//! | `POST /v2/{name}/blobs/uploads/` | start (also monolithic with `digest`, and mounts) |
//! | `GET/PATCH/PUT/DELETE /v2/{name}/blobs/uploads/{uuid}` | an upload session |
//! | `GET /v2/{name}/referrers/{digest}` | manifests whose `subject` is the digest |
//!
//! Errors have the body `{"errors":[{"code","message","detail"}]}`; every `/v2` response carries
//! `Docker-Distribution-API-Version: registry/2.0`.

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use cove_core::git_auth::GitCredentials;
use cove_core::packages::container::{self, ContainerError, ImageRef, Started};
use cove_core::packages::generic::{self, GenericFile};
use cove_core::packages::{self};
use cove_core::{Actor, Ctx, Error, codes};
use futures_core::Stream;
use serde::Deserialize;

use crate::auth;

/// The routes of the package registry, to be merged into the application's router.
pub fn router(ctx: Ctx) -> Router {
    Router::new()
        .route(
            "/api/packages/{owner}/generic/{package}/{version}/{filename}",
            get(generic_download).put(generic_upload).delete(generic_delete),
        )
        .route("/v2", any(version_check))
        .route("/v2/", any(version_check))
        .route("/v2/token", get(token))
        .route("/v2/_catalog", get(catalog))
        .route("/v2/{*rest}", any(registry))
        .with_state(ctx.clone())
        .merge(crate::formats::router(ctx))
}

fn client(peer: SocketAddr) -> Option<IpAddr> {
    Some(peer.ip())
}

/// The next chunk of a body.
async fn next_chunk(
    body: &mut Pin<Box<dyn Stream<Item = Result<bytes::Bytes, axum::Error>> + Send>>,
) -> Option<Result<bytes::Bytes, axum::Error>> {
    std::future::poll_fn(|cx| body.as_mut().poll_next(cx)).await
}

fn body_stream(body: Body) -> Pin<Box<dyn Stream<Item = Result<bytes::Bytes, axum::Error>> + Send>> {
    Box::pin(body.into_data_stream())
}

fn challenge_basic(ctx: &Ctx) -> Response {
    auth::challenge(&ctx.instance_name())
}

// ---------------------------------------------------------------------------------------------------
// Generic packages

fn generic_error(ctx: &Ctx, error: &Error) -> Response {
    match error {
        Error::Unauthenticated => challenge_basic(ctx),
        Error::Conflict { code } if *code == codes::QUOTA_EXCEEDED => {
            (StatusCode::PAYLOAD_TOO_LARGE, "package storage quota exceeded\n").into_response()
        }
        Error::Conflict { .. } => (StatusCode::CONFLICT, "the file exists already\n").into_response(),
        Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::TOO_LARGE) => {
            (StatusCode::PAYLOAD_TOO_LARGE, "file too large\n").into_response()
        }
        Error::Invalid { .. } => (StatusCode::BAD_REQUEST, "invalid name\n").into_response(),
        Error::NotFound => (StatusCode::NOT_FOUND, "not found\n").into_response(),
        Error::Forbidden => (StatusCode::FORBIDDEN, "forbidden\n").into_response(),
        other => auth::error_response(ctx, other),
    }
}

async fn actor_of(ctx: &Ctx, headers: &HeaderMap, peer: SocketAddr) -> Result<Actor, Error> {
    packages::authenticate_registry(ctx, &auth::credentials(headers), client(peer)).await
}

async fn generic_upload(
    State(ctx): State<Ctx>,
    Path((owner, package, version, filename)): Path<(String, String, String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let actor = match actor_of(&ctx, &headers, peer).await {
        Ok(actor) => actor,
        Err(error) => return generic_error(&ctx, &error),
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let target = GenericFile::new(owner, package, version, filename);
    let mut upload = match generic::begin_upload(&ctx, &actor, target, content_type).await {
        Ok(upload) => upload,
        Err(error) => return generic_error(&ctx, &error),
    };
    let mut stream = body_stream(body);
    while let Some(chunk) = next_chunk(&mut stream).await {
        let Ok(chunk) = chunk else {
            upload.abort().await;
            return (StatusCode::BAD_REQUEST, "the upload was interrupted\n").into_response();
        };
        if let Err(error) = upload.write(&chunk).await {
            return generic_error(&ctx, &error);
        }
    }
    match upload.finish().await {
        Ok(_) => StatusCode::CREATED.into_response(),
        Err(error) => generic_error(&ctx, &error),
    }
}

/// The response for a stored file: its media type and size, as an attachment.
pub(crate) fn file_response(download: cove_core::packages::FileDownload) -> Response {
    let file = download.file.clone();
    let mut response = Response::new(Body::from_stream(download.into_stream()));
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&file.content_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(file.size));
    let name: String = file
        .name
        .chars()
        .filter(|c| c.is_ascii() && !c.is_control() && *c != '"' && *c != '\\')
        .collect();
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        h.insert(header::CONTENT_DISPOSITION, value);
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn generic_download(
    State(ctx): State<Ctx>,
    Path((owner, package, version, filename)): Path<(String, String, String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let actor = match actor_of(&ctx, &headers, peer).await {
        Ok(actor) => actor,
        Err(error) => return generic_error(&ctx, &error),
    };
    let target = GenericFile::new(owner, package, version, filename);
    match generic::download(&ctx, &actor, target).await {
        Ok(download) => file_response(download),
        Err(error) => generic_error(&ctx, &error),
    }
}

async fn generic_delete(
    State(ctx): State<Ctx>,
    Path((owner, package, version, filename)): Path<(String, String, String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let actor = match actor_of(&ctx, &headers, peer).await {
        Ok(actor) => actor,
        Err(error) => return generic_error(&ctx, &error),
    };
    match generic::delete_file(&ctx, &actor, GenericFile::new(owner, package, version, filename)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => generic_error(&ctx, &error),
    }
}

// ---------------------------------------------------------------------------------------------------
// Container registry

const API_VERSION: &str = "registry/2.0";

fn finish(mut response: Response) -> Response {
    response.headers_mut().insert(
        "docker-distribution-api-version",
        HeaderValue::from_static(API_VERSION),
    );
    response
}

fn bearer_challenge(ctx: &Ctx, scope: Option<&str>) -> Response {
    let base = ctx.base_url();
    let base = base.trim_end_matches('/');
    let mut value = format!("Bearer realm=\"{base}/v2/token\",service=\"container_registry\"");
    if let Some(scope) = scope {
        value.push_str(&format!(",scope=\"{scope}\""));
    }
    let mut response = error_body(
        StatusCode::UNAUTHORIZED,
        "UNAUTHORIZED",
        "authentication required",
        serde_json::Value::Null,
    );
    if let Ok(value) = HeaderValue::from_str(&value) {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

fn error_body(status: StatusCode, code: &str, message: &str, detail: serde_json::Value) -> Response {
    let body = serde_json::json!({"errors": [{"code": code, "message": message, "detail": detail}]});
    json(status, &body)
}

fn json(status: StatusCode, body: &serde_json::Value) -> Response {
    let mut response = (status, body.to_string()).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// The response for a refusal. Anonymous callers that are refused are asked to authenticate (as the
/// reference registry does), so `docker` offers its credentials.
fn container_error(ctx: &Ctx, actor: &Actor, image: Option<&ImageRef>, error: ContainerError) -> Response {
    let scope = image.map(|i| format!("repository:{}:pull,push", i.full_name()));
    let anonymous = matches!(actor, Actor::Anonymous);
    match error {
        ContainerError::Core(Error::Unauthenticated) => bearer_challenge(ctx, scope.as_deref()),
        ContainerError::NameUnknown | ContainerError::Denied if anonymous => {
            bearer_challenge(ctx, scope.as_deref())
        }
        ContainerError::Core(Error::RateLimited { retry_after }) => {
            let mut response = error_body(
                StatusCode::TOO_MANY_REQUESTS,
                "TOOMANYREQUESTS",
                "too many failed attempts",
                serde_json::Value::Null,
            );
            if let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        ContainerError::Core(Error::NotFound) | ContainerError::NameUnknown => error_body(
            StatusCode::NOT_FOUND,
            "NAME_UNKNOWN",
            "repository name not known",
            serde_json::Value::Null,
        ),
        ContainerError::Core(Error::Conflict { code }) if code == codes::QUOTA_EXCEEDED => error_body(
            StatusCode::FORBIDDEN,
            "DENIED",
            "the package storage quota of the owner is used up",
            serde_json::Value::Null,
        ),
        ContainerError::Core(Error::Forbidden) | ContainerError::Denied => error_body(
            StatusCode::FORBIDDEN,
            "DENIED",
            "requested access to the resource is denied",
            serde_json::Value::Null,
        ),
        ContainerError::NameInvalid => error_body(
            StatusCode::BAD_REQUEST,
            "NAME_INVALID",
            "invalid repository name",
            serde_json::Value::Null,
        ),
        ContainerError::BlobUnknown => error_body(
            StatusCode::NOT_FOUND,
            "BLOB_UNKNOWN",
            "blob unknown to registry",
            serde_json::Value::Null,
        ),
        ContainerError::UploadUnknown => error_body(
            StatusCode::NOT_FOUND,
            "BLOB_UPLOAD_UNKNOWN",
            "blob upload unknown to registry",
            serde_json::Value::Null,
        ),
        ContainerError::DigestInvalid => error_body(
            StatusCode::BAD_REQUEST,
            "DIGEST_INVALID",
            "provided digest did not match uploaded content",
            serde_json::Value::Null,
        ),
        ContainerError::ManifestBlobUnknown => error_body(
            StatusCode::NOT_FOUND,
            "MANIFEST_BLOB_UNKNOWN",
            "blob unknown to registry",
            serde_json::Value::Null,
        ),
        ContainerError::ManifestInvalid => error_body(
            StatusCode::BAD_REQUEST,
            "MANIFEST_INVALID",
            "manifest invalid",
            serde_json::Value::Null,
        ),
        ContainerError::ManifestUnknown => error_body(
            StatusCode::NOT_FOUND,
            "MANIFEST_UNKNOWN",
            "manifest unknown",
            serde_json::Value::Null,
        ),
        ContainerError::SizeInvalid => error_body(
            StatusCode::PAYLOAD_TOO_LARGE,
            "SIZE_INVALID",
            "provided length did not match content length",
            serde_json::Value::Null,
        ),
        ContainerError::TagInvalid => error_body(
            StatusCode::BAD_REQUEST,
            "TAG_INVALID",
            "manifest tag did not match URI",
            serde_json::Value::Null,
        ),
        ContainerError::Unsupported => error_body(
            StatusCode::METHOD_NOT_ALLOWED,
            "UNSUPPORTED",
            "the operation is unsupported",
            serde_json::Value::Null,
        ),
        ContainerError::RangeInvalid { size } => {
            let mut response = error_body(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "BLOB_UPLOAD_INVALID",
                "the chunk does not continue the upload",
                serde_json::Value::Null,
            );
            if let Ok(value) = HeaderValue::from_str(&range_header(size)) {
                response.headers_mut().insert(header::RANGE, value);
            }
            response
        }
        ContainerError::Core(other) => {
            tracing::error!(error = %other, "a registry request failed");
            error_body(
                StatusCode::INTERNAL_SERVER_ERROR,
                "UNKNOWN",
                "internal error",
                serde_json::Value::Null,
            )
        }
        _ => error_body(
            StatusCode::INTERNAL_SERVER_ERROR,
            "UNKNOWN",
            "internal error",
            serde_json::Value::Null,
        ),
    }
}

fn range_header(size: u64) -> String {
    format!("0-{}", size.saturating_sub(1))
}

async fn registry_actor(ctx: &Ctx, headers: &HeaderMap, peer: SocketAddr) -> Result<Actor, Response> {
    match packages::authenticate_registry(ctx, &auth::credentials(headers), client(peer)).await {
        Ok(actor) => Ok(actor),
        Err(error) => Err(container_error(
            ctx,
            &Actor::Anonymous,
            None,
            ContainerError::Core(error),
        )),
    }
}

async fn version_check(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let creds = auth::credentials(&headers);
    if matches!(creds, GitCredentials::None) {
        return finish(bearer_challenge(&ctx, None));
    }
    match registry_actor(&ctx, &headers, peer).await {
        Ok(_) => finish(json(StatusCode::OK, &serde_json::json!({}))),
        Err(response) => finish(response),
    }
}

async fn token(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    match packages::issue_registry_token(&ctx, &auth::credentials(&headers), client(peer)).await {
        Ok(token) => {
            let body = serde_json::json!({
                "token": token.token,
                "access_token": token.token,
                "expires_in": token.expires_in,
            });
            let mut response = json(StatusCode::OK, &body);
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            finish(response)
        }
        Err(Error::Unauthenticated) => finish(challenge_basic(&ctx)),
        Err(error) => finish(container_error(
            &ctx,
            &Actor::Anonymous,
            None,
            ContainerError::Core(error),
        )),
    }
}

#[derive(Deserialize, Default)]
struct PageQuery {
    n: Option<u32>,
    last: Option<String>,
}

fn link_next(path: &str, n: Option<u32>, last: &str) -> Option<HeaderValue> {
    let mut query = format!("last={}", encode(last));
    if let Some(n) = n {
        query = format!("n={n}&{query}");
    }
    HeaderValue::from_str(&format!("<{path}?{query}>; rel=\"next\"")).ok()
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn catalog(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> Response {
    let actor = match registry_actor(&ctx, &headers, peer).await {
        Ok(actor) => actor,
        Err(response) => return finish(response),
    };
    match container::catalog(&ctx, &actor, query.n, query.last.as_deref()).await {
        Ok((names, more)) => {
            let mut response = json(StatusCode::OK, &serde_json::json!({"repositories": names}));
            if more
                && let Some(last) = names.last()
                && let Some(value) = link_next("/v2/_catalog", query.n, last)
            {
                response.headers_mut().insert(header::LINK, value);
            }
            finish(response)
        }
        Err(error) => finish(container_error(&ctx, &actor, None, error)),
    }
}

/// What a `/v2/{name}/...` path asks for.
#[derive(Debug, PartialEq, Eq)]
enum Route<'a> {
    StartUpload(String),
    Upload(String, &'a str),
    Blob(String, &'a str),
    Manifest(String, &'a str),
    Tags(String),
    Referrers(String, &'a str),
}

fn parse(rest: &str) -> Option<Route<'_>> {
    let trimmed = rest.trim_end_matches('/');
    let segments: Vec<&str> = trimmed.split('/').collect();
    let n = segments.len();
    let name = |count: usize| segments[..count].join("/");
    if n >= 4 && segments[n - 2] == "blobs" && segments[n - 1] == "uploads" {
        return Some(Route::StartUpload(name(n - 2)));
    }
    if n >= 5 && segments[n - 3] == "blobs" && segments[n - 2] == "uploads" {
        return Some(Route::Upload(name(n - 3), segments[n - 1]));
    }
    if n >= 4 && segments[n - 2] == "blobs" {
        return Some(Route::Blob(name(n - 2), segments[n - 1]));
    }
    if n >= 4 && segments[n - 2] == "manifests" {
        return Some(Route::Manifest(name(n - 2), segments[n - 1]));
    }
    if n >= 4 && segments[n - 2] == "tags" && segments[n - 1] == "list" {
        return Some(Route::Tags(name(n - 2)));
    }
    if n >= 4 && segments[n - 2] == "referrers" {
        return Some(Route::Referrers(name(n - 2), segments[n - 1]));
    }
    None
}

#[derive(Deserialize, Default)]
struct RegistryQuery {
    digest: Option<String>,
    mount: Option<String>,
    from: Option<String>,
    n: Option<u32>,
    last: Option<String>,
    #[serde(rename = "artifactType")]
    artifact_type: Option<String>,
}

async fn registry(
    State(ctx): State<Ctx>,
    Path(rest): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<RegistryQuery>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(route) = parse(&rest) else {
        return finish(error_body(
            StatusCode::NOT_FOUND,
            "NAME_UNKNOWN",
            "unknown endpoint",
            serde_json::Value::Null,
        ));
    };
    let actor = match registry_actor(&ctx, &headers, peer).await {
        Ok(actor) => actor,
        Err(response) => return finish(response),
    };
    let name = match &route {
        Route::StartUpload(n)
        | Route::Upload(n, _)
        | Route::Blob(n, _)
        | Route::Manifest(n, _)
        | Route::Tags(n)
        | Route::Referrers(n, _) => n.as_str(),
    };
    let image = match ImageRef::parse(name) {
        Ok(image) => image,
        Err(error) => return finish(container_error(&ctx, &actor, None, error)),
    };
    let result = dispatch(&ctx, &actor, &image, &route, &method, &headers, &query, body).await;
    finish(match result {
        Ok(response) => response,
        Err(error) => container_error(&ctx, &actor, Some(&image), error),
    })
}

fn with_header(mut response: Response, name: &'static str, value: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
    response
}

fn empty(status: StatusCode) -> Response {
    let mut response = status.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    response
}

fn session_response(image: &ImageRef, uuid: &str, size: u64) -> Response {
    let location = format!("/v2/{}/blobs/uploads/{uuid}", image.full_name());
    let response = with_header(empty(StatusCode::ACCEPTED), "location", &location);
    let response = with_header(response, "docker-upload-uuid", uuid);
    with_header(response, "range", &range_header(size))
}

fn created_blob(image: &ImageRef, digest: &str) -> Response {
    let response = with_header(
        empty(StatusCode::CREATED),
        "location",
        &format!("/v2/{}/blobs/{digest}", image.full_name()),
    );
    with_header(response, "docker-content-digest", digest)
}

/// The start of a `Content-Range: 0-99` (also `bytes 0-99`) header.
fn range_start(headers: &HeaderMap) -> Option<u64> {
    let value = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    let value = value
        .trim()
        .trim_start_matches("bytes")
        .trim()
        .trim_start_matches('=');
    value.split('-').next()?.trim().parse().ok()
}

/// Streams the request body into an upload session.
async fn feed(writer: &mut container::UploadWriter, body: Body) -> Result<(), ContainerError> {
    let mut stream = body_stream(body);
    while let Some(chunk) = next_chunk(&mut stream).await {
        let chunk = chunk.map_err(|_| ContainerError::Core(Error::Invalid { fields: Vec::new() }))?;
        writer.write(&chunk).await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn dispatch(
    ctx: &Ctx,
    actor: &Actor,
    image: &ImageRef,
    route: &Route<'_>,
    method: &Method,
    headers: &HeaderMap,
    query: &RegistryQuery,
    body: Body,
) -> Result<Response, ContainerError> {
    let head = method == Method::HEAD;
    match route {
        Route::StartUpload(_) if method == Method::POST => {
            let mount_from = match (&query.mount, &query.from) {
                (Some(digest), Some(from)) => Some((digest.as_str(), ImageRef::parse(from)?)),
                _ => None,
            };
            let started = container::start_upload(
                ctx,
                actor,
                image,
                mount_from.as_ref().map(|(digest, from)| (*digest, from)),
            )
            .await?;
            match started {
                Started::Mounted(info) => Ok(created_blob(image, &info.digest)),
                Started::Session(session) => {
                    if let Some(digest) = &query.digest {
                        let mut writer =
                            container::open_upload(ctx, actor, image, &session.uuid, None).await?;
                        feed(&mut writer, body).await?;
                        let info = writer.finish(digest).await?;
                        Ok(created_blob(image, &info.digest))
                    } else {
                        Ok(session_response(image, &session.uuid, session.size))
                    }
                }
                _ => Err(ContainerError::Unsupported),
            }
        }
        Route::Upload(_, uuid) if method == Method::GET => {
            let session = container::upload_status(ctx, actor, image, uuid).await?;
            let response = with_header(
                empty(StatusCode::NO_CONTENT),
                "range",
                &range_header(session.size),
            );
            Ok(with_header(response, "docker-upload-uuid", uuid))
        }
        Route::Upload(_, uuid) if method == Method::PATCH => {
            let mut writer = container::open_upload(ctx, actor, image, uuid, range_start(headers)).await?;
            feed(&mut writer, body).await?;
            let session = writer.pause().await?;
            Ok(session_response(image, &session.uuid, session.size))
        }
        Route::Upload(_, uuid) if method == Method::PUT => {
            let digest = query.digest.as_deref().ok_or(ContainerError::DigestInvalid)?;
            let mut writer = container::open_upload(ctx, actor, image, uuid, range_start(headers)).await?;
            feed(&mut writer, body).await?;
            let info = writer.finish(digest).await?;
            Ok(created_blob(image, &info.digest))
        }
        Route::Upload(_, uuid) if method == Method::DELETE => {
            let writer = container::open_upload(ctx, actor, image, uuid, None).await?;
            writer.cancel().await?;
            Ok(empty(StatusCode::NO_CONTENT))
        }
        Route::Blob(_, digest) if head => {
            let info = container::blob_stat(ctx, actor, image, digest).await?;
            let response = with_header(empty(StatusCode::OK), "content-length", &info.size.to_string());
            Ok(with_header(response, "docker-content-digest", &info.digest))
        }
        Route::Blob(_, digest) if method == Method::GET => {
            let (info, stream) = container::blob_open(ctx, actor, image, digest).await?;
            let mut response = Response::new(Body::from_stream(stream));
            let h = response.headers_mut();
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(info.size));
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            Ok(with_header(response, "docker-content-digest", &info.digest))
        }
        Route::Blob(_, digest) if method == Method::DELETE => {
            container::delete_blob(ctx, actor, image, digest).await?;
            Ok(empty(StatusCode::ACCEPTED))
        }
        Route::Manifest(_, reference) if method == Method::PUT => {
            let bytes = read_limited(body, container::MANIFEST_MAX).await?;
            let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
            let info = container::put_manifest(ctx, actor, image, reference, content_type, &bytes).await?;
            let response = with_header(
                empty(StatusCode::CREATED),
                "location",
                &format!("/v2/{}/manifests/{}", image.full_name(), info.digest),
            );
            Ok(with_header(response, "docker-content-digest", &info.digest))
        }
        Route::Manifest(_, reference) if head => {
            let (info, size) = container::stat_manifest(ctx, actor, image, reference).await?;
            let response = with_header(empty(StatusCode::OK), "content-length", &size.to_string());
            let response = with_header(response, "content-type", &info.media_type);
            Ok(with_header(response, "docker-content-digest", &info.digest))
        }
        Route::Manifest(_, reference) if method == Method::GET => {
            let manifest = container::get_manifest(ctx, actor, image, reference).await?;
            let mut response = Response::new(Body::from(manifest.content));
            if let Ok(value) = HeaderValue::from_str(&manifest.media_type) {
                response.headers_mut().insert(header::CONTENT_TYPE, value);
            }
            Ok(with_header(response, "docker-content-digest", &manifest.digest))
        }
        Route::Manifest(_, reference) if method == Method::DELETE => {
            container::delete_manifest(ctx, actor, image, reference).await?;
            Ok(empty(StatusCode::ACCEPTED))
        }
        Route::Tags(_) if method == Method::GET => {
            let list = container::list_tags(ctx, actor, image, query.n, query.last.as_deref()).await?;
            let mut response = json(
                StatusCode::OK,
                &serde_json::json!({"name": list.name, "tags": list.tags}),
            );
            if list.more
                && let Some(last) = list.tags.last()
                && let Some(value) = link_next(&format!("/v2/{}/tags/list", image.full_name()), query.n, last)
            {
                response.headers_mut().insert(header::LINK, value);
            }
            Ok(response)
        }
        Route::Referrers(_, digest) if method == Method::GET => {
            let found =
                container::referrers(ctx, actor, image, digest, query.artifact_type.as_deref()).await?;
            let body = serde_json::json!({
                "schemaVersion": 2,
                "mediaType": "application/vnd.oci.image.index.v1+json",
                "manifests": found,
            });
            let mut response = json(StatusCode::OK, &body);
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.oci.image.index.v1+json"),
            );
            Ok(response)
        }
        _ => Err(ContainerError::Unsupported),
    }
}

async fn read_limited(body: Body, limit: usize) -> Result<Vec<u8>, ContainerError> {
    let mut stream = body_stream(body);
    let mut out = Vec::new();
    while let Some(chunk) = next_chunk(&mut stream).await {
        let chunk = chunk.map_err(|_| ContainerError::ManifestInvalid)?;
        if out.len() + chunk.len() > limit {
            return Err(ContainerError::ManifestInvalid);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_told_apart() {
        assert_eq!(
            parse("alice/app/blobs/uploads/"),
            Some(Route::StartUpload("alice/app".into()))
        );
        assert_eq!(
            parse("alice/team/app/blobs/uploads/1-2"),
            Some(Route::Upload("alice/team/app".into(), "1-2"))
        );
        assert_eq!(
            parse("alice/app/blobs/sha256:ab"),
            Some(Route::Blob("alice/app".into(), "sha256:ab"))
        );
        assert_eq!(
            parse("alice/app/manifests/latest"),
            Some(Route::Manifest("alice/app".into(), "latest"))
        );
        assert_eq!(
            parse("alice/app/tags/list"),
            Some(Route::Tags("alice/app".into()))
        );
        assert_eq!(parse("alice/app"), None);
        assert_eq!(parse("tags/list"), None);
    }
}
