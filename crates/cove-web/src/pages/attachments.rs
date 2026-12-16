//! Attachments on the web (E15.5): `GET /attachments/{uuid}` serves a file, `POST
//! /{owner}/{repo}/attachments` takes an upload from the Markdown editor (multipart field `file`, CSRF in
//! the `x-csrf-token` header) and answers with JSON `{uuid, name, url, image}`; the editor references the
//! uuids in the field `attachments` of the form, which the issue and comment handlers attach when the
//! text is saved ([`attach_from_form`]).
//!
//! Files are user content: [`crate::security::user_content_response`] (sandboxing policy, `nosniff`).
//! Images show inline, everything else downloads; `?download=1` forces a download.

use axum::Json;
use axum::Router;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::attachments::{self, BeginUpload, UploadFor};
use cove_core::issues::{self, AttachmentTarget, IssueRef};
use cove_core::repos::RepoRef;
use cove_core::{Actor, CommentId, Ctx, Error};
use serde::{Deserialize, Serialize};

use crate::security;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/attachments/{uuid}", get(serve))
        .route("/{owner}/{repo}/attachments", post(upload))
}

#[derive(Deserialize)]
struct ServeQuery {
    download: Option<String>,
}

/// The response for an attachment's bytes.
pub(crate) async fn respond(
    ctx: &Ctx,
    actor: &Actor,
    uuid: &str,
    force_download: bool,
    count: bool,
) -> Response {
    let download = match attachments::download_attachment(ctx, actor, uuid, count).await {
        Ok(download) => download,
        Err(Error::NotFound | Error::Unauthenticated | Error::Forbidden) => {
            return StatusCode::NOT_FOUND.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "an attachment cannot be served");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let attachment = download.attachment.clone();
    let inline = !force_download && attachment.content_type.starts_with("image/");
    let body = axum::body::Body::from_stream(download.into_stream());
    let mut response =
        security::user_content_response(&attachment.content_type, Some(&attachment.name), !inline, body);
    if let Ok(value) = axum::http::HeaderValue::from_str(&attachment.size.to_string()) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_LENGTH, value);
    }
    response
}

async fn serve(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(uuid): Path<String>,
    Query(query): Query<ServeQuery>,
) -> Response {
    let force = query
        .download
        .as_deref()
        .is_some_and(|v| !v.is_empty() && v != "0");
    respond(&ctx, viewer.actor(), &uuid, force, true).await
}

#[derive(Serialize)]
struct Uploaded {
    uuid: String,
    name: String,
    url: String,
    image: bool,
}

async fn upload(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    mut multipart: Multipart,
) -> Response {
    let repo = RepoRef::name(owner, name);
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(field)) if field.name() == Some("file") => field,
            Ok(Some(_)) => continue,
            Ok(None) => return StatusCode::BAD_REQUEST.into_response(),
            Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        };
        let file_name = field.file_name().unwrap_or("file").to_owned();
        let content_type = field.content_type().map(str::to_owned);
        let mut upload = match attachments::begin_upload(
            &ctx,
            user.actor(),
            BeginUpload {
                repo: repo.clone(),
                purpose: UploadFor::Issues,
                name: file_name,
                content_type,
            },
        )
        .await
        {
            Ok(upload) => upload,
            Err(error) => return failure(&error),
        };
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(error) = upload.write(&chunk).await {
                        upload.abort().await;
                        return failure(&error);
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    upload.abort().await;
                    return StatusCode::PAYLOAD_TOO_LARGE.into_response();
                }
            }
        }
        return match upload.finish().await {
            Ok(done) => Json(Uploaded {
                url: done.path(),
                image: done.content_type.starts_with("image/"),
                uuid: done.uuid,
                name: done.name,
            })
            .into_response(),
            Err(error) => failure(&error),
        };
    }
}

fn failure(error: &Error) -> Response {
    match error {
        Error::NotFound | Error::Unauthenticated => StatusCode::NOT_FOUND.into_response(),
        Error::Forbidden => StatusCode::FORBIDDEN.into_response(),
        Error::Invalid { fields } if fields.iter().any(|f| f.code == cove_core::codes::TOO_LONG) => {
            StatusCode::PAYLOAD_TOO_LARGE.into_response()
        }
        Error::Invalid { .. } => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
        Error::Conflict { .. } => StatusCode::CONFLICT.into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Attaches the files named in the form field `attachments` (uuids separated by blanks) to an issue or a
/// comment that was just saved. A failure is logged: the text is saved already.
pub(crate) async fn attach_from_form(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    comment: Option<CommentId>,
    field: &str,
) {
    let uuids: Vec<String> = field.split_whitespace().map(str::to_owned).collect();
    if uuids.is_empty() {
        return;
    }
    if let Err(error) = issues::attach_files(ctx, actor, AttachmentTarget { issue, comment }, &uuids).await {
        tracing::warn!(%error, "uploaded files could not be attached");
    }
}
