//! The general settings of a repository (E05.20): `/{owner}/{repo}/settings` (description, website, default
//! branch) and the danger zone `/{owner}/{repo}/settings/danger` (rename, visibility with a confirmation page,
//! transfer, archive, delete). Every action calls the service its MCP tool calls; the pages hold no rule.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::repos::{
    self, Audience, ChangeVisibility, RepoRef, StartTransfer, TransferStarted, UpdateRepository, Visibility,
};
use cove_core::topics;
use cove_core::users::UserRef;
use cove_core::{Ctx, Error};
use serde::Deserialize;

use super::form::{Fields, MAX_BODY_BYTES};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/settings", get(general).post(general_save))
        .route("/{owner}/{repo}/settings/topics", post(topics_save))
        .route("/{owner}/{repo}/settings/danger", get(danger))
        .route("/{owner}/{repo}/settings/danger/rename", post(rename))
        .route("/{owner}/{repo}/settings/danger/visibility", post(visibility))
        .route("/{owner}/{repo}/settings/danger/transfer", post(transfer))
        .route(
            "/{owner}/{repo}/settings/danger/transfer/cancel",
            post(transfer_cancel),
        )
        .route("/{owner}/{repo}/settings/danger/archive", post(archive))
        .route("/{owner}/{repo}/settings/danger/unarchive", post(unarchive))
        .route("/{owner}/{repo}/settings/danger/delete", post(delete))
}

#[derive(Default, Deserialize)]
struct Notice {
    #[serde(default)]
    saved: String,
}

// ---------------------------------------------------------------------------------------------------
// General

#[derive(Template)]
#[template(path = "pages/repo_settings/general.html")]
struct GeneralPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    description: String,
    website: String,
    default_branch: String,
    /// The topics, separated by spaces.
    topics: String,
}

#[allow(clippy::too_many_arguments)]
async fn general_page(
    ctx: &Ctx,
    user: &SignedInUser,
    owner: &str,
    name: &str,
    saved: bool,
    errors: FormErrors,
    form: Option<(String, String, String)>,
    topics_form: Option<String>,
) -> Response {
    let path = format!("/{owner}/{name}/settings");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let current = match repos::get_repository(ctx, user.actor(), header.repo_ref()).await {
        Ok(repo) => repo,
        Err(error) => return failure(&error, &path),
    };
    let (description, website, default_branch) =
        form.unwrap_or((current.description, current.website, current.default_branch));
    let topics = match topics_form {
        Some(text) => text,
        None => topics::list_repository_topics(ctx, user.actor(), header.repo_ref())
            .await
            .unwrap_or_default()
            .join(" "),
    };
    let refused = errors.any();
    unprocessable(
        render(&GeneralPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "general",
            saved,
            errors,
            description,
            website,
            default_branch,
            topics,
        }),
        refused,
    )
}

async fn general(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(notice): Query<Notice>,
) -> Response {
    general_page(
        &ctx,
        &user,
        &owner,
        &name,
        !notice.saved.is_empty(),
        FormErrors::default(),
        None,
        None,
    )
    .await
}

async fn general_save(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (description, website, branch) = (
        fields.get("description").to_owned(),
        fields.get("website").to_owned(),
        fields.get("default_branch").to_owned(),
    );
    let mut update = UpdateRepository::of(RepoRef::name(&owner, &name));
    update.description = Some(description.clone());
    update.website = Some(website.clone());
    update.default_branch = (!branch.is_empty()).then(|| branch.clone());
    match repos::update_repository(&ctx, user.actor(), update).await {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => {
            failure(&error, &format!("/{owner}/{name}/settings"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            general_page(
                &ctx,
                &user,
                &owner,
                &name,
                false,
                errors,
                Some((description, website, branch)),
                None,
            )
            .await
        }
    }
}

async fn topics_save(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let text = fields.get("topics").to_owned();
    let list: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();
    match topics::set_repository_topics(&ctx, user.actor(), RepoRef::name(&owner, &name), list).await {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => {
            failure(&error, &format!("/{owner}/{name}/settings"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            general_page(&ctx, &user, &owner, &name, false, errors, None, Some(text)).await
        }
    }
}

fn parse(body: &Bytes) -> Option<Fields> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    Fields::parse(body)
}

// ---------------------------------------------------------------------------------------------------
// Danger zone

struct PendingTransfer {
    recipient: String,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/danger.html")]
struct DangerPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    /// The error of one action: the section's id and its text.
    section_error: Option<(&'static str, String)>,
    visibility: &'static str,
    archived: bool,
    pending: Option<PendingTransfer>,
    new_name: String,
    new_owner: String,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/visibility_confirm.html")]
struct VisibilityConfirm {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    from: String,
    to: String,
    to_value: &'static str,
    gains_anonymous: bool,
    gains_signed_in: bool,
    loses_anonymous: bool,
    loses_signed_in: bool,
    tokens: i64,
    confirm: String,
}

/// What a refused action on the danger page shows again.
#[derive(Default)]
struct Refused {
    section: &'static str,
    text: String,
    new_name: String,
    new_owner: String,
}

async fn danger_page(
    ctx: &Ctx,
    user: &SignedInUser,
    owner: &str,
    name: &str,
    saved: bool,
    refused: Option<Refused>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/danger");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let current = match repos::get_repository(ctx, user.actor(), header.repo_ref()).await {
        Ok(repo) => repo,
        Err(error) => return failure(&error, &path),
    };
    let pending = repos::get_transfer(ctx, user.actor(), header.repo_ref())
        .await
        .ok()
        .flatten()
        .map(|transfer| PendingTransfer {
            recipient: transfer.recipient.name,
        });
    let was_refused = refused.is_some();
    let refused = refused.unwrap_or_default();
    unprocessable(
        render(&DangerPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "danger",
            saved,
            errors: FormErrors::default(),
            section_error: was_refused.then_some((refused.section, refused.text)),
            visibility: visibility_value(current.visibility),
            archived: current.archived,
            pending,
            new_name: refused.new_name,
            new_owner: refused.new_owner,
        }),
        was_refused,
    )
}

fn visibility_value(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Public => "public",
        Visibility::Internal => "internal",
        Visibility::Private => "private",
    }
}

fn parse_visibility(text: &str) -> Option<Visibility> {
    match text {
        "public" => Some(Visibility::Public),
        "internal" => Some(Visibility::Internal),
        "private" => Some(Visibility::Private),
        _ => None,
    }
}

fn visibility_label(visibility: Visibility) -> String {
    i18n::t(match visibility {
        Visibility::Public => "repo.visibility_public",
        Visibility::Internal => "repo.visibility_internal",
        Visibility::Private => "repo.visibility_private",
    })
    .into_owned()
}

async fn danger(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(notice): Query<Notice>,
) -> Response {
    danger_page(&ctx, &user, &owner, &name, !notice.saved.is_empty(), None).await
}

/// The way back from an action: the page with what it refused, or the failure of the repository itself.
async fn refused(
    ctx: &Ctx,
    user: &SignedInUser,
    owner: &str,
    name: &str,
    section: &'static str,
    error: &Error,
    keep: (String, String),
) -> Response {
    if matches!(error, Error::NotFound | Error::Forbidden | Error::Unauthenticated) {
        return failure(error, &format!("/{owner}/{name}/settings/danger"));
    }
    let errors = FormErrors::from_error(i18n::current(), error, "name");
    let text = ["name", "new_owner", "confirm"]
        .iter()
        .find_map(|field| errors.get(field).cloned())
        .or(errors.general)
        .unwrap_or_else(|| i18n::error_message(i18n::current(), error));
    danger_page(
        ctx,
        user,
        owner,
        name,
        false,
        Some(Refused {
            section,
            text,
            new_name: keep.0,
            new_owner: keep.1,
        }),
    )
    .await
}

async fn rename(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let new_name = fields.get("name").to_owned();
    let mut update = UpdateRepository::of(RepoRef::name(&owner, &name));
    update.name = Some(new_name.clone());
    match repos::update_repository(&ctx, user.actor(), update).await {
        Ok(repo) => Redirect::to(&format!(
            "/{}/{}/settings/danger?saved=1",
            repo.owner.name, repo.name
        ))
        .into_response(),
        Err(error) => {
            refused(
                &ctx,
                &user,
                &owner,
                &name,
                "rename",
                &error,
                (new_name, String::new()),
            )
            .await
        }
    }
}

async fn visibility(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(target) = parse_visibility(fields.get("visibility")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let repo = RepoRef::name(&owner, &name);
    let back = format!("/{owner}/{name}/settings/danger");
    // The second step carries the confirmation of the preview; the first step shows the preview.
    if !fields.get("confirm").is_empty() {
        let input = ChangeVisibility {
            repo,
            visibility: target,
            confirm: fields.get("confirm").to_owned(),
        };
        return match repos::change_visibility(&ctx, user.actor(), input).await {
            Ok(_) => Redirect::to(&format!("{back}?saved=1")).into_response(),
            Err(error) => {
                refused(
                    &ctx,
                    &user,
                    &owner,
                    &name,
                    "visibility",
                    &error,
                    Default::default(),
                )
                .await
            }
        };
    }
    let preview = match repos::preview_visibility_change(&ctx, user.actor(), repo, target).await {
        Ok(preview) => preview,
        Err(error) => {
            return refused(
                &ctx,
                &user,
                &owner,
                &name,
                "visibility",
                &error,
                Default::default(),
            )
            .await;
        }
    };
    if preview.confirm.is_empty() {
        return Redirect::to(&back).into_response();
    }
    let header = match settings_header(&ctx, user.viewer(), &owner, &name, &back).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    render(&VisibilityConfirm {
        shell: Shell::new(&ctx, user.viewer(), &back, "dashboard").await,
        repo: header,
        section: "danger",
        saved: false,
        errors: FormErrors::default(),
        from: visibility_label(preview.from),
        to: visibility_label(preview.to),
        to_value: visibility_value(preview.to),
        gains_anonymous: preview.gains_read.contains(&Audience::Anonymous),
        gains_signed_in: preview.gains_read.contains(&Audience::SignedInUsers),
        loses_anonymous: preview.loses_read.contains(&Audience::Anonymous),
        loses_signed_in: preview.loses_read.contains(&Audience::SignedInUsers),
        tokens: i64::try_from(preview.tokens_losing_access).unwrap_or(i64::MAX),
        confirm: preview.confirm,
    })
}

async fn transfer(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let new_owner = fields.get("new_owner").to_owned();
    let input = StartTransfer {
        repo: RepoRef::name(&owner, &name),
        new_owner: UserRef::Name(new_owner.clone()),
    };
    match repos::start_transfer(&ctx, user.actor(), input).await {
        Ok(TransferStarted::Completed { repository }) => Redirect::to(&format!(
            "/{}/{}/settings/danger?saved=1",
            repository.owner.name, repository.name
        ))
        .into_response(),
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/danger?saved=1")).into_response(),
        Err(error) => {
            refused(
                &ctx,
                &user,
                &owner,
                &name,
                "transfer",
                &error,
                (String::new(), new_owner),
            )
            .await
        }
    }
}

async fn transfer_cancel(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    match repos::cancel_transfer(&ctx, user.actor(), RepoRef::name(&owner, &name)).await {
        Ok(()) => Redirect::to(&format!("/{owner}/{name}/settings/danger?saved=1")).into_response(),
        Err(error) => refused(&ctx, &user, &owner, &name, "transfer", &error, Default::default()).await,
    }
}

async fn archive(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    change_archive(&ctx, &user, &owner, &name, true).await
}

async fn unarchive(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    change_archive(&ctx, &user, &owner, &name, false).await
}

async fn change_archive(ctx: &Ctx, user: &SignedInUser, owner: &str, name: &str, archive: bool) -> Response {
    let repo = RepoRef::name(owner, name);
    let result = if archive {
        repos::archive_repository(ctx, user.actor(), repo).await
    } else {
        repos::unarchive_repository(ctx, user.actor(), repo).await
    };
    match result {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/danger?saved=1")).into_response(),
        Err(error) => refused(ctx, user, owner, name, "archive", &error, Default::default()).await,
    }
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Typing the full name is the confirmation the page asks for; the service decides who may delete.
    if fields.get("confirm") != format!("{owner}/{name}") {
        let error = Error::invalid("confirm", cove_core::codes::INCORRECT);
        return refused(&ctx, &user, &owner, &name, "delete", &error, Default::default()).await;
    }
    match repos::delete_repository(&ctx, user.actor(), RepoRef::name(&owner, &name)).await {
        Ok(()) => Redirect::to(&format!("/?deleted={owner}/{name}")).into_response(),
        Err(error) => refused(&ctx, &user, &owner, &name, "delete", &error, Default::default()).await,
    }
}
