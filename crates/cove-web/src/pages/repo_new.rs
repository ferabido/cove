//! The new repository form `/repo/new` (E08.5) on the repository service: owner (the user or an
//! organization they own), name, description, visibility, default branch and the initialization options
//! (README, `.gitignore` templates, license; E07.30), which make the first commit. Field errors come from the
//! service's codes. A created repository leads back to the dashboard, which announces it.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::code_write::{self, RepositoryInit};
use cove_core::orgs::{self, OrganizationQuery};
use cove_core::repos::{CreateRepository, DEFAULT_BRANCH, Visibility};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error, PageRequest, codes};

use super::shell::Shell;
use crate::i18n;
use crate::render;

/// The most organizations offered as owners.
const MAX_OWNERS: u32 = 100;
const MAX_BODY_BYTES: usize = 32 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/repo/new", get(page).post(submit))
}

pub(super) struct OwnerOption {
    pub(super) name: String,
    pub(super) organization: bool,
}

#[derive(Default)]
struct Errors {
    owner: Option<String>,
    name: Option<String>,
    description: Option<String>,
    default_branch: Option<String>,
    gitignore: Option<String>,
    license: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/repos/new.html")]
struct NewRepositoryPage {
    shell: Shell,
    owners: Vec<OwnerOption>,
    selected_owner: String,
    name: String,
    description: String,
    /// `private`, `internal` or `public`.
    visibility: &'static str,
    default_branch: String,
    /// The initialization options (E07.30).
    readme: bool,
    templates: code_write::InitTemplates,
    gitignore: Vec<String>,
    license: String,
    errors: Errors,
    general_error: Option<String>,
}

/// What the form posts. `gitignore` may repeat, so the body is read as pairs.
#[derive(Default)]
struct NewRepositoryForm {
    owner: String,
    name: String,
    description: String,
    visibility: String,
    default_branch: String,
    readme: bool,
    gitignore: Vec<String>,
    license: String,
}

impl NewRepositoryForm {
    fn parse(body: &[u8]) -> Option<NewRepositoryForm> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(body).ok()?;
        let mut form = NewRepositoryForm::default();
        for (key, value) in pairs {
            match key.as_str() {
                "owner" => form.owner = value,
                "name" => form.name = value,
                "description" => form.description = value,
                "visibility" => form.visibility = value,
                "default_branch" => form.default_branch = value,
                "readme" => form.readme = !value.is_empty() && value != "0",
                "gitignore" if !value.trim().is_empty() => form.gitignore.push(value.trim().to_owned()),
                "license" => form.license = value.trim().to_owned(),
                _ => {}
            }
        }
        Some(form)
    }
}

/// The owners the user may create repositories for: themself first, then the organizations they own.
pub(super) async fn owners(ctx: &Ctx, user: &SignedInUser, own_name: &str) -> Vec<OwnerOption> {
    let mut owners = vec![OwnerOption {
        name: own_name.to_owned(),
        organization: false,
    }];
    let query = OrganizationQuery {
        mine: true,
        ..Default::default()
    };
    match orgs::list_organizations(
        ctx,
        user.actor(),
        query,
        PageRequest::first().with_limit(MAX_OWNERS),
    )
    .await
    {
        Ok(page) => owners.extend(
            page.items
                .into_iter()
                .filter(|org| org.is_owner)
                .map(|org| OwnerOption {
                    name: org.name,
                    organization: true,
                }),
        ),
        Err(error) => tracing::warn!(%error, "the organizations of the user could not be listed"),
    }
    owners
}

async fn page(State(ctx): State<Ctx>, user: SignedInUser, OriginalUri(uri): OriginalUri) -> Response {
    let shell = Shell::new(
        &ctx,
        user.viewer(),
        uri.path_and_query().map_or("/repo/new", |p| p.as_str()),
        "",
    )
    .await
    .narrow();
    let own = shell.user.as_ref().map(|u| u.name.clone()).unwrap_or_default();
    render(&NewRepositoryPage {
        owners: owners(&ctx, &user, &own).await,
        selected_owner: own,
        shell,
        name: String::new(),
        description: String::new(),
        visibility: "private",
        default_branch: DEFAULT_BRANCH.to_owned(),
        readme: false,
        templates: code_write::init_templates(),
        gitignore: Vec::new(),
        license: String::new(),
        errors: Errors::default(),
        general_error: None,
    })
}

async fn submit(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(form) = NewRepositoryForm::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let locale = crate::i18n::current();
    let visibility = match form.visibility.as_str() {
        "public" => Visibility::Public,
        "internal" => Visibility::Internal,
        _ => Visibility::Private,
    };
    let owner = form.owner.trim().to_owned();
    let input = CreateRepository {
        owner: (!owner.is_empty()).then(|| UserRef::Name(owner.clone())),
        name: form.name.trim().to_owned(),
        description: Some(form.description.clone()).filter(|d| !d.trim().is_empty()),
        visibility,
        default_branch: Some(form.default_branch.trim().to_owned()).filter(|b| !b.is_empty()),
        ..Default::default()
    };
    let mut errors = Errors::default();
    let mut general = None;
    let init = RepositoryInit {
        readme: form.readme,
        gitignore: form.gitignore.clone(),
        license: Some(form.license.clone()).filter(|l| !l.is_empty()),
    };
    match code_write::create_initialized_repository(&ctx, user.actor(), input, init).await {
        Ok(repo) => {
            let query =
                serde_urlencoded::to_string([("created", repo.full_name.as_str())]).unwrap_or_default();
            return Redirect::to(&format!("/?{query}")).into_response();
        }
        Err(Error::Invalid { fields }) => {
            for field in fields {
                let text = Some(i18n::error_text(locale, field.code));
                match field.field.as_ref() {
                    "owner" => errors.owner = text,
                    "name" => errors.name = text,
                    "description" => errors.description = text,
                    "default_branch" => errors.default_branch = text,
                    "license" => errors.license = text,
                    name if name.starts_with("gitignore") => errors.gitignore = text,
                    _ => general = text,
                }
            }
        }
        Err(Error::Conflict { code }) if code == codes::NAME_TAKEN => {
            errors.name = Some(i18n::error_text(locale, code));
        }
        Err(other) => general = Some(i18n::error_message(locale, &other)),
    }
    let shell = Shell::new(&ctx, user.viewer(), "/repo/new", "").await.narrow();
    let own = shell.user.as_ref().map(|u| u.name.clone()).unwrap_or_default();
    let mut response = render(&NewRepositoryPage {
        owners: owners(&ctx, &user, &own).await,
        selected_owner: if owner.is_empty() { own } else { owner },
        shell,
        name: form.name,
        description: form.description,
        visibility: match visibility {
            Visibility::Public => "public",
            Visibility::Internal => "internal",
            Visibility::Private => "private",
        },
        default_branch: form.default_branch,
        readme: form.readme,
        templates: code_write::init_templates(),
        gitignore: form.gitignore,
        license: form.license,
        errors,
        general_error: general,
    });
    *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    response
}
