//! Rendering a template into a response.

use askama::Template;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Renders `page` as an HTML response (`200`, `no-cache`). A template error is logged and answered with
/// 500; it is a bug, since templates are compiled and their data typed.
pub fn render<T: Template>(page: &T) -> Response {
    match page.render() {
        Ok(html) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            html,
        )
            .into_response(),
        Err(error) => {
            tracing::error!(%error, "rendering a template failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
