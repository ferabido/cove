//! Account deletion and data export of the account settings (E04.11).
//!
//! | Path | |
//! |---|---|
//! | `POST /user/settings/account/delete` | asks for the deletion of the account; signs the browser out |
//! | `GET /user/settings/account/export` | downloads the own data as JSON, streamed |
//!
//! The danger zone itself is part of the account page (`settings.rs`).

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SessionCookieUpdate, SignedInUser};
use cove_core::users::{self, Password, RequestAccountDeletion, UserRef};
use cove_core::{Ctx, Error, codes};
use serde::Deserialize;

const MAX_BODY_BYTES: usize = 8 * 1024;
/// Chunks the producer may be ahead of a slow download.
const BACKLOG: usize = 2;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/user/settings/account/delete", post(delete_account))
        .route("/user/settings/account/export", get(export_data))
}

#[derive(Default, Deserialize)]
struct DeleteForm {
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    password: String,
}

fn back(error: &str) -> Response {
    Redirect::to(&format!(
        "/user/settings/account?delete_error={error}#danger-zone"
    ))
    .into_response()
}

async fn delete_account(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<DeleteForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let input = RequestAccountDeletion::new(UserRef::Id(user.id()), form.confirm)
        .password(Some(Password::new(form.password)));
    match users::request_account_deletion(&ctx, user.actor(), input).await {
        Ok(_) => {
            let mut response = Redirect::to(cove_auth_web::SIGN_IN_PATH).into_response();
            response.extensions_mut().insert(SessionCookieUpdate::Ended);
            response
        }
        Err(Error::Invalid { fields }) => {
            let field = fields.first().map_or("confirm", |f| f.field.as_ref()).to_owned();
            back(if field == "password" {
                "password"
            } else {
                "confirm"
            })
        }
        Err(Error::Conflict { code }) if code == codes::OWNS_REPOSITORIES || code == codes::LAST_OWNER => {
            back("blocked")
        }
        Err(Error::Conflict { code }) if code == codes::LAST_ADMIN => back("last_admin"),
        Err(error) => {
            tracing::warn!(%error, "the account deletion could not be requested");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The body of the download: chunks produced by a task that stays at most [`BACKLOG`] chunks ahead.
struct Download(tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl futures_core::Stream for Download {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

async fn export_data(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    let mut export = match users::export_account(&ctx, user.actor(), UserRef::Id(user.id())).await {
        Ok(export) => export,
        Err(error) => {
            tracing::warn!(%error, "the export could not be started");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let (sender, receiver) = tokio::sync::mpsc::channel(BACKLOG);
    tokio::spawn(async move {
        loop {
            match export.next_chunk().await {
                Ok(Some(chunk)) => {
                    if sender.send(Ok(Bytes::from(chunk))).await.is_err() {
                        return; // the download was cancelled
                    }
                }
                Ok(None) => return,
                Err(error) => {
                    tracing::warn!(%error, "the export failed");
                    let _ = sender.send(Err(std::io::Error::other("the export failed"))).await;
                    return;
                }
            }
        }
    });
    let mut response = Response::new(Body::from_stream(Download(receiver)));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"account-export.json\""),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
