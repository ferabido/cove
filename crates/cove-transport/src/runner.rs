//! The runner protocol over HTTP (E22.1): `POST /api/actions/runner.v1.RunnerService/<method>` with a
//! protobuf body, as Gitea's `act_runner` calls it (the Connect protocol, unary, `application/proto`).
//! The messages and the five calls are `cove_core::actions::proto`; this module only carries them.
//!
//! - The runner sends `x-runner-uuid` and `x-runner-token` (not for `Register`, which carries the
//!   registration token in the message) and may send `x-runner-version`.
//! - A good call answers `200` with `Content-Type: application/proto`.
//! - A failed call answers like a Connect error: a status and `{"code": ..., "message": ...}`.
//!   Messages are generic; the cause stays in the server log.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use cove_core::Ctx;
use cove_core::Error;
use cove_core::actions::proto::{self, BODY_MAX, RunnerCall};

/// The path of the service.
pub const PATH: &str = "/api/actions/runner.v1.RunnerService";

/// The path of the ping service (`act_runner` pings the instance before it registers).
pub const PING_PATH: &str = "/api/actions/ping.v1.PingService/Ping";

/// The routes of the runner protocol, to be merged into the application's router.
pub fn router(ctx: Ctx) -> Router {
    Router::new()
        .route(PING_PATH, post(ping))
        .route(&format!("{PATH}/{{method}}"), post(call))
        .layer(DefaultBodyLimit::max(BODY_MAX))
        .with_state(ctx)
}

/// The Connect error code and HTTP status of a service error.
fn connect_error(error: &Error) -> (StatusCode, &'static str, &'static str) {
    match error {
        Error::NotFound => (StatusCode::NOT_FOUND, "not_found", "not found"),
        Error::Forbidden => (StatusCode::FORBIDDEN, "permission_denied", "permission denied"),
        Error::Unauthenticated => (StatusCode::UNAUTHORIZED, "unauthenticated", "unauthenticated"),
        Error::Conflict { .. } => (StatusCode::CONFLICT, "aborted", "conflict"),
        Error::Invalid { .. } => (StatusCode::BAD_REQUEST, "invalid_argument", "invalid argument"),
        Error::DeadlineExceeded => (
            StatusCode::REQUEST_TIMEOUT,
            "deadline_exceeded",
            "deadline exceeded",
        ),
        Error::RateLimited { .. } => (
            StatusCode::TOO_MANY_REQUESTS,
            "resource_exhausted",
            "too many requests",
        ),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal", "internal error"),
    }
}

fn failure(error: &Error) -> Response {
    let (status, code, message) = connect_error(error);
    let mut response = (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        format!("{{\"code\":\"{code}\",\"message\":\"{message}\"}}"),
    )
        .into_response();
    if let Error::RateLimited { retry_after } = error
        && let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// `ping.v1.PingService/Ping`: no identity; the answer carries nothing but the greeting.
async fn ping(headers: HeaderMap, body: Bytes) -> Response {
    let content_type = text(&headers, "content-type").unwrap_or("");
    if !content_type.starts_with("application/proto") {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            [(header::CONTENT_TYPE, "application/json")],
            "{\"code\":\"unknown\",\"message\":\"use application/proto\"}",
        )
            .into_response();
    }
    match proto::handle_ping(&body) {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/proto")],
            bytes,
        )
            .into_response(),
        Err(error) => failure(&error),
    }
}

async fn call(
    State(ctx): State<Ctx>,
    Path(method): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let content_type = text(&headers, "content-type").unwrap_or("");
    if !content_type.starts_with("application/proto") {
        // Only the binary form is spoken; a JSON client is told so.
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            [(header::CONTENT_TYPE, "application/json")],
            "{\"code\":\"unknown\",\"message\":\"use application/proto\"}",
        )
            .into_response();
    }
    let gzip = match text(&headers, "content-encoding") {
        None | Some("" | "identity") => false,
        Some("gzip") => true,
        Some(_) => {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                [(header::CONTENT_TYPE, "application/json")],
                "{\"code\":\"unimplemented\",\"message\":\"unsupported compression\"}",
            )
                .into_response();
        }
    };
    let result = proto::handle_runner_call(
        &ctx,
        RunnerCall {
            method: &method,
            uuid: text(&headers, "x-runner-uuid"),
            token: text(&headers, "x-runner-token"),
            body: &body,
            gzip,
        },
    )
    .await;
    match result {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/proto")],
            bytes,
        )
            .into_response(),
        Err(error) => {
            if matches!(error, Error::Internal) {
                tracing::error!(%method, "runner call failed");
            }
            failure(&error)
        }
    }
}
