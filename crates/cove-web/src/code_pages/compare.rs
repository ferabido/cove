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
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{self, Compare, CompareMode, DiffView, ListBranches, ListTags, ResolvedRevision};
use cove_core::{Ctx, Error, PageRequest};
use serde::Deserialize;

use super::diff::{self, DiffBlock, DiffOptions, DiffQuery, PageUrl, Source};
use super::{conditional, enc_path, etag, finish, not_found, page_key, request_uri};
use crate::i18n;
use crate::pages::repo_header::{self, RepoHeader};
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
    let Some((base, head, mode)) = parse_spec(&spec) else {
        return not_found();
    };
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let base_rev = match resolve(&ctx, &viewer, &header, base, &uri).await {
        Ok(r) => r,
        Err(response) => return response,
    };
    let head_rev = match resolve(&ctx, &viewer, &header, head, &uri).await {
        Ok(r) => r,
        Err(response) => return response,
    };
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let key = page_key(&shell, &header, &uri);
    let tag = etag(&key, &format!("{}:{}:{mode:?}", base_rev.commit, head_rev.commit));
    if let Some(response) = conditional(&headers, &tag) {
        return response;
    }
    let opts = DiffOptions::from_query(&query);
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
    let two_dot_url = spec_url(&owner, &name, base, head, CompareMode::TwoDot);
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
        shell,
        repo: header.clone(),
    };
    if opts.is_first() {
        page.options = refs_for_pickers(&ctx, &viewer, &header).await;
    }
    if base_rev.commit == head_rev.commit {
        page.notice = "same";
        return finish(render(&page), Some(&tag));
    }
    let result = match code::compare(&ctx, viewer.actor(), input(opts.service_view(), opts.is_first())).await
    {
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
        Err(error) => return repo_header::failure(&error, &uri),
    };
    let stats = if opts.is_first() && result.diff.files.next_cursor.is_some() {
        code::compare(&ctx, viewer.actor(), input(opts.stats_view(), false))
            .await
            .ok()
            .map(|c| c.diff)
    } else {
        None
    };
    let source = Source {
        owner: &owner,
        name: &name,
        page: PageUrl::new(spec_url(&owner, &name, base, head, mode)),
    };
    let block = diff::build(&source, &result.diff, stats.as_ref(), &opts).await;
    page.diff = Some(block);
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
            other_mode_url: spec_url(&owner, &name, base, head, other_mode),
            three: mode == CompareMode::ThreeDot,
        });
    }
    finish(render(&page), Some(&tag))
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
