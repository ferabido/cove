//! The activity feed of the signed-in user (E17.5): `/-/activity`, the dashboard of what happened in
//! their repositories, in those they watch and what they did themself. The rows are shared with the
//! profile's activity tab (`profile_tabs`). The service decides who sees which action (`cove_core::activity`).

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::activity::{self, Activity, ActivityFilter, ActivityKind};
use cove_core::{Ctx, Cursor, Error, PageRequest};
use serde::Deserialize;

use super::repo_header;
use super::shell::{Shell, sign_in_url};
use crate::i18n;
use crate::render;

/// Entries per page.
pub(super) const PAGE_SIZE: u32 = 30;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/-/activity", get(dashboard))
}

/// The issue or pull request of an action.
pub(super) struct ThreadLink {
    pub(super) url: String,
    pub(super) number: i64,
    pub(super) title: String,
}

/// One action as the list shows it.
pub(super) struct ActivityRow {
    pub(super) kind: &'static str,
    pub(super) icon: &'static str,
    pub(super) actor: String,
    pub(super) verb: String,
    pub(super) repository: String,
    /// "in" is shown between the object and the repository.
    pub(super) in_repository: bool,
    pub(super) thread: Option<ThreadLink>,
    pub(super) ref_name: Option<String>,
    pub(super) when: String,
}

fn icon(kind: ActivityKind) -> &'static str {
    use ActivityKind as K;
    match kind {
        K::RepositoryCreated => "book-marked",
        K::RepositoryForked => "git-fork",
        K::Push => "git-commit-horizontal",
        K::BranchCreated | K::BranchDeleted => "git-branch",
        K::TagCreated | K::TagDeleted => "tag",
        K::IssueOpened | K::IssueClosed | K::IssueReopened => "circle-dot",
        K::IssueCommented | K::PullCommented | K::PullReviewed => "message-square",
        K::PullOpened | K::PullClosed | K::PullReopened => "git-pull-request",
        K::PullMerged => "git-merge",
        K::ReleasePublished => "tag",
        K::RepositoryStarred => "star",
        _ => "activity",
    }
}

fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .unwrap_or(name)
}

pub(super) fn row(item: &Activity) -> ActivityRow {
    use ActivityKind as K;
    let repository = format!("{}/{}", item.repository.owner, item.repository.name);
    let pull = matches!(
        item.kind,
        K::PullOpened | K::PullClosed | K::PullReopened | K::PullMerged | K::PullCommented | K::PullReviewed
    );
    let thread = item.thread.as_ref().map(|thread| ThreadLink {
        url: format!(
            "/{repository}/{}/{}",
            if pull { "pulls" } else { "issues" },
            thread.number
        ),
        number: thread.number,
        title: thread.title.clone(),
    });
    let ref_name = item.ref_name.as_deref().map(short_ref).map(str::to_owned);
    let in_repository = thread.is_some() || ref_name.is_some();
    ActivityRow {
        kind: item.kind.as_str(),
        icon: icon(item.kind),
        actor: item.actor.name.clone(),
        verb: i18n::t(&format!("activity.kind.{}", item.kind.as_str())).into_owned(),
        repository,
        in_repository,
        thread,
        ref_name,
        when: i18n::ago(item.at.as_unix_millis() / 1000),
    }
}

pub(super) fn request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

pub(super) fn next_link(base: &str, cursor: Option<Cursor>) -> Option<String> {
    cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("{base}?{query}")
    })
}

#[derive(Default, Deserialize)]
struct FeedQuery {
    #[serde(default)]
    cursor: String,
}

#[derive(Template)]
#[template(path = "pages/activity/feed.html")]
struct FeedPage {
    shell: Shell,
    activities: Vec<ActivityRow>,
    next_url: Option<String>,
}

async fn dashboard(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Query(query): Query<FeedQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let first = |cursor: &str| {
        activity::list_dashboard_activity(&ctx, viewer.actor(), ActivityFilter::default(), request(cursor))
    };
    let mut result = first(&query.cursor).await;
    // A cursor that is not one of this list shows the first page.
    if matches!(result, Err(Error::Invalid { .. })) {
        result = first("").await;
    }
    let page = match result {
        Ok(page) => page,
        Err(Error::Unauthenticated) => return Redirect::to(&sign_in_url(&path)).into_response(),
        Err(error) => return repo_header::failure(&error, &path),
    };
    render(&FeedPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        activities: page.items.iter().map(row).collect(),
        next_url: next_link("/-/activity", page.next_cursor),
    })
}
