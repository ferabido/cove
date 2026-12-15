//! Error and status pages (E08.4): 404, 403, 500 and the maintenance page (503), the same for HTML and
//! JSON requests (chosen by `Accept`), in the language of the request, with the request id on server
//! errors.
//!
//! A handler (or the router's fallback) just answers the bare status; `layer` turns a bodiless 403, 404,
//! 500 or 503 response (no `Content-Type`) into the page or the JSON error. A response that already has a
//! content type (a page of its own, a JSON error of an API) is left alone. JSON shape:
//! `{"error": {"code": "not_found", "message": "...", "request_id": "..."}}`; `request_id` is present for
//! 500 and 503 when the request had one.

use askama::Template;
use axum::Json;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::i18n;

/// The header that carries the request id (set by the HTTP stack of the server).
const REQUEST_ID: &str = "x-request-id";

/// Seconds a client is told to wait after a 503.
const RETRY_AFTER_SECS: &str = "120";

/// The statuses that get a page.
fn handled(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::SERVICE_UNAVAILABLE
    )
}

/// What the page shows for one status: the catalogue section and the service error code.
fn kind(status: StatusCode) -> (&'static str, &'static str) {
    match status {
        StatusCode::NOT_FOUND => ("not_found", "not_found"),
        StatusCode::FORBIDDEN => ("forbidden", "forbidden"),
        StatusCode::SERVICE_UNAVAILABLE => ("maintenance", "unavailable"),
        _ => ("internal", "internal"),
    }
}

#[derive(Template)]
#[template(path = "pages/error/page.html")]
struct ErrorPage {
    status: u16,
    title: String,
    text: String,
    /// The id of the request, shown on server errors.
    request_id: Option<String>,
    /// The icon of the page.
    icon: &'static str,
}

/// Whether the client wants JSON rather than HTML: `application/json` (or `+json`) is listed and `text/html`
/// is not listed before it.
fn wants_json(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    for item in accept.split(',') {
        let media = item.split(';').next().unwrap_or_default().trim();
        if media == "text/html" || media == "application/xhtml+xml" {
            return false;
        }
        if media == "application/json" || media.ends_with("+json") {
            return true;
        }
    }
    false
}

fn request_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 128 && v.bytes().all(|b| b.is_ascii_graphic()))
        .map(str::to_owned)
}

/// The page or JSON error for `status`, for a request with `request_headers`. Used by `layer`; public so
/// that the server can answer with it where the layer does not run (a panic, a timeout).
pub fn error_response(status: StatusCode, request_headers: &HeaderMap) -> Response {
    // Inside a request: its locale (the instance's form of address). Outside: the headers' language.
    let locale = i18n::try_current().unwrap_or_else(|| i18n::Locale::for_request(request_headers));
    error_page(status, request_headers, locale)
}

fn error_page(status: StatusCode, request_headers: &HeaderMap, locale: i18n::Locale) -> Response {
    let server_side = status.is_server_error();
    let id = if server_side {
        request_id(request_headers)
    } else {
        None
    };
    let (section, code) = kind(status);
    let mut response = if wants_json(request_headers) {
        let mut error = json!({
            "code": code,
            "message": locale.t(&format!("status.{section}.title")),
            "detail": locale.t(&format!("status.{section}.text")),
        });
        if let Some(id) = &id {
            error["request_id"] = json!(id);
        }
        (status, Json(json!({ "error": error }))).into_response()
    } else {
        let page = ErrorPage {
            status: status.as_u16(),
            title: locale.t(&format!("status.{section}.title")).into_owned(),
            text: locale.t(&format!("status.{section}.text")).into_owned(),
            request_id: id,
            icon: if server_side {
                "i-triangle-alert"
            } else {
                "i-circle-alert"
            },
        };
        // The template reads the locale of the task; set it for a call outside the layer.
        let html = i18n::in_locale(locale, || page.render());
        match html {
            Ok(html) => (
                status,
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                html,
            )
                .into_response(),
            Err(error) => {
                tracing::error!(%error, "rendering the error page failed");
                return status.into_response();
            }
        }
    };
    if status == StatusCode::SERVICE_UNAVAILABLE {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static(RETRY_AFTER_SECS));
    }
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

/// Middleware: replaces a bodiless 403, 404, 500 or 503 by the error page or JSON error.
pub(crate) async fn layer(request: Request, next: Next) -> Response {
    let headers = request.headers().clone();
    let response = next.run(request).await;
    if handled(response.status()) && !response.headers().contains_key(header::CONTENT_TYPE) {
        // A signed-in user's own language and form of address, which the preferences layer recorded.
        let locale = response
            .extensions()
            .get::<i18n::Locale>()
            .copied()
            .or_else(i18n::try_current)
            .unwrap_or_else(|| i18n::Locale::for_request(&headers));
        return error_page(response.status(), &headers, locale);
    }
    response
}

/// The fallback of the router: nothing matched.
pub(crate) async fn not_found() -> StatusCode {
    StatusCode::NOT_FOUND
}
