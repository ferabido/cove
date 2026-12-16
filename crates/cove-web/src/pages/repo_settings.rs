//! The features of a repository (E05.22): `GET|POST /{owner}/{repo}/settings/features`. Whoever administers
//! the repository switches the units (issues, pull requests, releases, wiki) and the template flag and picks
//! the merge styles of its pull requests. The size limit is shown, and changed by instance administrators in
//! the administration area. The page calls the services and holds no rules.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::pulls::{self, MergeSettings, MergeStyle};
use cove_core::repos::{self, UpdateRepositoryFeatures};
use cove_core::{Ctx, Error};
use serde::Deserialize;

use super::repo_header::{self, FormErrors, RepoHeader, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

const MAX_BODY_BYTES: usize = 8 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/settings/features", get(show).post(save))
}

struct StyleRow {
    name: &'static str,
    label: String,
    allowed: bool,
    default: bool,
}

#[derive(Template)]
#[template(path = "pages/repos/features.html")]
struct FeaturesPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    issues: bool,
    pulls: bool,
    releases: bool,
    wiki: bool,
    template: bool,
    size_limit_mb: u64,
    styles: Vec<StyleRow>,
}

#[derive(Default, Deserialize)]
struct Notice {
    #[serde(default)]
    saved: String,
}

fn styles(settings: &MergeSettings) -> Vec<StyleRow> {
    MergeStyle::ALL
        .into_iter()
        .map(|style| StyleRow {
            name: style.as_str(),
            label: i18n::t(match style {
                MergeStyle::Merge => "features.style_merge",
                MergeStyle::Squash => "features.style_squash",
                MergeStyle::Rebase => "features.style_rebase",
                MergeStyle::FastForwardOnly => "features.style_fast_forward_only",
            })
            .into_owned(),
            allowed: settings.allowed.contains(&style),
            default: settings.default_style == style,
        })
        .collect()
}

struct Values {
    issues: bool,
    pulls: bool,
    releases: bool,
    wiki: bool,
    template: bool,
    allowed: Vec<MergeStyle>,
    default: Option<MergeStyle>,
}

impl Values {
    /// The checkboxes of the form: a box that is absent is off.
    fn parse(body: &[u8]) -> Option<Values> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(body).ok()?;
        let on = |name: &str| pairs.iter().any(|(k, v)| k == name && v == "1");
        let allowed = pairs
            .iter()
            .filter(|(k, _)| k == "style")
            .filter_map(|(_, v)| MergeStyle::parse(v))
            .collect();
        let default = pairs
            .iter()
            .find(|(k, _)| k == "default_style")
            .and_then(|(_, v)| MergeStyle::parse(v));
        Some(Values {
            issues: on("issues"),
            pulls: on("pulls"),
            releases: on("releases"),
            wiki: on("wiki"),
            template: on("template"),
            allowed,
            default,
        })
    }
}

async fn page(
    ctx: &Ctx,
    user: &SignedInUser,
    owner: &str,
    name: &str,
    saved: bool,
    errors: FormErrors,
    form: Option<Values>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/features");
    let header = match repo_header::load(ctx, user.viewer(), owner, name, "settings", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.can_admin {
        return StatusCode::FORBIDDEN.into_response();
    }
    let features = match repos::get_repository_features(ctx, user.actor(), header.repo_ref()).await {
        Ok(features) => features,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let merge = pulls::get_merge_settings(ctx, user.actor(), header.repo_ref())
        .await
        .unwrap_or(MergeSettings {
            allowed: MergeStyle::ALL.to_vec(),
            default_style: MergeStyle::Merge,
        });
    let refused = errors.any();
    let (issues, pulls_on, releases, wiki, template, merge) = match form {
        Some(v) => (
            v.issues,
            v.pulls,
            v.releases,
            v.wiki,
            v.template,
            MergeSettings {
                default_style: v.default.unwrap_or(merge.default_style),
                allowed: v.allowed,
            },
        ),
        None => (
            features.issues_enabled,
            features.pull_requests_enabled,
            features.releases_enabled,
            features.wiki_enabled,
            features.is_template,
            merge,
        ),
    };
    unprocessable(
        render(&FeaturesPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "features",
            saved,
            errors,
            issues,
            pulls: pulls_on,
            releases,
            wiki,
            template,
            size_limit_mb: features.size_limit_mb,
            styles: styles(&merge),
        }),
        refused,
    )
}

async fn show(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(notice): Query<Notice>,
) -> Response {
    page(
        &ctx,
        &user,
        &owner,
        &name,
        !notice.saved.is_empty(),
        FormErrors::default(),
        None,
    )
    .await
}

async fn save(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(values) = Values::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let repo = cove_core::repos::RepoRef::name(&owner, &name);
    let default = values.default.unwrap_or(MergeStyle::Merge);
    // The merge settings first when the unit is on: they are checked together, and nothing is saved when
    // they are wrong.
    let merge = MergeSettings {
        allowed: values.allowed.clone(),
        default_style: default,
    };
    let result: Result<(), Error> = async {
        // Wrong merge settings change nothing at all: check them before the units are switched.
        if values.pulls && values.allowed.is_empty() {
            return Err(Error::invalid("allowed", cove_core::codes::REQUIRED));
        }
        if values.pulls && !values.allowed.contains(&default) {
            return Err(Error::invalid("default_style", cove_core::codes::INVALID));
        }
        repos::update_repository_features(
            &ctx,
            user.actor(),
            repo.clone(),
            UpdateRepositoryFeatures {
                issues_enabled: Some(values.issues),
                pull_requests_enabled: Some(values.pulls),
                releases_enabled: Some(values.releases),
                wiki_enabled: Some(values.wiki),
                is_template: Some(values.template),
                size_limit_mb: None,
            },
        )
        .await?;
        // The merge settings belong to the pull requests unit; while it is off they stay as they are.
        if values.pulls {
            pulls::set_merge_settings(&ctx, user.actor(), repo.clone(), merge).await?;
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => Redirect::to(&format!("/{owner}/{name}/settings/features?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => {
            repo_header::failure(&error, &format!("/{owner}/{name}/settings/features"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "style");
            page(&ctx, &user, &owner, &name, false, errors, Some(values)).await
        }
    }
}
