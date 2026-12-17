//! The header every repository page shows: owner and name, the visibility badge and the tabs (code, issues,
//! labels, milestones, projects). Loading goes through
//! `repos::get_repository`, so a repository the viewer may not see is "not found".

use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use cove_auth_web::Viewer;
use cove_core::notifications;
use cove_core::repos::{self, RepoAccess, RepoRef, Visibility};
use cove_core::stars;
use cove_core::{Ctx, Error};

use super::shell::sign_in_url;
use crate::i18n;

/// What the header partial (`repo/header.html`) shows. A page struct has a field `repo`.
#[derive(Clone)]
pub(crate) struct RepoHeader {
    pub(crate) owner: String,
    pub(crate) name: String,
    pub(crate) visibility_label: String,
    /// `private`, `internal` or `public`.
    pub(crate) visibility_class: &'static str,
    pub(crate) archived: bool,
    /// The viewer writes the issues (labels, milestones, triage).
    pub(crate) can_write: bool,
    /// The tab to mark: `code`, `issues`, `pulls`, `labels`, `milestones` or `projects`.
    pub(crate) active: &'static str,
    /// How many users starred the repository.
    pub(crate) star_count: i64,
    /// The viewer starred it.
    pub(crate) starred: bool,
    /// Somebody is signed in (the star button is a form; else only the count is shown).
    pub(crate) signed_in: bool,
    /// The CSRF token of the star form.
    pub(crate) csrf: String,
    /// Where the star form leads back to: the page the header is on.
    pub(crate) return_to: String,
    /// The watch control (E13.7): `None` for anonymous viewers.
    pub(crate) watch: Option<WatchControl>,
    /// The description; empty when there is none.
    pub(crate) description: String,
    /// The branch `HEAD` points at.
    pub(crate) default_branch: String,
    /// Nothing was pushed yet (as the repository record says; the code pages look at the references).
    pub(crate) empty: bool,
    /// The HTTP clone URL.
    pub(crate) clone_http: String,
    /// The SSH clone URL; empty when SSH is switched off.
    pub(crate) clone_ssh: String,
    /// The language statistics of the default branch (E07.19); `None` until computed.
    pub(crate) languages: Option<cove_core::languages::LanguageStats>,
    /// The pull requests unit is on: the header shows its tab.
    pub(crate) pulls_enabled: bool,
    /// The issues unit is on.
    pub(crate) issues_enabled: bool,
    /// The releases unit is on: the header shows its tab.
    pub(crate) releases_enabled: bool,
    /// Actions are on: the header shows its tab and the pages exist.
    pub(crate) actions_enabled: bool,
    /// The id of the repository.
    pub(crate) repo_id: cove_core::RepoId,
    /// The viewer writes the releases (set by the release pages only).
    pub(crate) releases_write: bool,
    /// The wiki unit is on: the header shows its tab.
    pub(crate) wiki_enabled: bool,
    /// The viewer administers the repository (the settings tab).
    pub(crate) can_admin: bool,
    /// The repository is a template (the "use this template" button).
    pub(crate) is_template: bool,
    /// The parent of a fork the viewer may see: `owner/name`.
    pub(crate) fork_parent: Option<String>,
}

/// The watch menu of the repository header: the viewer's level and what the forms post.
#[derive(Clone)]
pub(crate) struct WatchControl {
    /// `all`, `participating` or `ignoring`.
    pub(crate) level: &'static str,
    /// The CSRF token of the forms.
    pub(crate) csrf: String,
    /// The page to return to after a change.
    pub(crate) back: String,
}

impl RepoHeader {
    /// `/{owner}/{name}` plus `rest`.
    pub(crate) fn path(&self, rest: &str) -> String {
        format!("/{}/{}{rest}", self.owner, self.name)
    }

    pub(crate) fn repo_ref(&self) -> RepoRef {
        RepoRef::name(self.owner.clone(), self.name.clone())
    }
}

/// The header of `owner/name`, or the response to give instead (404, sign-in redirect, ...).
pub(crate) async fn load(
    ctx: &Ctx,
    viewer: &Viewer,
    owner: &str,
    name: &str,
    active: &'static str,
    path: &str,
) -> Result<RepoHeader, Response> {
    let repo = repos::get_repository(ctx, viewer.actor(), RepoRef::name(owner, name))
        .await
        .map_err(|error| failure(&error, path))?;
    if active == "actions" && !repo.actions_enabled {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    let (label, class) = match repo.visibility {
        Visibility::Public => ("repo.visibility_public", "public"),
        Visibility::Internal => ("repo.visibility_internal", "internal"),
        Visibility::Private => ("repo.visibility_private", "private"),
    };
    let starred = viewer.is_signed_in()
        && stars::is_starred(ctx, viewer.actor(), repo.id)
            .await
            .unwrap_or(false);
    let watch = match viewer.is_signed_in() {
        true => notifications::get_watch_level(ctx, viewer.actor(), repo.id)
            .await
            .ok()
            .map(|level| WatchControl {
                level: level.as_str(),
                csrf: viewer.csrf().as_str().to_owned(),
                back: path.to_owned(),
            }),
        false => None,
    };
    let fork_parent = match repo.is_fork {
        true => repos::get_fork_info(ctx, viewer.actor(), RepoRef::Id(repo.id))
            .await
            .ok()
            .and_then(|info| info.parent)
            .map(|parent| parent.full_name),
        false => None,
    };
    Ok(RepoHeader {
        owner: repo.owner.name,
        name: repo.name,
        visibility_label: i18n::t(label).into_owned(),
        visibility_class: class,
        archived: repo.archived,
        can_write: repo.permission >= RepoAccess::Write && viewer.is_signed_in(),
        active,
        star_count: i64::try_from(repo.star_count).unwrap_or(i64::MAX),
        starred,
        signed_in: viewer.is_signed_in(),
        csrf: viewer.csrf().as_str().to_owned(),
        return_to: path.to_owned(),
        watch,
        description: repo.description,
        default_branch: repo.default_branch,
        empty: repo.empty,
        clone_http: repo.clone_urls.http,
        clone_ssh: repo.clone_urls.ssh,
        languages: repo.languages,
        pulls_enabled: repo.pull_requests_enabled,
        issues_enabled: repo.issues_enabled,
        releases_enabled: repo.releases_enabled,
        actions_enabled: repo.actions_enabled,
        repo_id: repo.id,
        releases_write: false,
        wiki_enabled: repo.wiki_enabled,
        can_admin: repo.permission >= RepoAccess::Admin && viewer.is_signed_in(),
        is_template: repo.is_template,
        fork_parent,
    })
}

/// The header of a settings page of `owner/name` (tab `settings`): the response to give instead when
/// the viewer does not administer the repository (403, or what the load says).
pub(crate) async fn settings_header(
    ctx: &Ctx,
    viewer: &Viewer,
    owner: &str,
    name: &str,
    path: &str,
) -> Result<RepoHeader, Response> {
    let header = load(ctx, viewer, owner, name, "settings", path).await?;
    if !header.can_admin {
        return Err(if viewer.is_signed_in() {
            StatusCode::FORBIDDEN.into_response()
        } else {
            Redirect::to(&sign_in_url(path)).into_response()
        });
    }
    Ok(header)
}

/// The response for a refused service call: 404 (also for what the viewer may not see), a sign-in redirect
/// for anonymous viewers, 403, or 500.
pub(crate) fn failure(error: &Error, path: &str) -> Response {
    match error {
        Error::NotFound => StatusCode::NOT_FOUND.into_response(),
        Error::Unauthenticated => Redirect::to(&sign_in_url(path)).into_response(),
        Error::Forbidden => StatusCode::FORBIDDEN.into_response(),
        other => {
            tracing::error!(error = %other, "a repository page could not be built");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// What a refused form shows: a text per field, and a general text for what belongs to no field.
#[derive(Default)]
pub(crate) struct FormErrors {
    fields: Vec<(String, String)>,
    pub(crate) general: Option<String>,
}

impl FormErrors {
    /// The texts of a service error: field codes under their field, a name conflict under `name_field`,
    /// anything else (also a refusal) as the general text.
    pub(crate) fn from_error(locale: i18n::Locale, error: &Error, name_field: &str) -> FormErrors {
        let mut errors = FormErrors::default();
        match error {
            Error::Invalid { fields } => {
                for field in fields {
                    errors
                        .fields
                        .push((field.field.to_string(), i18n::error_text(locale, field.code)));
                }
            }
            Error::Conflict { code } if *code == cove_core::codes::NAME_TAKEN => {
                errors
                    .fields
                    .push((name_field.to_owned(), i18n::error_text(locale, code)));
            }
            other => errors.general = Some(i18n::error_message(locale, other)),
        }
        errors
    }

    /// The text for `field`.
    pub(crate) fn get(&self, field: &str) -> Option<&String> {
        self.fields
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, text)| text)
    }

    /// Whether anything is wrong.
    pub(crate) fn any(&self) -> bool {
        !self.fields.is_empty() || self.general.is_some()
    }
}

/// 422 for a refused form, else the response as it is.
pub(crate) fn unprocessable(mut response: Response, refused: bool) -> Response {
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}
