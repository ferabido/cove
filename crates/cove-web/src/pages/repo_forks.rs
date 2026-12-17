//! Forks (E05.20): the fork form `/{owner}/{repo}/fork` (the new owner is the user or one of their
//! organizations, the name defaults to the repository's) and the list of forks `/{owner}/{repo}/forks`. The
//! header of a repository page carries the button and the link; `repos::fork_repository` decides.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::orgs::{self, OrganizationQuery};
use cove_core::repos::{self, ForkRepository, RepoRef, Repository, Visibility};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error, PageRequest};

use super::form::{Fields, ListQuery, MAX_BODY_BYTES, next_link, page_request};
use super::repo_header::{self, FormErrors, RepoHeader, failure, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/fork", get(form).post(create_fork))
        .route("/{owner}/{repo}/forks", get(list))
}

pub(super) struct OwnerOption {
    pub(super) name: String,
    pub(super) selected: bool,
}

#[derive(Template)]
#[template(path = "pages/repos/fork.html")]
struct ForkPage {
    shell: Shell,
    repo: RepoHeader,
    errors: FormErrors,
    owners: Vec<OwnerOption>,
    name: String,
}

pub(super) async fn owners(ctx: &Ctx, user: &SignedInUser, chosen: &str) -> Vec<OwnerOption> {
    let me = match &user.viewer().user_id() {
        Some(_) => Shell::new(ctx, user.viewer(), "/", "").await.user.map(|u| u.name),
        None => None,
    };
    let mut names: Vec<String> = me.into_iter().collect();
    if let Ok(page) = orgs::list_organizations(
        ctx,
        user.actor(),
        OrganizationQuery {
            name_prefix: None,
            mine: true,
        },
        PageRequest::first().with_limit(100),
    )
    .await
    {
        names.extend(page.items.into_iter().map(|org| org.name));
    }
    names
        .into_iter()
        .enumerate()
        .map(|(index, name)| OwnerOption {
            selected: if chosen.is_empty() {
                index == 0
            } else {
                name == chosen
            },
            name,
        })
        .collect()
}

async fn page(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    errors: FormErrors,
    keep: (String, String),
) -> Response {
    let path = format!("/{owner}/{name}/fork");
    let header = match repo_header::load(ctx, user.viewer(), owner, name, "code", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let refused = errors.any();
    let new_name = if keep.1.is_empty() {
        name.to_owned()
    } else {
        keep.1
    };
    unprocessable(
        render(&ForkPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            errors,
            owners: owners(ctx, user, &keep.0).await,
            name: new_name,
        }),
        refused,
    )
}

async fn form(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    page(
        &ctx,
        &user,
        (&owner, &name),
        FormErrors::default(),
        Default::default(),
    )
    .await
}

async fn create_fork(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let fields = match (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(&body))
        .flatten()
    {
        Some(fields) => fields,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };
    let (new_owner, new_name) = (fields.get("owner").to_owned(), fields.get("name").to_owned());
    let input = ForkRepository {
        repo: RepoRef::name(&owner, &name),
        owner: (!new_owner.is_empty()).then(|| UserRef::Name(new_owner.clone())),
        name: (!new_name.is_empty()).then(|| new_name.clone()),
    };
    match repos::fork_repository(&ctx, user.actor(), input).await {
        Ok(forked) => Redirect::to(&format!("/{}/{}", forked.owner.name, forked.name)).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => {
            failure(&error, &format!("/{owner}/{name}/fork"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            page(&ctx, &user, (&owner, &name), errors, (new_owner, new_name)).await
        }
    }
}

struct ForkRow {
    owner: String,
    name: String,
    description: String,
    private: bool,
    updated: String,
}

fn fork_row(repo: &Repository) -> ForkRow {
    ForkRow {
        owner: repo.owner.name.clone(),
        name: repo.name.clone(),
        description: repo.description.clone(),
        private: repo.visibility == Visibility::Private,
        updated: i18n::ago(repo.updated_at.as_unix_millis() / 1000),
    }
}

#[derive(Template)]
#[template(path = "pages/repos/forks.html")]
struct ForksPage {
    shell: Shell,
    repo: RepoHeader,
    rows: Vec<ForkRow>,
    next_url: Option<String>,
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let list = match repos::list_forks(
        &ctx,
        viewer.actor(),
        header.repo_ref(),
        page_request(&query.cursor),
    )
    .await
    {
        Ok(list) => list,
        Err(error) => return failure(&error, &path),
    };
    render(&ForksPage {
        shell: Shell::new(&ctx, &viewer, &path, "dashboard").await,
        rows: list.items.iter().map(fork_row).collect(),
        next_url: next_link(&format!("/{owner}/{name}/forks"), list.next_cursor),
        repo: header,
    })
}
