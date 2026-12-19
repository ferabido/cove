//! The pages, one module per area. Each module has its template structs (templates under
//! `templates/pages/<area>/`) and handlers, and adds its routes in [`routes`].

mod account_data;
mod account_mail;
mod actions;
mod actions_admin;
mod actions_owner;
mod activity;
mod admin;
mod admin_signing;
mod admin_system;
pub(crate) mod attachments;
mod auth_sources;
pub(crate) mod avatar;
mod dashboard;
mod dashboard_blocks;
mod editor;
mod feeds;
mod follow;
mod form;
mod insights;
mod issue_extras;
mod issue_history;
mod issue_list;
pub(crate) mod issue_page;
mod issue_planning;
mod issue_templates;
mod issues;
pub(crate) mod label_css;
mod labels;
mod mail_settings;
pub(crate) mod markup;
mod milestones;
mod my_issues;
mod notifications;
mod org_labels;
mod orgs;
mod packages;
mod palette;
mod profile;
mod profile_tabs;
mod projects;
mod pull_files;
mod pull_list;
mod pull_page;
mod pull_review;
mod releases;
mod repo_collaborators;
mod repo_forks;
mod repo_general;
pub(crate) mod repo_header;
mod repo_hooks;
mod repo_import;
mod repo_keys;
mod repo_lfs;
mod repo_mirrors;
mod repo_new;
mod repo_protection;
mod repo_settings;
mod repo_template;
mod sample;
mod search;
mod search_code;
mod security;
mod security_log;
mod sessions;
mod settings;
mod setup;
pub(crate) mod shell;
mod sign_up;
mod stars;
mod teams;
mod transfers;
mod wiki;

pub(crate) use setup::SETUP_PATH;

use axum::Router;
use cove_core::Ctx;

/// The profile route `/{name}` on its own (see `profile::catch_routes`).
pub(crate) fn profile_routes() -> Router<Ctx> {
    profile::catch_routes()
}

/// The routes of all pages.
pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .merge(account_data::routes())
        .merge(account_mail::routes())
        .merge(admin::routes())
        .merge(admin_system::routes())
        .merge(admin_signing::routes())
        .merge(attachments::routes())
        .merge(auth_sources::routes())
        .merge(crate::code_pages::routes())
        .merge(dashboard::routes())
        .merge(dashboard_blocks::routes())
        .merge(editor::routes())
        .merge(issue_history::routes())
        .merge(issue_extras::routes())
        .merge(issue_page::routes())
        .merge(pull_page::routes())
        .merge(pull_files::routes())
        .merge(pull_list::routes())
        .merge(pull_review::routes())
        .merge(packages::routes())
        .merge(releases::routes())
        .merge(wiki::routes())
        .merge(actions::routes())
        .merge(actions_owner::routes())
        .merge(issue_planning::routes())
        .merge(issue_templates::routes())
        .merge(issues::routes())
        .merge(labels::routes())
        .merge(mail_settings::routes())
        .merge(milestones::routes())
        .merge(my_issues::routes())
        .merge(notifications::routes())
        .merge(org_labels::routes())
        .merge(orgs::routes())
        .merge(profile::routes())
        .merge(teams::routes())
        .merge(transfers::routes())
        .merge(projects::routes())
        .merge(repo_collaborators::routes())
        .merge(repo_forks::routes())
        .merge(repo_template::routes())
        .merge(repo_general::routes())
        .merge(repo_hooks::routes())
        .merge(actions_admin::routes())
        .merge(repo_keys::routes())
        .merge(repo_mirrors::routes())
        .merge(repo_lfs::routes())
        .merge(repo_import::routes())
        .merge(repo_new::routes())
        .merge(repo_protection::routes())
        .merge(repo_settings::routes())
        .merge(sample::routes())
        .merge(palette::routes())
        .merge(search::routes())
        .merge(search_code::routes())
        .merge(sessions::routes())
        .merge(security::routes())
        .merge(security_log::routes())
        .merge(settings::routes())
        .merge(setup::routes())
        .merge(stars::routes())
        .merge(activity::routes())
        .merge(follow::routes())
        .merge(feeds::routes())
        .merge(insights::routes())
        .merge(sign_up::routes())
}
