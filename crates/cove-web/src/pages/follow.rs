//! Following users (E17.7): the follow and unfollow forms of a profile, and the lists of followers and of
//! followed users (`/{user}/-/followers`, `/{user}/-/following`). The services decide who may follow and what
//! a viewer sees.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::follows::{self, Person};
use cove_core::users::UserRef;
use cove_core::{Ctx, Cursor, Error, PageRequest};
use serde::Deserialize;

use super::repo_header;
use super::shell::Shell;
use crate::i18n;
use crate::render;

const PAGE_SIZE: u32 = 30;
const MAX_BODY_BYTES: usize = 8 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/-/follow", post(follow))
        .route("/{owner}/-/unfollow", post(unfollow))
        .route("/{owner}/-/followers", get(followers))
        .route("/{owner}/-/following", get(following))
}

fn local_path(target: &str) -> Option<&str> {
    (target.starts_with('/') && !target.starts_with("//") && !target.contains('\\') && target.len() <= 2000)
        .then_some(target)
}

async fn follow(state: State<Ctx>, user: SignedInUser, path: Path<String>, body: Bytes) -> Response {
    change(state, user, path, body, true).await
}

async fn unfollow(state: State<Ctx>, user: SignedInUser, path: Path<String>, body: Bytes) -> Response {
    change(state, user, path, body, false).await
}

async fn change(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    body: Bytes,
    follow: bool,
) -> Response {
    let fallback = format!("/{name}");
    let back = (body.len() <= MAX_BODY_BYTES)
        .then(|| serde_urlencoded::from_bytes::<Vec<(String, String)>>(&body).unwrap_or_default())
        .and_then(|pairs| {
            pairs
                .into_iter()
                .find(|(key, _)| key == "return_to")
                .map(|(_, v)| v)
        });
    let back = back
        .as_deref()
        .and_then(local_path)
        .map_or(fallback, str::to_owned);
    let target = UserRef::Name(name);
    let result = if follow {
        follows::follow_user(&ctx, user.actor(), target).await
    } else {
        follows::unfollow_user(&ctx, user.actor(), target).await
    };
    match result {
        Ok(_) => Redirect::to(&back).into_response(),
        Err(Error::Invalid { .. }) => Redirect::to(&back).into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

#[derive(Default, Deserialize)]
struct PageQuery {
    #[serde(default)]
    cursor: String,
}

struct PersonRow {
    name: String,
    display_name: String,
    since: String,
}

fn person(item: &Person) -> PersonRow {
    PersonRow {
        name: item.name.clone(),
        display_name: item.display_name.clone(),
        since: i18n::ago(item.since.as_unix_millis() / 1000),
    }
}

#[derive(Template)]
#[template(path = "pages/profile/people.html")]
struct PeoplePage {
    shell: Shell,
    user: String,
    /// `followers` or `following`.
    kind: &'static str,
    people: Vec<PersonRow>,
    next_url: Option<String>,
}

fn request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

async fn list(
    ctx: Ctx,
    viewer: Viewer,
    name: String,
    query: PageQuery,
    uri: axum::http::Uri,
    followers: bool,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let target = UserRef::Name(name.clone());
    let fetch = |page: PageRequest| async {
        if followers {
            follows::list_followers(&ctx, viewer.actor(), target.clone(), page).await
        } else {
            follows::list_following(&ctx, viewer.actor(), target.clone(), page).await
        }
    };
    let mut result = fetch(request(&query.cursor)).await;
    if matches!(result, Err(Error::Invalid { .. })) {
        result = fetch(request("")).await;
    }
    let page = match result {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let kind = if followers { "followers" } else { "following" };
    let next_url = page.next_cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("/{name}/-/{kind}?{query}")
    });
    render(&PeoplePage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        user: name,
        kind,
        people: page.items.iter().map(person).collect(),
        next_url,
    })
}

async fn followers(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(name): Path<String>,
    Query(query): Query<PageQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    list(ctx, viewer, name, query, uri, true).await
}

async fn following(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(name): Path<String>,
    Query(query): Query<PageQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    list(ctx, viewer, name, query, uri, false).await
}
