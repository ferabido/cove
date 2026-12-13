//! The sample page `/-/sample`: proves the chain from handler over template inheritance, embedded assets
//! and the enhancement runtime. It works without JavaScript: the form is a plain GET form and the deferred
//! part is a link; with the runtime the form swaps `#greeting` in place and `#later` loads by itself.

use askama::Template;
use axum::Router;
use axum::extract::Query;
use axum::response::Response;
use axum::routing::get;
use cove_core::Ctx;
use serde::Deserialize;

use crate::render;

/// Longest name echoed back, in characters.
const MAX_NAME: usize = 64;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/sample", get(page))
        .route("/-/sample/later", get(later))
}

#[derive(Debug, Default, Deserialize)]
struct SampleQuery {
    #[serde(default)]
    name: String,
}

#[derive(Template)]
#[template(path = "pages/sample/page.html")]
struct SamplePage {
    /// The name as typed (bounded), for the input's value.
    name: String,
    /// Whether the deferred part is part of this response (`/-/sample/later`).
    later: bool,
}

async fn page(Query(query): Query<SampleQuery>) -> Response {
    render(&SamplePage {
        name: query.name.trim().chars().take(MAX_NAME).collect(),
        later: false,
    })
}

async fn later() -> Response {
    render(&SamplePage {
        name: String::new(),
        later: true,
    })
}
