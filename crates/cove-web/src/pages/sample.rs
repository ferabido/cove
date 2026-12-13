//! The sample page `/-/sample`: proves the chain from handler over template inheritance, embedded assets
//! and the enhancement runtime. It works without JavaScript: the form is a plain GET form and the deferred
//! part is a link; with the runtime the form swaps `#greeting` in place and `#later` loads by itself.

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use cove_core::Ctx;
use serde::Deserialize;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::render;

/// Longest name echoed back, in characters.
const MAX_NAME: usize = 64;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/sample", get(page))
        .route("/-/sample/later", get(later))
        .route("/-/sample/status/{code}", get(status))
}

#[derive(Debug, Default, Deserialize)]
struct SampleQuery {
    #[serde(default)]
    name: String,
    /// How many items the plural line counts.
    count: Option<i64>,
}

#[derive(Template)]
#[template(path = "pages/sample/page.html")]
struct SamplePage {
    /// The name as typed (bounded), for the input's value.
    name: String,
    /// Whether the deferred part is part of this response (`/-/sample/later`).
    later: bool,
    /// The number the plural line shows.
    count: i64,
    /// A moment (unix seconds) for the relative and absolute time lines.
    updated: i64,
}

/// Three minutes ago.
fn updated() -> i64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    now - 180
}

/// Answers a bare error status, to see the error pages (403, 500, 503; anything else is 404).
async fn status(Path(code): Path<u16>) -> StatusCode {
    match code {
        403 | 500 | 503 => StatusCode::from_u16(code).unwrap_or(StatusCode::NOT_FOUND),
        _ => StatusCode::NOT_FOUND,
    }
}

async fn page(Query(query): Query<SampleQuery>) -> Response {
    render(&SamplePage {
        name: query.name.trim().chars().take(MAX_NAME).collect(),
        later: false,
        count: query.count.unwrap_or(1).clamp(0, 1_000_000),
        updated: updated(),
    })
}

async fn later() -> Response {
    render(&SamplePage {
        name: String::new(),
        later: true,
        count: 0,
        updated: updated(),
    })
}
