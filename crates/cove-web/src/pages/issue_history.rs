//! The edit history of an issue body or a comment (E10.20): `/{owner}/{repo}/issues/{number}/history`
//! (`?comment=<id>` for a comment, `?cursor=` for more) lists the versions, newest first; a version other
//! than the newest is deleted through a confirmation page and a `POST`. Who may delete is decided by
//! `issues::delete_content_version`; the page only offers the link to signed-in viewers.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{self, IssueRef};
use cove_core::{CommentId, Ctx, Error, PageRequest};

use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n::{self, Locale};
use crate::render;

/// Versions per page.
const PAGE: u32 = 20;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/issues/{number}/history", get(show))
        .route(
            "/{owner}/{repo}/issues/{number}/history/{version}/delete",
            get(confirm_page).post(delete),
        )
}

struct VersionView {
    editor: String,
    when: String,
    when_title: String,
    body: String,
    newest: bool,
    delete_url: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/issues/history.html")]
struct HistoryPage {
    shell: Shell,
    repo: RepoHeader,
    heading: String,
    back_url: String,
    versions: Vec<VersionView>,
    next_url: Option<String>,
}

/// The query: the comment (`comment`) and the page (`cursor`).
#[derive(Default)]
struct Params {
    comment: Option<i64>,
    cursor: Option<String>,
}

impl Params {
    fn parse(raw: Option<&str>) -> Params {
        let pairs: Vec<(String, String)> = raw
            .and_then(|raw| serde_urlencoded::from_str(raw).ok())
            .unwrap_or_default();
        let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        Params {
            comment: get("comment").and_then(|v| v.parse().ok()).filter(|id| *id > 0),
            cursor: get("cursor").filter(|c| !c.is_empty()),
        }
    }

    /// The query string that selects the content (`?comment=7`, or nothing).
    fn content_query(&self) -> String {
        self.comment
            .map(|id| format!("?comment={id}"))
            .unwrap_or_default()
    }
}

fn parse_number(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok().filter(|n| *n > 0)
}

async fn show(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, String)>,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let params = Params::parse(raw.as_deref());
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let reference = IssueRef::new(header.repo_ref(), number);
    let request = match params
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<cove_core::Cursor>().ok())
    {
        Some(cursor) => PageRequest::after(cursor).with_limit(PAGE),
        None => PageRequest::first().with_limit(PAGE),
    };
    let comment = params.comment.map(CommentId::new);
    let page = match issues::list_content_versions(&ctx, viewer.actor(), reference, comment, request).await {
        Ok(page) => page,
        Err(Error::Invalid { .. }) => {
            return Redirect::to(
                &header.path(&format!("/issues/{number}/history{}", params.content_query())),
            )
            .into_response();
        }
        Err(error) => return repo_header::failure(&error, &path),
    };
    let first_page = params.cursor.is_none();
    let signed_in = viewer.is_signed_in();
    let query = params.content_query();
    let versions = page
        .items
        .into_iter()
        .enumerate()
        .map(|(index, version)| {
            let secs = version.created_at.as_unix_millis() / 1000;
            let newest = first_page && index == 0;
            VersionView {
                editor: version
                    .editor
                    .map_or_else(|| i18n::t("issues.ghost").into_owned(), |user| user.name),
                when: i18n::ago(secs),
                when_title: i18n::datetime(secs),
                body: version.body,
                newest,
                delete_url: (signed_in && !newest)
                    .then(|| header.path(&format!("/issues/{number}/history/{}/delete{query}", version.id))),
            }
        })
        .collect();
    let anchor = comment.map_or_else(|| "issue-body".to_owned(), |id| format!("comment-{}", id.get()));
    let sep = if query.is_empty() { '?' } else { '&' };
    render(&HistoryPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        heading: i18n::tf("issue_history.heading", "number", &number.to_string()),
        back_url: header.path(&format!("/issues/{number}#{anchor}")),
        versions,
        next_url: page.next_cursor.map(|cursor| {
            header.path(&format!(
                "/issues/{number}/history{query}{sep}cursor={}",
                cursor
                    .as_str()
                    .replace('%', "%25")
                    .replace('&', "%26")
                    .replace('+', "%2B")
            ))
        }),
        repo: header,
    })
}

#[derive(Template)]
#[template(path = "pages/issues/confirm.html")]
struct ConfirmPage {
    shell: Shell,
    repo: RepoHeader,
    css: Option<String>,
    heading: String,
    text: String,
    chip: Option<super::issue_list::Chip>,
    action: String,
    cancel_url: String,
}

async fn confirm_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number, version)): Path<(String, String, String, i64)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let params = Params::parse(raw.as_deref());
    let path = format!(
        "/{owner}/{name}/issues/{number}/history/{version}/delete{}",
        params.content_query()
    );
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let cancel_url = header.path(&format!("/issues/{number}/history{}", params.content_query()));
    render(&ConfirmPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        css: None,
        heading: i18n::t("issue_history.delete_heading").into_owned(),
        text: i18n::t("issue_history.delete_text").into_owned(),
        chip: None,
        action: path,
        cancel_url,
        repo: header,
    })
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number, version)): Path<(String, String, String, i64)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let params = Params::parse(raw.as_deref());
    let back = format!(
        "/{owner}/{name}/issues/{number}/history{}",
        params.content_query()
    );
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let result = issues::delete_content_version(
        &ctx,
        user.actor(),
        reference,
        params.comment.map(CommentId::new),
        version,
    )
    .await;
    match result {
        Ok(()) => Redirect::to(&back).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::Unauthenticated) => Redirect::to(&super::shell::sign_in_url(&back)).into_response(),
        Err(error) => {
            let locale = Locale::for_request(&headers);
            let text = i18n::error_message(locale, &error);
            let mut response = (StatusCode::UNPROCESSABLE_ENTITY, text).into_response();
            response
                .headers_mut()
                .insert("content-type", "text/plain; charset=utf-8".parse().unwrap());
            response
        }
    }
}
