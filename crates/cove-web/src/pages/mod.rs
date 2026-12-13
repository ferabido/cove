//! The pages, one module per area. Each module has its template structs (templates under
//! `templates/pages/<area>/`) and handlers, and adds its routes in [`routes`].

mod sample;

use axum::Router;
use cove_core::Ctx;

/// The routes of all pages.
pub(crate) fn routes() -> Router<Ctx> {
    Router::new().merge(sample::routes())
}
