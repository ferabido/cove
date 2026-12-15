//! Stars (E13.6): the star and unstar forms of the repository header, the stargazers of a repository
//! (`/{owner}/{repo}/stargazers`) and the starred repositories of a user (`/{user}/-/stars`; there is no
//! profile page yet, so this is where a user's stars live).
//!
//! The forms are plain `POST`s that redirect back to the page the button was on; the services decide who
//! may star and which stars a viewer sees.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::repos::{RepoRef, Visibility};
use cove_core::stars::{self, Stargazer, StarredRepository};
use cove_core::users::UserRef;
use cove_core::{Ctx, Cursor, PageRequest};
use serde::Deserialize;

use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n;
use crate::render;

/// Entries per page.
const PAGE_SIZE: u32 = 30;
const MAX_BODY_BYTES: usize = 8 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/star", post(star))
        .route("/{owner}/{repo}/unstar", post(unstar))
        .route("/{owner}/{repo}/stargazers", get(stargazers))
        .route("/{owner}/-/stars", get(starred))
}

fn cursor_request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

/// `base?cursor=...` for the next page.
fn next_link(base: &str, cursor: Option<Cursor>) -> Option<String> {
    cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("{base}?{query}")
    })
}

/// A place on this site the form may lead back to: a path, never another host.
fn local_path(target: &str) -> Option<&str> {
    (target.starts_with('/') && !target.starts_with("//") && !target.contains('\\') && target.len() <= 2000)
        .then_some(target)
}

// ---------------------------------------------------------------------------------------------------
// The forms

async fn star(state: State<Ctx>, user: SignedInUser, path: Path<(String, String)>, body: Bytes) -> Response {
    change(state, user, path, body, true).await
}

async fn unstar(
    state: State<Ctx>,
    user: SignedInUser,
    path: Path<(String, String)>,
    body: Bytes,
) -> Response {
    change(state, user, path, body, false).await
}

async fn change(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
    star: bool,
) -> Response {
    let fallback = format!("/{owner}/{name}/stargazers");
    let back = if body.len() <= MAX_BODY_BYTES {
        serde_urlencoded::from_bytes::<Vec<(String, String)>>(&body)
            .unwrap_or_default()
            .into_iter()
            .find(|(key, _)| key == "return_to")
            .map(|(_, value)| value)
    } else {
        None
    };
    let back = back
        .as_deref()
        .and_then(local_path)
        .map_or(fallback, str::to_owned);
    let repo = RepoRef::name(owner, name);
    let result = if star {
        stars::star_repository(&ctx, user.actor(), repo).await
    } else {
        stars::unstar_repository(&ctx, user.actor(), repo).await
    };
    match result {
        Ok(_) => Redirect::to(&back).into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

// ---------------------------------------------------------------------------------------------------
// Stargazers

#[derive(Default, Deserialize)]
struct PageQuery {
    #[serde(default)]
    cursor: String,
}

struct PersonRow {
    name: String,
    display_name: String,
    stars_url: String,
    when: String,
}

fn person(item: &Stargazer) -> PersonRow {
    PersonRow {
        name: item.name.clone(),
        display_name: item.display_name.clone(),
        stars_url: format!("/{}/-/stars", item.name),
        when: i18n::ago(item.starred_at.as_unix_millis() / 1000),
    }
}

#[derive(Template)]
#[template(path = "pages/stars/stargazers.html")]
struct StargazersPage {
    shell: Shell,
    repo: RepoHeader,
    people: Vec<PersonRow>,
    next_url: Option<String>,
}

async fn stargazers(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let page = match stars::list_stargazers(
        &ctx,
        viewer.actor(),
        header.repo_ref(),
        cursor_request(&query.cursor),
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let next_url = next_link(&header.path("/stargazers"), page.next_cursor);
    render(&StargazersPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        people: page.items.iter().map(person).collect(),
        next_url,
        repo: header,
    })
}

// ---------------------------------------------------------------------------------------------------
// Starred repositories of a user

struct StarredRow {
    owner: String,
    name: String,
    description: String,
    visibility_label: String,
    private: bool,
    stars: i64,
    when: String,
}

fn starred_row(item: &StarredRepository) -> StarredRow {
    let repo = &item.repository;
    let (label, private) = match repo.visibility {
        Visibility::Public => ("repo.visibility_public", false),
        Visibility::Internal => ("repo.visibility_internal", false),
        Visibility::Private => ("repo.visibility_private", true),
    };
    StarredRow {
        owner: repo.owner.name.clone(),
        name: repo.name.clone(),
        description: repo.description.clone(),
        visibility_label: i18n::t(label).into_owned(),
        private,
        stars: i64::try_from(repo.star_count).unwrap_or(i64::MAX),
        when: i18n::ago(item.starred_at.as_unix_millis() / 1000),
    }
}

#[derive(Template)]
#[template(path = "pages/stars/starred.html")]
struct StarredPage {
    shell: Shell,
    user: String,
    own: bool,
    repos: Vec<StarredRow>,
    next_url: Option<String>,
}

async fn starred(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(owner): Path<String>,
    Query(query): Query<PageQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let shell = Shell::new(&ctx, &viewer, &path, "").await;
    let page = match stars::list_starred_repositories(
        &ctx,
        viewer.actor(),
        UserRef::Name(owner.clone()),
        cursor_request(&query.cursor),
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let own = shell
        .user
        .as_ref()
        .is_some_and(|user| user.name.eq_ignore_ascii_case(&owner));
    let next_url = next_link(&format!("/{owner}/-/stars"), page.next_cursor);
    render(&StarredPage {
        shell,
        user: owner,
        own,
        repos: page.items.iter().map(starred_row).collect(),
        next_url,
    })
}
