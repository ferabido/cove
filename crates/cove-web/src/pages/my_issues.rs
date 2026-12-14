//! "Your issues" `/issues` (E10.13): the issues assigned to the signed-in user, opened by them or
//! mentioning them, across every repository they may read, with state tabs and counters, text search,
//! label, milestone, sort and cursor pages in the URL. Anonymous visitors are sent to sign in.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, RawQuery, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::issues;
use cove_core::{Ctx, Cursor, Error, PageRequest};

use super::issue_list::{self, PAGE_SIZE, Params, SortOption};
use super::repo_header;
use super::shell::Shell;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/issues", get(page))
}

#[derive(Template)]
#[template(path = "pages/issues/mine.html")]
struct MinePage {
    shell: Shell,
    p: Params,
    tab: &'static str,
    label: String,
    rows: Vec<issue_list::Row>,
    show_repo: bool,
    css: Option<String>,
    open_count: u64,
    closed_count: u64,
    assigned_url: String,
    created_url: String,
    mentioned_url: String,
    open_url: String,
    closed_url: String,
    clear_url: String,
    filtered: bool,
    sorts: Vec<SortOption>,
    next_url: Option<String>,
    first_url: Option<String>,
}

fn request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

async fn page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/issues", |p| p.as_str()).to_owned();
    let shell = Shell::new(&ctx, user.viewer(), &path, "issues").await;
    let Some(me) = shell.user.as_ref().map(|u| u.name.clone()) else {
        return repo_header::failure(&Error::Unauthenticated, &path);
    };
    let mut p = Params::parse(raw.as_deref());
    let tab: &'static str = match p.tab.as_str() {
        "created" => "created",
        "mentioned" => "mentioned",
        _ => "assigned",
    };
    // The tab decides who; the other people filters do not apply here.
    p.assignee.clear();
    p.author.clear();
    p.mentioned.clear();
    p.no_assignee = false;
    p.labels.truncate(1);
    p.tab = tab.to_owned();
    let mut query = p.query(None);
    match tab {
        "created" => query.author = Some(me),
        "mentioned" => query.mentioned = Some(me),
        _ => query.assignee = Some(me),
    }
    let mut found = issues::list_issues_detailed(&ctx, user.actor(), query.clone(), request(&p.cursor)).await;
    if matches!(found, Err(Error::Invalid { .. })) && !p.cursor.is_empty() {
        p.cursor.clear();
        found = issues::list_issues_detailed(&ctx, user.actor(), query.clone(), request("")).await;
    }
    let page = match found {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let counts = match issues::count_issues(&ctx, user.actor(), query).await {
        Ok(counts) => counts,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let (rows, css) = issue_list::rows(&page.items, ctx.now());
    let base = "/issues";
    render(&MinePage {
        shell,
        tab,
        label: p.labels.first().cloned().unwrap_or_default(),
        rows,
        show_repo: true,
        css,
        open_count: counts.open,
        closed_count: counts.closed,
        assigned_url: p.href(base, |q| q.tab = "assigned".to_owned()),
        created_url: p.href(base, |q| q.tab = "created".to_owned()),
        mentioned_url: p.href(base, |q| q.tab = "mentioned".to_owned()),
        open_url: p.href(base, |q| q.closed = false),
        closed_url: p.href(base, |q| q.closed = true),
        clear_url: Params {
            closed: p.closed,
            tab: p.tab.clone(),
            ..Params::default()
        }
        .href(base, |_| {}),
        filtered: p.filtered(),
        sorts: p.sort_options(),
        next_url: page
            .next_cursor
            .map(|cursor| p.href(base, |q| q.cursor = cursor.as_str().to_owned())),
        first_url: (!p.cursor.is_empty()).then(|| p.href(base, |_| {})),
        p,
    })
}
