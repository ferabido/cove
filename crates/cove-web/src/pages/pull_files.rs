//! The "files changed" tab of a pull request (E11.23): `/{owner}/{repo}/pulls/{number}/files`, the diff component of
//! the code pages (`code_pages/diff.rs`) on `pulls::get_pull_diff`, with the same toggles (`view=split`, `w=1`),
//! the tree of changed files, `?path=` and chunks (`?cursor=..&chunk=N`).

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::Ctx;
use cove_core::issues::IssueRef;
use cove_core::pulls::{self, DiffScope, PullDiffRequest};
use cove_core::repos::RepoRef;

use super::issue_page::parse_number;
use super::pull_page::{HeadView, Tab, head_view};
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::code_pages::diff::{self, DiffBlock, DiffOptions, DiffQuery, PageUrl, Source};
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/pulls/{number}/files", get(files))
}

#[derive(Template)]
#[template(path = "pages/pulls/files.html")]
struct FilesPage {
    shell: Shell,
    repo: RepoHeader,
    head: HeadView,
    title: String,
    diff: DiffBlock,
}

async fn files(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, String)>,
    Query(query): Query<DiffQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let mut header = match repo_header::load(&ctx, &viewer, &owner, &name, "pulls", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    header.active = "pulls";
    let reference = IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number);
    let pull = match pulls::get_pull_request(&ctx, viewer.actor(), reference.clone()).await {
        Ok(pull) => pull,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let opts = DiffOptions::from_query(&query);
    let request = |view| PullDiffRequest {
        pull: reference.clone(),
        scope: DiffScope::Whole,
        view,
    };
    let result = match pulls::get_pull_diff(&ctx, viewer.actor(), request(opts.service_view())).await {
        Ok(result) => result,
        Err(cove_core::Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, &path),
    };
    let stats = if opts.is_first() && result.diff.files.next_cursor.is_some() {
        pulls::get_pull_diff(&ctx, viewer.actor(), request(opts.stats_view()))
            .await
            .ok()
            .map(|d| d.diff)
    } else {
        None
    };
    let page_path = header.path(&format!("/pulls/{number}/files"));
    let source = Source {
        owner: &owner,
        name: &name,
        page: PageUrl::new(page_path),
    };
    let block = diff::build(&source, &result.diff, stats.as_ref(), &opts).await;
    let can_edit = viewer.is_signed_in()
        && !header.archived
        && (header.can_write
            || pull
                .issue
                .author
                .as_ref()
                .is_some_and(|a| Some(a.id) == viewer.user_id()));
    let shell = Shell::new(&ctx, &viewer, &path, "").await;
    render(&FilesPage {
        title: i18n::tf2(
            "issue.title",
            "title",
            &pull.issue.title,
            "number",
            &number.to_string(),
        ),
        head: head_view(&header, &pull, Tab::Files, can_edit),
        diff: block,
        shell,
        repo: header,
    })
}
