//! Miscellaneous: `/version` and `/settings/api`.

use axum::extract::State;
use axum::response::Response;
use serde_json::json;

use super::json;
use crate::paging::{DEFAULT_PAGING_NUM, MAX_RESPONSE_ITEMS};
use crate::registry::Routes;
use crate::{Api, gitea};

/// The largest blob whose content `contents` returns (Gitea's `default_max_blob_size`).
pub(crate) const MAX_BLOB_BYTES: i64 = 10 * 1024 * 1024;
/// The most entries of a git tree per page (Gitea's `default_git_trees_per_page`).
pub(crate) const GIT_TREES_PER_PAGE: i64 = 1000;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/version", version);
    routes.get("/settings/api", settings_api);
}

/// `GET /version`: Gitea's version the API follows, then the server's own after `+`.
async fn version(State(api): State<Api>) -> Response {
    json(&json!({"version": format!("{}+ferabido-cove-{}", gitea::VERSION, api.config.server_version)}))
}

/// `GET /settings/api`: the limits of the API.
async fn settings_api() -> Response {
    json(&json!({
        "max_response_items": MAX_RESPONSE_ITEMS,
        "default_paging_num": DEFAULT_PAGING_NUM,
        "default_git_trees_per_page": GIT_TREES_PER_PAGE,
        "default_max_blob_size": MAX_BLOB_BYTES,
        "default_max_response_size": MAX_BLOB_BYTES,
    }))
}
