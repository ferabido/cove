//! The Markdown editor's small endpoints under `/-/` (E10.11): the preview (`POST /-/preview`, the same
//! renderer as the comments) and the completion lists for `@` mentions and `#` references
//! (`GET /-/complete/mentions`, `GET /-/complete/issues`, JSON). All of them are behind the session layer
//! (the preview is CSRF-protected like every `POST`) and answer with what the viewer may see, through the
//! same services as the pages.

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use cove_auth_web::Viewer;
use cove_core::discovery::UserSearch;
use cove_core::issues::{self, IssueQuery, IssueRef, StateFilter};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, PageRequest};
use serde::{Deserialize, Serialize};

use super::markup;

const MAX_PREVIEW_BYTES: usize = 256 * 1024;
/// The most suggestions of a completion list.
const SUGGESTIONS: u32 = 8;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/preview", post(preview))
        .route("/-/complete/mentions", get(mentions))
        .route("/-/complete/issues", get(references))
}

/// `owner/name` of the query.
fn repo_of(text: &str) -> Option<RepoRef> {
    let (owner, name) = text.split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/')).then(|| RepoRef::name(owner, name))
}

#[derive(Deserialize, Default)]
struct PreviewForm {
    #[serde(default)]
    text: String,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    number: i64,
}

async fn preview(State(ctx): State<Ctx>, viewer: Viewer, body: Bytes) -> Response {
    if body.len() > MAX_PREVIEW_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<PreviewForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let rendered = markup::render(None, &form.text);
    let html = match repo_of(&form.repo) {
        Some(repo) => {
            let (owner, name) = form.repo.split_once('/').unwrap_or_default();
            let issue = (form.number > 0).then_some(form.number);
            let targets = markup::resolve(&ctx, viewer.actor(), &repo, issue, &[rendered.html()]).await;
            markup::link(rendered.html(), &targets, owner, name)
        }
        None => rendered.html().to_owned(),
    };
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
}

#[derive(Deserialize)]
struct CompleteQuery {
    #[serde(default)]
    repo: String,
    #[serde(default)]
    number: i64,
    #[serde(default)]
    q: String,
}

#[derive(Serialize)]
struct MentionItem {
    name: String,
    display: String,
}

/// People for `@`: the participants of the issue first, then users matching the text.
async fn mentions(State(ctx): State<Ctx>, viewer: Viewer, Query(query): Query<CompleteQuery>) -> Response {
    let needle = query.q.trim().to_lowercase();
    let mut items: Vec<MentionItem> = Vec::new();
    let mut add = |name: String, display: String| {
        if items.len() < SUGGESTIONS as usize && !items.iter().any(|i| i.name == name) {
            items.push(MentionItem { name, display });
        }
    };
    if query.number > 0
        && let Some(repo) = repo_of(&query.repo)
        && let Ok(people) =
            issues::list_participants(&ctx, viewer.actor(), IssueRef::new(repo, query.number)).await
    {
        for user in people {
            if user.name.to_lowercase().starts_with(&needle) {
                add(user.name, user.display_name);
            }
        }
    }
    if !needle.is_empty() {
        let search = UserSearch {
            text: Some(needle.clone()),
            ..UserSearch::default()
        };
        if let Ok(found) = cove_core::discovery::search_users(
            &ctx,
            viewer.actor(),
            search,
            PageRequest::first().with_limit(SUGGESTIONS),
        )
        .await
        {
            for user in found.items {
                add(user.name, user.display_name);
            }
        }
    }
    Json(items).into_response()
}

#[derive(Serialize)]
struct IssueItem {
    number: i64,
    title: String,
    open: bool,
}

/// Issues for `#`: by number (a prefix of it) or by the start of words of the title.
async fn references(State(ctx): State<Ctx>, viewer: Viewer, Query(query): Query<CompleteQuery>) -> Response {
    let Some(repo) = repo_of(&query.repo) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let needle = query.q.trim();
    let numeric = !needle.is_empty() && needle.bytes().all(|b| b.is_ascii_digit());
    let mut search = IssueQuery::default();
    search.repo = Some(repo);
    search.state = StateFilter::All;
    if !needle.is_empty() && !numeric {
        search.text = Some(needle.to_owned());
    }
    // By number the list is the recent issues, filtered; by title the full-text match.
    let limit = if numeric { 50 } else { SUGGESTIONS };
    let page = match issues::list_issues(
        &ctx,
        viewer.actor(),
        search,
        PageRequest::first().with_limit(limit),
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return super::repo_header::failure(&error, "/"),
    };
    let items: Vec<IssueItem> = page
        .items
        .into_iter()
        .filter(|item| !numeric || item.issue.number.to_string().starts_with(needle))
        .take(SUGGESTIONS as usize)
        .map(|item| IssueItem {
            number: item.issue.number,
            title: item.issue.title,
            open: item.issue.state == issues::IssueState::Open,
        })
        .collect();
    Json(items).into_response()
}
