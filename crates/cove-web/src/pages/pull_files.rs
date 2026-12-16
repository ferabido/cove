//! The "files changed" tab of a pull request (E11.23) with the review on it (E11.25, E11.26):
//! `/{owner}/{repo}/pulls/{number}/files`.
//!
//! It is the diff component of the code pages (`code_pages/diff.rs`) on `pulls::get_pull_diff`, with the same
//! toggles (`view=split`, `w=1`), the tree of changed files, `?path=` and chunks. The review hooks of the
//! component: every line has a "+" link (`PageUrl::comment`) to `?cpath=..&side=..&line=..#review-form`, which
//! shows the comment form of that line above the diff (no script needed); `FileView::after` carries the threads
//! of the file (`pull_review::threads_html`).
//!
//! `?scope=` (E11.26) chooses what the diff shows: the whole pull request (default), one commit (`commit:<id>`),
//! a range (`range:<from>..<to>`), or what changed since the viewer's last review (`since-review`).

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::Ctx;
use cove_core::issues::IssueRef;
use cove_core::pulls::{self, DiffScope, PullDiffRequest, PullRequest};
use cove_core::repos::RepoRef;
use serde::Deserialize;

use super::issue_page::parse_number;
use super::pull_page::{HeadView, Tab, head_view};
use super::pull_review::{self, LineForm, ReviewPanel, ScopeView};
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::code_pages::diff::{self, DiffBlock, DiffOptions, DiffQuery, PageUrl, Source};
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/pulls/{number}/files", get(files))
}

/// The query of the tab: the diff component's plus the review's.
#[derive(Default, Deserialize)]
pub(crate) struct FilesQuery {
    #[serde(flatten)]
    pub(crate) diff: DiffQuery,
    /// What the diff shows (see the module documentation).
    #[serde(default)]
    pub(crate) scope: String,
    /// The file of a line comment form.
    #[serde(default)]
    pub(crate) cpath: String,
    #[serde(default)]
    pub(crate) side: String,
    #[serde(default)]
    pub(crate) line: String,
    #[serde(default)]
    pub(crate) start: String,
    /// A range of commits: after `from` (empty: the start of the pull request) up to `to`.
    #[serde(default)]
    pub(crate) from: String,
    #[serde(default)]
    pub(crate) to: String,
}

/// What a refused form brings back to the page.
#[derive(Default)]
pub(crate) struct Notice {
    pub(crate) error: Option<String>,
    /// The text of the line comment that was refused.
    pub(crate) draft: String,
}

#[derive(Template)]
#[template(path = "pages/pulls/files.html")]
struct FilesPage {
    shell: Shell,
    repo: RepoHeader,
    head: HeadView,
    title: String,
    diff: DiffBlock,
    panel: ReviewPanel,
    scope: ScopeView,
    form: Option<LineForm>,
    error: Option<String>,
}

async fn files(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, String)>,
    Query(query): Query<FilesQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    render_files(
        &ctx,
        &viewer,
        &owner,
        &name,
        number,
        &query,
        &path,
        Notice::default(),
    )
    .await
}

/// The scope the viewer asked for, or the default.
async fn scope_of(
    ctx: &Ctx,
    viewer: &Viewer,
    reference: &IssueRef,
    pull: &PullRequest,
    text: &str,
    from: &str,
    to: &str,
) -> (DiffScope, String) {
    if !to.is_empty() {
        let from_opt = (!from.is_empty()).then(|| from.to_owned());
        return (
            DiffScope::Range {
                from: from_opt,
                to: to.to_owned(),
            },
            format!("range:{from}..{to}"),
        );
    }
    if let Some(commit) = text.strip_prefix("commit:") {
        return (
            DiffScope::Commit {
                commit: commit.to_owned(),
            },
            text.to_owned(),
        );
    }
    if let Some(range) = text.strip_prefix("range:") {
        if let Some((from, to)) = range.split_once("..") {
            return (
                DiffScope::Range {
                    from: (!from.is_empty()).then(|| from.to_owned()),
                    to: to.to_owned(),
                },
                text.to_owned(),
            );
        }
    }
    if text == "since-review" {
        if let Some(commit) = pull_review::last_review_commit(ctx, viewer, reference).await {
            if commit != pull.head_commit {
                return (
                    DiffScope::Range {
                        from: Some(commit),
                        to: pull.head_commit.clone(),
                    },
                    text.to_owned(),
                );
            }
        }
    }
    (DiffScope::Whole, String::new())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn render_files(
    ctx: &Ctx,
    viewer: &Viewer,
    owner: &str,
    name: &str,
    number: i64,
    query: &FilesQuery,
    path: &str,
    notice: Notice,
) -> Response {
    let mut header = match repo_header::load(ctx, viewer, owner, name, "pulls", path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    header.active = "pulls";
    let reference = IssueRef::new(RepoRef::name(owner.to_owned(), name.to_owned()), number);
    let pull = match pulls::get_pull_request(ctx, viewer.actor(), reference.clone()).await {
        Ok(pull) => pull,
        Err(error) => return repo_header::failure(&error, path),
    };
    let opts = DiffOptions::from_query(&query.diff);
    let (scope, scope_text) = scope_of(
        ctx,
        viewer,
        &reference,
        &pull,
        &query.scope,
        &query.from,
        &query.to,
    )
    .await;
    let request = |view| PullDiffRequest {
        pull: reference.clone(),
        scope: scope.clone(),
        view,
    };
    let result = match pulls::get_pull_diff(ctx, viewer.actor(), request(opts.service_view())).await {
        Ok(result) => result,
        Err(cove_core::Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, path),
    };
    let stats = if opts.is_first() && result.diff.files.next_cursor.is_some() {
        pulls::get_pull_diff(ctx, viewer.actor(), request(opts.stats_view()))
            .await
            .ok()
            .map(|d| d.diff)
    } else {
        None
    };
    let page_path = header.path(&format!("/pulls/{number}/files"));
    let mut page = PageUrl::new(page_path.clone());
    if !scope_text.is_empty() {
        page = page.with_extra("scope", scope_text.clone());
    }
    let signed_in = viewer.is_signed_in() && !header.archived;
    let whole = matches!(scope, DiffScope::Whole);
    // Comments are made on the whole pull request's diff (its lines are what a thread refers to).
    if signed_in && whole {
        page.comment = Some(format!(
            "{page_path}?view={}",
            if opts.split { "split" } else { "unified" }
        ));
    }
    let source = Source { owner, name, page };
    let mut block = diff::build(&source, &result.diff, stats.as_ref(), &opts).await;

    let review = pull_review::load_files(
        ctx,
        viewer,
        &header,
        &pull,
        &reference,
        &mut block,
        &scope_text,
        query,
        &notice,
        signed_in && whole,
    )
    .await;
    let can_edit = viewer.is_signed_in()
        && !header.archived
        && (header.can_write
            || pull
                .issue
                .author
                .as_ref()
                .is_some_and(|a| Some(a.id) == viewer.user_id()));
    let shell = Shell::new(ctx, viewer, path, "").await;
    let refused = notice.error.is_some();
    repo_header::unprocessable(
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
            panel: review.panel,
            scope: review.scope,
            form: review.form,
            error: notice.error,
            shell,
            repo: header,
        }),
        refused,
    )
}
