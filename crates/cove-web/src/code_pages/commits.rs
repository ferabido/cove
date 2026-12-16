//! The commit list (E07.20): `/{owner}/{repo}/commits/{branch|tag|commit}/{ref}/{path}`, the history of a
//! reference, of a directory or of a file, on `code::list_commits`.
//!
//! - **Pagination** is the service's keyset cursor (the state of the walk): a page costs what the first page
//!   costs, nothing counts the history, and the only navigation is "older" (a link carrying the cursor and the
//!   filters; "newer" is the browser's back button). A cursor belongs to its filters, so every link keeps `q`,
//!   `author` and `follow`.
//! - **Path history and renames.** For a file the page follows renames by default (`follow=0` switches it off,
//!   the toggle is a link so it needs no script); when the walk passed a rename the page says under which name
//!   the commits of its end were found. A directory, or a path that does not exist at the reference, has no
//!   toggle (a path that was deleted can still have a history).
//! - **Search**: `q` matches a line of the message, `author` matches `Name <email>` (both case-insensitive
//!   substrings, the service's rule). Both are plain GET form fields.
//! - **Authors** are mapped from the commit's e-mail address to an account through `users::commit_authors`
//!   (one batched query for the page; verified addresses of active accounts only); an author without an
//!   account is plain text.
//! - Rows are grouped by the day of the commit (UTC) and link to `/{owner}/{repo}/commit/{id}` (the commit
//!   page of the diff pages) and to the tree at that commit.
//! - A page answers `304` for an unchanged tip like the other code pages (`page_key` contains the whole
//!   request URI, so the filters and the cursor are part of the tag).

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{self, EntryKind, ListCommits};
use cove_core::users;
use cove_core::{Ctx, Cursor, Error, PageRequest};
use serde::Deserialize;

use super::{
    CodeHeader, CodeTarget, RefKind, conditional, enc_path, etag, finish, page_key, request_uri,
    resolve_target, src_link,
};
use crate::i18n;
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;
use crate::render;

/// Commits per page.
const PAGE_SIZE: u32 = 30;
/// The longest search text taken from the query (the service's limit is the same).
const MAX_FILTER: usize = 200;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/commits", get(to_default_branch))
        .route("/{owner}/{repo}/commits/{*rest}", get(page))
}

/// `/{owner}/{repo}/commits` leads to the history of the default branch.
async fn to_default_branch(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => Redirect::to(&format!(
            "/{owner}/{name}/commits/branch/{}",
            enc_path(&header.default_branch)
        ))
        .into_response(),
        Err(response) => response,
    }
}

#[derive(Default, Deserialize)]
struct CommitsQuery {
    #[serde(default)]
    cursor: String,
    /// Search in the message.
    #[serde(default)]
    q: String,
    /// Search in the author (`Name <email>`).
    #[serde(default)]
    author: String,
    /// `0` switches renames off for a file; anything else (or nothing) follows them.
    #[serde(default)]
    follow: String,
}

/// The filters of a request, cleaned.
struct Filters {
    q: String,
    author: String,
    /// `follow=0` was asked for.
    no_follow: bool,
}

impl Filters {
    fn of(query: &CommitsQuery) -> Filters {
        let clean = |text: &str| text.trim().chars().take(MAX_FILTER).collect::<String>();
        Filters {
            q: clean(&query.q),
            author: clean(&query.author),
            no_follow: query.follow == "0",
        }
    }
}

/// The URL of a page of the list: `base` is the route's URL, the pieces are the filters and the cursor.
fn list_url(base: &str, filters: &Filters, cursor: Option<&str>) -> String {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if !filters.q.is_empty() {
        pairs.push(("q", &filters.q));
    }
    if !filters.author.is_empty() {
        pairs.push(("author", &filters.author));
    }
    if filters.no_follow {
        pairs.push(("follow", "0"));
    }
    if let Some(cursor) = cursor {
        pairs.push(("cursor", cursor));
    }
    if pairs.is_empty() {
        return base.to_owned();
    }
    let query = serde_urlencoded::to_string(pairs).unwrap_or_default();
    format!("{base}?{query}")
}

struct CommitRow {
    id: String,
    short: String,
    url: String,
    tree_url: String,
    summary: String,
    merge: bool,
    author: String,
    /// The account the author's address belongs to: its name and page.
    account: Option<(String, String)>,
    /// The committer, when it is somebody else.
    committer: Option<String>,
    when: String,
    when_title: String,
}

/// The commits of one day.
struct Day {
    label: String,
    commits: Vec<CommitRow>,
}

#[derive(Template)]
#[template(path = "pages/code/commits.html")]
struct CommitsPage {
    shell: Shell,
    repo: RepoHeader,
    code: CodeHeader,
    title: String,
    /// The path of the history ("" for the whole reference).
    path: String,
    /// The path the end of this page was found under, after a followed rename.
    renamed_from: Option<String>,
    filtered: bool,
    q: String,
    author: String,
    /// The form's hidden `follow` field ("0" or empty).
    follow_field: &'static str,
    /// The page is for a file: the toggle is shown.
    can_follow: bool,
    following: bool,
    follow_url: String,
    reset_url: String,
    action: String,
    days: Vec<Day>,
    next_url: Option<String>,
    error: Option<String>,
}

async fn page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, rest)): Path<(String, String, String)>,
    Query(query): Query<CommitsQuery>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let target = match resolve_target(&ctx, &viewer, header, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let key = page_key(&shell, &target.header, &uri);
    let tag = etag(&key, &target.revision.commit);
    if let Some(response) = conditional(&headers, &tag) {
        return response;
    }
    let filters = Filters::of(&query);
    let can_follow = is_file(&ctx, &viewer, &target).await;
    let following = can_follow && !filters.no_follow;

    let mut input = ListCommits::new(target.repo.clone(), Some(target.revision.commit.clone()));
    if !target.path.is_empty() {
        input.path = Some(target.path.clone());
        input.follow = following;
    }
    input.author = (!filters.author.is_empty()).then(|| filters.author.clone());
    input.message = (!filters.q.is_empty()).then(|| filters.q.clone());
    input.page = match query.cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };

    let base = target.commits_url(&target.path);
    let (days, next_url, renamed_from, error, status) =
        match code::list_commits(&ctx, viewer.actor(), input).await {
            Ok(list) => {
                let renamed_from = list.path.filter(|p| *p != target.path);
                let emails: Vec<String> = list
                    .commits
                    .items
                    .iter()
                    .map(|c| c.author.email.clone())
                    .collect();
                // The accounts are a nicety: a failed lookup leaves plain names.
                let accounts = users::commit_authors(&ctx, viewer.actor(), &emails)
                    .await
                    .unwrap_or_default();
                let browse_path = if renamed_from.is_some() { "" } else { &target.path };
                let days = group(&target, &list.commits.items, &accounts, browse_path);
                let next_url = list
                    .commits
                    .next_cursor
                    .as_ref()
                    .map(|cursor| list_url(&base, &filters, Some(cursor.as_str())));
                (days, next_url, renamed_from, None, StatusCode::OK)
            }
            Err(Error::NotFound | Error::Unauthenticated | Error::Forbidden) => {
                return repo_header::failure(&Error::NotFound, &uri);
            }
            Err(error @ (Error::Invalid { .. } | Error::DeadlineExceeded)) => {
                let status = if matches!(error, Error::DeadlineExceeded) {
                    StatusCode::GATEWAY_TIMEOUT
                } else {
                    StatusCode::UNPROCESSABLE_ENTITY
                };
                let text = match &error {
                    Error::DeadlineExceeded => i18n::t("history.too_slow").into_owned(),
                    Error::Invalid { fields } if fields.iter().any(|f| f.field == "cursor") => {
                        i18n::t("history.bad_cursor").into_owned()
                    }
                    other => i18n::error_message(i18n::current(), other),
                };
                (Vec::new(), None, None, Some(text), status)
            }
            Err(error) => return repo_header::failure(&error, &uri),
        };

    let toggled = Filters {
        q: filters.q.clone(),
        author: filters.author.clone(),
        no_follow: !filters.no_follow,
    };
    let title_path = if target.path.is_empty() {
        String::new()
    } else {
        format!("{} · ", target.path)
    };
    let page = CommitsPage {
        shell,
        repo: target.header.clone(),
        code: CodeHeader::new(&target, false),
        title: i18n::tf2(
            "history.title",
            "path",
            &title_path,
            "repo",
            &format!("{}/{}", target.header.owner, target.header.name),
        ),
        path: target.path.clone(),
        renamed_from,
        filtered: !filters.q.is_empty() || !filters.author.is_empty(),
        q: filters.q.clone(),
        author: filters.author.clone(),
        follow_field: if filters.no_follow { "0" } else { "" },
        can_follow,
        following,
        follow_url: list_url(&base, &toggled, None),
        reset_url: base.clone(),
        action: base,
        days,
        next_url,
        error,
    };
    let mut response = render(&page);
    *response.status_mut() = status;
    // An error page must not be revalidated into a 304.
    finish(response, (status == StatusCode::OK).then_some(tag.as_str()))
}

/// Whether the page's path is a file (or link) at the reference: only then renames can be followed.
async fn is_file(ctx: &Ctx, viewer: &Viewer, target: &CodeTarget) -> bool {
    if target.path.is_empty() {
        return false;
    }
    match code::stat_path(
        ctx,
        viewer.actor(),
        target.repo.clone(),
        Some(&target.revision.commit),
        &target.path,
    )
    .await
    {
        Ok(stat) => matches!(
            stat.kind,
            EntryKind::File | EntryKind::Executable | EntryKind::Symlink
        ),
        Err(_) => false,
    }
}

/// Groups the commits by the day of their committer time.
fn group(
    target: &CodeTarget,
    commits: &[code::Commit],
    accounts: &[users::CommitAuthor],
    browse_path: &str,
) -> Vec<Day> {
    let mut days: Vec<Day> = Vec::new();
    for commit in commits {
        let label = commit.committer.time.map(i18n::date).unwrap_or_default();
        if days.last().is_none_or(|day| day.label != label) {
            days.push(Day {
                label,
                commits: Vec::new(),
            });
        }
        let account = accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(&commit.author.email))
            .map(|a| (a.user.clone(), format!("/{}", enc_path(&a.user))));
        let same = commit.committer.email.eq_ignore_ascii_case(&commit.author.email);
        let row = CommitRow {
            id: commit.id.clone(),
            short: commit.id.chars().take(8).collect(),
            url: target.commit_url(&commit.id),
            tree_url: src_link(
                &target.header.owner,
                &target.header.name,
                RefKind::Commit,
                &commit.id,
                browse_path,
            ),
            summary: commit.summary.clone(),
            merge: commit.parents.len() > 1,
            author: commit.author.name.clone(),
            account,
            committer: (!same).then(|| commit.committer.name.clone()),
            when: commit.committer.time.map(i18n::ago).unwrap_or_default(),
            when_title: commit.committer.time.map(i18n::datetime).unwrap_or_default(),
        };
        if let Some(day) = days.last_mut() {
            day.commits.push(row);
        }
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_urls_keep_the_filters() {
        let filters = Filters {
            q: "fix bug".into(),
            author: "alice".into(),
            no_follow: true,
        };
        assert_eq!(
            list_url("/a/b/commits/branch/main", &filters, Some("c1")),
            "/a/b/commits/branch/main?q=fix+bug&author=alice&follow=0&cursor=c1"
        );
        let none = Filters {
            q: String::new(),
            author: String::new(),
            no_follow: false,
        };
        assert_eq!(
            list_url("/a/b/commits/branch/main", &none, None),
            "/a/b/commits/branch/main"
        );
    }
}
