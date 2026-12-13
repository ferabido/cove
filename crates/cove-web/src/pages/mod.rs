//! The pages, one module per area. Each module has its template structs (templates under
//! `templates/pages/<area>/`) and handlers, and adds its routes in [`routes`].

pub(crate) mod avatar;
mod dashboard;
mod repo_new;
mod sample;
mod settings;
mod setup;
pub(crate) mod shell;
mod sign_up;

pub(crate) use setup::SETUP_PATH;

use axum::Router;
use cove_core::Ctx;

/// The routes of all pages.
pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .merge(dashboard::routes())
        .merge(repo_new::routes())
        .merge(sample::routes())
        .merge(settings::routes())
        .merge(setup::routes())
        .merge(sign_up::routes())
}
