//! Archive downloads (E15.3): `/{owner}/{repo}/archive/{ref}.zip` and `.tar.gz` (also `.tar`).
//!
//! The archive of a branch, a tag or a commit, generated once per commit and format and served from the
//! cache of `cove_core::archives` (flat memory, a size cap, anonymous downloads of public repositories).
//! `ref` may contain slashes. The response is user content ([`crate::security::user_content_response`]):
//! always a download, `ETag` is the commit with the format, `If-None-Match` answers `304`.

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::archives::{self, ArchiveFormat, GetArchive};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error};

use crate::pages::repo_header;
use crate::security;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/archive/{*rest}", get(archive))
}

async fn archive(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    method: Method,
    headers: HeaderMap,
    Path((owner, name, rest)): Path<(String, String, String)>,
) -> Response {
    let here = format!("/{owner}/{name}/archive/{rest}");
    let Some((revision, format)) = ArchiveFormat::split_name(&rest) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if revision.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let repo = RepoRef::name(owner, name);
    let download = match archives::open_archive(
        &ctx,
        viewer.actor(),
        GetArchive::download(repo, revision, format),
    )
    .await
    {
        Ok(download) => download,
        Err(Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, &here),
    };
    let etag = format!("\"{}-{}\"", download.commit, format.extension());
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"))
    {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(value) = HeaderValue::from_str(&etag) {
            response.headers_mut().insert(header::ETAG, value);
        }
        return response;
    }
    let size = download.size;
    let file_name = download.file_name.clone();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(download.into_stream())
    };
    let mut response = security::user_content_response(format.content_type(), Some(&file_name), true, body);
    let h = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, value);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    response
}
