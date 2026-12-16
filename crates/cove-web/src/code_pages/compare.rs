//! The compare view (E07.27): `/{owner}/{repo}/compare/{base}...{head}` (what `head` did since the merge base) and
//! `/{owner}/{repo}/compare/{base}..{head}` (the difference of the two trees), with reference pickers, the
//! commits of `head` that `base` lacks and the diff component.
//!
//! - **URL.** Reference names may contain slashes but never `..`, so the first `..` of the tail separates the
//!   two names (a third dot makes it the three-dot form). A name is a branch, a tag or a commit id, resolved by
//!   the service. An unknown name, a repository the viewer may not read and a tail without a separator are a plain
//!   404.
//! - **Pickers.** `GET /{owner}/{repo}/compare?base=&head=&mode=three|two` is the form of the page (text inputs with
//!   a `<datalist>` of up to [`PICKER_REFS`] branches and as many tags); with both names it redirects (303) to the
//!   canonical URL, without a name it shows the form with the default branch as the base. Pull requests build on it.
//! - **Cases.** Identical tips: a notice, no diff. Unrelated histories (three dots, no merge base): a notice with a
//!   link to the two-dot form, which still works. Otherwise: ahead and behind counts, the first 20 commits of the
//!   range, and the diff. The diff and its chunks (`?cursor=..&chunk=N`) are the component of `diff.rs`.
//! - **Cache.** The `ETag` covers the two resolved commits, the mode and [`super::page_key`].

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::code::{self, Compare, CompareMode, DiffView, ListBranches, ListTags, ResolvedRevision};
use cove_core::pulls::{self, CreatePullRequest, ListPullRequests, SuggestPullRequest};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error, PageRequest};
use serde::Deserialize;

use super::diff::{self, DiffBlock, DiffOptions, DiffQuery, PageUrl, Source};
use super::{conditional, enc_path, etag, finish, not_found, page_key, request_uri};
use crate::i18n;
use crate::pages::issue_page::Form;
use crate::pages::repo_header::{self, FormErrors, RepoHeader};
use crate::pages::shell::Shell;
use crate::render;

/// The most branches, and as many tags, the pickers suggest.
pub(crate) const PICKER_REFS: u32 = 100;
/// Commits listed on the page.
const LISTED_COMMITS: u32 = 20;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/compare", get(form))
        .route("/{owner}/{repo}/compare/{*spec}", get(compare))
        .route("/{owner}/{repo}/pulls/new", post(create_pull))
        .route("/{owner}/{repo}/-/recent-pushes", get(recent_pushes))
}

struct RecentRow {
    name: String,
    when: String,
    when_title: String,
    compare_url: String,
}

#[derive(Template)]
#[template(path = "pages/code/recent_pushes.html")]
struct RecentPage {
    shell: Shell,
    repo: RepoHeader,
    rows: Vec<RecentRow>,
}

/// The banner of the repository page (E11.22): the branches the viewer pushed in the last two hours that have
/// no open pull request, each with the link to the compare page. A complete page (the runtime takes the element
/// `#recent-pushes`); without a result the element is empty.
async fn recent_pushes(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let branches = if viewer.is_signed_in() {
        pulls::list_recent_branches(&ctx, viewer.actor(), header.repo_ref())
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let rows = branches
        .into_iter()
        .map(|b| {
            let secs = b.pushed_at.as_unix_millis().div_euclid(1000);
            RecentRow {
                compare_url: spec_url(
                    &owner,
                    &name,
                    &header.default_branch,
                    &b.name,
                    CompareMode::ThreeDot,
                ),
                name: b.name,
                when: i18n::ago(secs),
                when_title: i18n::datetime(secs),
            }
        })
        .collect();
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    render(&RecentPage {
        shell,
        repo: header,
        rows,
    })
}

/// What a refused "create pull request" form brings back to the page.
#[derive(Default)]
struct Draft {
    title: String,
    body: String,
    draft: bool,
    title_error: Option<String>,
    body_error: Option<String>,
    general_error: Option<String>,
}

/// The form that opens a pull request from the compared branches (E11.22).
struct PullForm {
    action: String,
    title: String,
    body: String,
    draft: bool,
    title_error: Option<String>,
    body_error: Option<String>,
    general_error: Option<String>,
    /// The open pull request of the pair: the form is replaced by a link to it.
    existing: Option<(i64, String)>,
    repo_path: String,
    commits: i64,
}

/// Splits `base..head` or `base...head`.
pub(crate) fn parse_spec(spec: &str) -> Option<(&str, &str, CompareMode)> {
    let at = spec.find("..")?;
    let (base, rest) = (&spec[..at], &spec[at + 2..]);
    let (head, mode) = match rest.strip_prefix('.') {
        Some(head) => (head, CompareMode::ThreeDot),
        None => (rest, CompareMode::TwoDot),
    };
    (!base.is_empty() && !head.is_empty() && !head.starts_with('.') && !head.contains(".."))
        .then_some((base, head, mode))
}

fn spec_url(owner: &str, name: &str, base: &str, head: &str, mode: CompareMode) -> String {
    let dots = if mode == CompareMode::ThreeDot {
        "..."
    } else {
        ".."
    };
    format!(
        "/{owner}/{name}/compare/{}{dots}{}",
        enc_path(base),
        enc_path(head)
    )
}

#[derive(Default, Deserialize)]
struct FormQuery {
    #[serde(default)]
    base: String,
    #[serde(default)]
    head: String,
    /// `two` for the two-dot form; anything else is three dots.
    #[serde(default)]
    mode: String,
}

struct CommitRow {
    short: String,
    url: String,
    summary: String,
    author: String,
    when: String,
    when_title: String,
}

struct Summary {
    ahead: Option<i64>,
    behind: Option<i64>,
    merge_base: Option<(String, String)>,
    other_mode_url: String,
    three: bool,
}

#[derive(Template)]
#[template(path = "pages/code/compare.html")]
struct ComparePage {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    action: String,
    base: String,
    head: String,
    three: bool,
    options: Vec<String>,
    /// `same`, `unrelated` or empty.
    notice: &'static str,
    two_dot_url: String,
    summary: Option<Summary>,
    commits: Vec<CommitRow>,
    commits_cut: bool,
    commits_shown: i64,
    history_url: String,
    diff: Option<DiffBlock>,
    pull: Option<PullForm>,
}

async fn refs_for_pickers(ctx: &Ctx, viewer: &Viewer, header: &RepoHeader) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(list) = code::list_branches(
        ctx,
        viewer.actor(),
        ListBranches {
            repo: header.repo_ref(),
            query: None,
            divergence: false,
            page: PageRequest::first().with_limit(PICKER_REFS),
        },
    )
    .await
    {
        names.extend(list.items.into_iter().map(|b| b.name));
    }
    if let Ok(list) = code::list_tags(
        ctx,
        viewer.actor(),
        ListTags {
            repo: header.repo_ref(),
            query: None,
            divergence: false,
            page: PageRequest::first().with_limit(PICKER_REFS),
        },
    )
    .await
    {
        names.extend(list.items.into_iter().map(|t| t.name));
    }
    names
}

/// The form page: redirects when both names are given.
async fn form(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(q): Query<FormQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let (base, head) = (q.base.trim(), q.head.trim());
    let mode = if q.mode == "two" {
        CompareMode::TwoDot
    } else {
        CompareMode::ThreeDot
    };
    if !base.is_empty() && !head.is_empty() && !base.contains("..") && !head.contains("..") {
        return Redirect::to(&spec_url(&owner, &name, base, head, mode)).into_response();
    }
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let options = refs_for_pickers(&ctx, &viewer, &header).await;
    let page = ComparePage {
        title: i18n::tf("compare.title", "repo", &format!("{owner}/{name}")),
        action: format!("/{owner}/{name}/compare"),
        base: if base.is_empty() {
            header.default_branch.clone()
        } else {
            base.to_owned()
        },
        head: head.to_owned(),
        three: mode == CompareMode::ThreeDot,
        history_url: String::new(),
        shell,
        repo: header,
        options,
        notice: "",
        two_dot_url: String::new(),
        summary: None,
        commits: Vec::new(),
        commits_cut: false,
        commits_shown: 0,
        diff: None,
        pull: None,
    };
    finish(render(&page), None)
}

async fn resolve(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    spec: &str,
    uri: &str,
) -> Result<ResolvedRevision, Response> {
    match code::resolve_revision(ctx, viewer.actor(), header.repo_ref(), Some(spec)).await {
        Ok(revision) => Ok(revision),
        Err(Error::Invalid { .. }) => Err(not_found()),
        Err(error) => Err(repo_header::failure(&error, uri)),
    }
}

async fn compare(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, spec)): Path<(String, String, String)>,
    Query(query): Query<DiffQuery>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let uri = request_uri(&uri);
    page(&ctx, &viewer, &owner, &name, &spec, &query, &uri, &headers, None).await
}

/// The open pull request of a pair of branches, with the viewer's access: `None` when there is none or the
/// pull requests unit is off.
async fn open_pull_of(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    head: &str,
    base: &str,
) -> Option<i64> {
    let mut query = ListPullRequests::in_repo(header.repo_ref());
    query.head = Some(head.to_owned());
    query.base = Some(base.to_owned());
    let found = pulls::list_pull_requests(ctx, viewer.actor(), query, PageRequest::first().with_limit(1))
        .await
        .ok()?;
    found.items.first().map(|p| p.listed.issue.number)
}

#[allow(clippy::too_many_arguments)]
async fn page(
    ctx: &Ctx,
    viewer: &Viewer,
    owner: &str,
    name: &str,
    spec: &str,
    query: &DiffQuery,
    uri: &str,
    headers: &HeaderMap,
    draft: Option<Draft>,
) -> Response {
    let refused = draft.is_some();
    let Some((base, head, mode)) = parse_spec(spec) else {
        return not_found();
    };
    let header = match repo_header::load(ctx, viewer, owner, name, "code", uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let base_rev = match resolve(ctx, viewer, &header, base, uri).await {
        Ok(r) => r,
        Err(response) => return response,
    };
    let head_rev = match resolve(ctx, viewer, &header, head, uri).await {
        Ok(r) => r,
        Err(response) => return response,
    };
    let shell = Shell::new(ctx, viewer, uri, "").await;
    let key = page_key(&shell, &header, uri);
    // The form to open a pull request is part of the page (E11.22): only signed-in viewers of a repository whose
    // pull requests unit is on get it, and an open pull request of the pair replaces it, so that number is in the
    // tag.
    let wants_form = mode == CompareMode::ThreeDot
        && viewer.is_signed_in()
        && header.pulls_enabled
        && !header.archived
        && DiffOptions::from_query(query).is_first();
    let existing = if wants_form {
        open_pull_of(ctx, viewer, &header, head, base).await
    } else {
        None
    };
    let tag = etag(
        &key,
        &format!(
            "{}:{}:{mode:?}:{wants_form}:{}",
            base_rev.commit,
            head_rev.commit,
            existing.unwrap_or(0)
        ),
    );
    if !refused && let Some(response) = conditional(headers, &tag) {
        return response;
    }
    let opts = DiffOptions::from_query(query);
    let repo = header.repo_ref();
    let input = |view: DiffView, first: bool| Compare {
        repo: repo.clone(),
        base: base.to_owned(),
        head: Some(head.to_owned()),
        mode,
        view,
        commits: Some(if first { LISTED_COMMITS } else { 0 }),
        with_counts: first,
    };
    let other_mode = if mode == CompareMode::ThreeDot {
        CompareMode::TwoDot
    } else {
        CompareMode::ThreeDot
    };
    let two_dot_url = spec_url(owner, name, base, head, CompareMode::TwoDot);
    let mut page = ComparePage {
        title: i18n::tf("compare.title", "repo", &format!("{owner}/{name}")),
        action: format!("/{owner}/{name}/compare"),
        base: base.to_owned(),
        head: head.to_owned(),
        three: mode == CompareMode::ThreeDot,
        options: Vec::new(),
        notice: "",
        two_dot_url,
        summary: None,
        commits: Vec::new(),
        commits_cut: false,
        commits_shown: 0,
        history_url: format!("/{owner}/{name}/commits/{}", enc_path(head)),
        diff: None,
        pull: None,
        shell,
        repo: header.clone(),
    };
    if opts.is_first() {
        page.options = refs_for_pickers(ctx, viewer, &header).await;
    }
    if base_rev.commit == head_rev.commit {
        page.notice = "same";
        return finish(render(&page), Some(&tag));
    }
    let result = match code::compare(ctx, viewer.actor(), input(opts.service_view(), opts.is_first())).await {
        Ok(result) => result,
        Err(Error::Invalid { fields })
            if fields
                .iter()
                .any(|f| f.field == "base" && f.code == code::codes::NO_MERGE_BASE) =>
        {
            page.notice = "unrelated";
            return finish(render(&page), Some(&tag));
        }
        Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, uri),
    };
    let stats = if opts.is_first() && result.diff.files.next_cursor.is_some() {
        code::compare(ctx, viewer.actor(), input(opts.stats_view(), false))
            .await
            .ok()
            .map(|c| c.diff)
    } else {
        None
    };
    let source = Source {
        owner,
        name,
        page: PageUrl::new(spec_url(owner, name, base, head, mode)),
    };
    let block = diff::build(&source, &result.diff, stats.as_ref(), &opts).await;
    page.diff = Some(block);
    if wants_form {
        page.pull = pull_form(ctx, viewer, &header, head, base, existing, draft).await;
    }
    if opts.is_first() {
        page.commits = result
            .commits
            .items
            .iter()
            .map(|c| CommitRow {
                short: c.id.chars().take(8).collect(),
                url: format!("/{owner}/{name}/commit/{}", c.id),
                summary: c.summary.clone(),
                author: c.author.name.clone(),
                when: c.committer.time.map(i18n::ago).unwrap_or_default(),
                when_title: c.committer.time.map(i18n::datetime).unwrap_or_default(),
            })
            .collect();
        page.commits_cut = result.commits.next_cursor.is_some();
        page.commits_shown = i64::try_from(page.commits.len()).unwrap_or(0);
        page.summary = Some(Summary {
            ahead: result.ahead.and_then(|n| i64::try_from(n).ok()),
            behind: result.behind.and_then(|n| i64::try_from(n).ok()),
            merge_base: result
                .merge_base
                .map(|m| (m.chars().take(8).collect(), format!("/{owner}/{name}/commit/{m}"))),
            other_mode_url: spec_url(owner, name, base, head, other_mode),
            three: mode == CompareMode::ThreeDot,
        });
    }
    if refused {
        return repo_header::unprocessable(render(&page), true);
    }
    finish(render(&page), Some(&tag))
}

/// The form of the page: the suggestion of the service (or what a refused form sent), `None` where a pull
/// request makes no sense (the names are no branches, nothing to propose).
async fn pull_form(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    head: &str,
    base: &str,
    existing: Option<i64>,
    draft: Option<Draft>,
) -> Option<PullForm> {
    let repo_path = format!("{}/{}", header.owner, header.name);
    let link = |n: i64| (n, header.path(&format!("/pulls/{n}")));
    if let Some(n) = existing {
        return Some(PullForm {
            action: header.path("/pulls/new"),
            title: String::new(),
            body: String::new(),
            draft: false,
            title_error: None,
            body_error: None,
            general_error: None,
            existing: Some(link(n)),
            repo_path,
            commits: 0,
        });
    }
    let suggestion = pulls::suggest_pull_request(
        ctx,
        viewer.actor(),
        SuggestPullRequest {
            repo: header.repo_ref(),
            head_repo: None,
            head: head.to_owned(),
            base: Some(base.to_owned()),
        },
    )
    .await
    .ok()?;
    if suggestion.commits == 0 {
        return None;
    }
    let draft = draft.unwrap_or(Draft {
        title: suggestion.title.clone(),
        body: suggestion.body.clone(),
        ..Draft::default()
    });
    Some(PullForm {
        action: header.path("/pulls/new"),
        title: draft.title,
        body: draft.body,
        draft: draft.draft,
        title_error: draft.title_error,
        body_error: draft.body_error,
        general_error: draft.general_error,
        existing: suggestion.existing.map(link),
        repo_path,
        commits: i64::from(suggestion.commits),
    })
}

/// `POST /{owner}/{repo}/pulls/new`: opens the pull request of the compare form and leads to its page; a
/// refusal shows the compare page again with the texts and the reasons (422).
async fn create_pull(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (base, head) = (
        form.get("base").trim().to_owned(),
        form.get("head").trim().to_owned(),
    );
    if base.is_empty() || head.is_empty() || base.contains("..") || head.contains("..") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let title = form.get("title").trim().to_owned();
    let text = form.get("body").to_owned();
    let draft = form.get("draft") == "1";
    let result = pulls::create_pull_request(
        &ctx,
        user.actor(),
        CreatePullRequest {
            repo: RepoRef::name(owner.clone(), name.clone()),
            head_repo: None,
            head: head.clone(),
            base: Some(base.clone()),
            title: Some(title.clone()),
            body: Some(text.clone()),
            draft,
        },
    )
    .await;
    match result {
        Ok(pull) => Redirect::to(&format!("/{owner}/{name}/pulls/{}", pull.issue.number)).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::Unauthenticated) => Redirect::to(&crate::pages::shell::sign_in_url(&format!(
            "/{owner}/{name}/pulls/new"
        )))
        .into_response(),
        Err(error) => {
            let locale = i18n::current();
            let errors = FormErrors::from_error(locale, &error, "title");
            let draft = Draft {
                title,
                body: text,
                draft,
                title_error: errors.get("title").cloned(),
                body_error: errors.get("body").cloned(),
                general_error: errors
                    .general
                    .clone()
                    .or_else(|| errors.get("head").or(errors.get("base")).cloned()),
            };
            let spec = format!("{base}...{head}");
            let uri = format!(
                "/{owner}/{name}/compare/{}...{}",
                enc_path(&base),
                enc_path(&head)
            );
            page(
                &ctx,
                user.viewer(),
                &owner,
                &name,
                &spec,
                &DiffQuery::default(),
                &uri,
                &HeaderMap::new(),
                Some(draft),
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_split_at_the_first_two_dots() {
        assert_eq!(
            parse_spec("main...feature/a/b"),
            Some(("main", "feature/a/b", CompareMode::ThreeDot))
        );
        assert_eq!(
            parse_spec("release/1.0..v2"),
            Some(("release/1.0", "v2", CompareMode::TwoDot))
        );
        assert_eq!(parse_spec("a....b"), None);
        assert_eq!(parse_spec("a..."), None);
        assert_eq!(parse_spec("..b"), None);
        assert_eq!(parse_spec("main"), None);
        assert_eq!(parse_spec("a...b..c"), None);
    }

    #[test]
    fn urls_keep_slashes() {
        assert_eq!(
            spec_url("o", "r", "feature/x y", "v1", CompareMode::ThreeDot),
            "/o/r/compare/feature/x%20y...v1"
        );
    }
}
