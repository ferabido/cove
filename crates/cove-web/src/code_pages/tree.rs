//! The tree view (E07.15): `/{owner}/{repo}/src/{branch,tag,commit}/{ref}/{path}` for a directory, and the
//! deferred fragment `/{owner}/{repo}/-/last-commits`. The home page (`home.rs`) renders the root of the
//! default branch through [`serve`] as well.
//!
//! A listing is [`code::list_directory`] with the last commit of every entry, looked up through the
//! last-commit cache: when the cache answers completely the commits are in the page; otherwise the page
//! shows the entries without them and `#tree-list` carries `data-defer` with the URL of the fragment, which
//! the enhancement runtime loads (without JavaScript the same URL is a link under the listing). The
//! fragment is a complete page too (the runtime takes `#tree-list` from it): it waits a little for the
//! cache's job (up to three polls of 400 ms), and when the commits are still missing it defers once more
//! (`n` counts the rounds, at most [`MAX_ROUNDS`]) before it gives up with a note.
//!
//! The README is the first of `README.md`, `README.markdown`, `README.mdown`, `README.rst`, `README.txt`,
//! `README` (any case) on the page's entries, shown below the listing: Markdown through `cove-markup`
//! (relative links and images rewritten to this reference), anything else as plain text. A directory with
//! more than one page of entries shows the README only when it is on the first page.

use std::sync::LazyLock;
use std::time::Duration;

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{
    self, ContentKind, Directory, DirectoryEntry, EntryKind, LastCommitsStatus, ListCommits, ListDirectory,
    ReadFile,
};
use cove_core::{Ctx, Cursor, Error, PageRequest};
use cove_markup::{MarkdownRenderer, RenderContext};
use serde::Deserialize;

use super::{
    CodeHeader, CodeTarget, conditional, etag, finish, human_size, not_found, page_key, request_uri,
    resolve_target,
};
use crate::i18n;
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;
use crate::render;

/// Entries per page.
const PAGE_SIZE: u32 = 100;
/// The most a README shown on the page may be.
const README_BYTES: u64 = 512 * 1024;
/// How often the fragment polls the cache's job, and how long it waits between polls.
const POLLS: u32 = 3;
const POLL_WAIT: Duration = Duration::from_millis(400);
/// The fragment defers itself at most this many times.
pub(super) const MAX_ROUNDS: u32 = 3;

static MARKDOWN: LazyLock<MarkdownRenderer> = LazyLock::new(MarkdownRenderer::default);

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/src/{*rest}", get(src))
        .route("/{owner}/{repo}/-/last-commits", get(fragment))
}

#[derive(Default, Deserialize)]
struct TreeQuery {
    #[serde(default)]
    cursor: String,
}

async fn src(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, rest)): Path<(String, String, String)>,
    Query(query): Query<TreeQuery>,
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
    serve(
        &ctx,
        &viewer,
        target,
        &uri,
        &headers,
        Params {
            cursor: query.cursor,
            round: None,
            home: false,
        },
    )
    .await
}

#[derive(Default, Deserialize)]
struct FragmentQuery {
    #[serde(default)]
    kind: String,
    #[serde(default, rename = "ref")]
    reference: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    n: u32,
}

/// The listing of a directory with the last commits, waiting a little for them.
async fn fragment(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<FragmentQuery>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let rest = format!("{}/{}/{}", query.kind, query.reference, query.path);
    let target = match resolve_target(&ctx, &viewer, header, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    serve(
        &ctx,
        &viewer,
        target,
        &uri,
        &headers,
        Params {
            cursor: query.cursor,
            round: Some(query.n),
            home: false,
        },
    )
    .await
}

/// What distinguishes the requests that end in [`serve`].
pub(super) struct Params {
    pub(super) cursor: String,
    /// `Some(n)`: the deferred fragment, round `n`.
    pub(super) round: Option<u32>,
    /// The repository home (the root of the default branch).
    pub(super) home: bool,
}

#[derive(Template)]
#[template(path = "pages/code/tree.html")]
struct TreePage {
    shell: Shell,
    repo: RepoHeader,
    code: CodeHeader,
    title: String,
    latest: Option<LatestCommit>,
    /// The history of this directory (E07.20).
    history_url: String,
    entries: Vec<EntryRow>,
    /// The URL that loads the last commits (`data-defer` and the link without JavaScript).
    deferred: Option<String>,
    /// The commits are still missing and the fragment gave up.
    gave_up: bool,
    reload_url: String,
    next_url: Option<String>,
    readme: Option<Readme>,
    /// The language bar (home page only; empty when there is nothing to show).
    language_bar: String,
    /// The fragment that lists the viewer's recently pushed branches (E11.22): the home page of a repository
    /// with pull requests, for signed-in viewers.
    recent_url: Option<String>,
    /// The add-file links, for a viewer who may write to the branch.
    add: Option<AddLinks>,
    /// The fragment with the combined check state of the shown commit.
    ci_url: String,
    /// The fragment of the side column (home page only).
    side_url: Option<String>,
    /// Opens the palette in the repository (no JavaScript: the code search).
    search_url: String,
}

struct AddLinks {
    new_file: String,
    upload: String,
}

struct LatestCommit {
    short: String,
    url: String,
    summary: String,
    author: String,
    when: String,
    when_title: String,
}

struct RowCommit {
    summary: String,
    url: String,
    when: String,
    when_title: String,
}

struct EntryRow {
    name: String,
    /// The page of the entry; none for a submodule.
    url: Option<String>,
    /// `dir`, `file`, `exec`, `symlink` or `submodule`.
    class: &'static str,
    icon: &'static str,
    /// What the entry is, when it is not an ordinary file or directory ("Symbolic link").
    note: Option<String>,
    size: Option<String>,
    commit: Option<RowCommit>,
}

struct Readme {
    name: String,
    url: String,
    /// Sanitized HTML for Markdown.
    html: Option<String>,
    /// Plain text otherwise.
    text: Option<String>,
    truncated: bool,
}

/// Renders the page of `target`: the listing when its path is a directory, the file view otherwise.
pub(super) async fn serve(
    ctx: &Ctx,
    viewer: &Viewer,
    target: CodeTarget,
    uri: &str,
    headers: &HeaderMap,
    params: Params,
) -> Response {
    let shell = Shell::new(ctx, viewer, uri, "").await;
    let key = page_key(&shell, &target.header, uri);
    let tag = etag(&key, &target.revision.commit);
    if let Some(response) = conditional(headers, &tag) {
        return response;
    }
    let commit = target.revision.commit.clone();
    if !target.path.is_empty() {
        let stat = match code::stat_path(
            ctx,
            viewer.actor(),
            target.repo.clone(),
            Some(&commit),
            &target.path,
        )
        .await
        {
            Ok(stat) => stat,
            Err(Error::Invalid { .. }) => return not_found(),
            Err(error) => return repo_header::failure(&error, uri),
        };
        if stat.kind != EntryKind::Directory {
            return super::file::file_page(ctx, viewer, target, shell, stat, &tag, uri).await;
        }
    }
    directory_page(ctx, viewer, target, shell, uri, &tag, params).await
}

async fn directory_page(
    ctx: &Ctx,
    viewer: &Viewer,
    target: CodeTarget,
    shell: Shell,
    uri: &str,
    tag: &str,
    params: Params,
) -> Response {
    let commit = target.revision.commit.clone();
    let page = match params.cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let first_page = params.cursor.is_empty();
    let polls = if params.round.is_some() { POLLS } else { 0 };
    let mut round = 0;
    let directory: Directory = loop {
        let result = code::list_directory(
            ctx,
            viewer.actor(),
            ListDirectory {
                repo: target.repo.clone(),
                rev: Some(commit.clone()),
                path: target.path.clone(),
                last_commits: true,
                page: page.clone(),
            },
        )
        .await;
        match result {
            Ok(directory) if directory.last_commits == LastCommitsStatus::Incomplete && round < polls => {
                round += 1;
                tokio::time::sleep(POLL_WAIT).await;
            }
            Ok(directory) => break directory,
            Err(Error::Invalid { .. }) => return not_found(),
            Err(error) => return repo_header::failure(&error, uri),
        }
    };
    let incomplete = directory.last_commits == LastCommitsStatus::Incomplete;
    let next_round = params.round.map_or(1, |n| n + 1);
    let deferred_url = fragment_url(&target, &params.cursor, next_round);
    let (deferred, gave_up) = match (incomplete, params.round) {
        (false, _) => (None, false),
        (true, Some(n)) if n >= MAX_ROUNDS => (None, true),
        (true, _) => (Some(deferred_url.clone()), false),
    };

    let entries: Vec<EntryRow> = directory
        .entries
        .items
        .iter()
        .map(|entry| row(&target, entry))
        .collect();
    let next_url = directory.entries.next_cursor.as_ref().map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("{}?{query}", target.src_url(&target.path))
    });
    let latest = latest_commit(ctx, viewer, &target).await;
    let readme = if first_page {
        readme(ctx, viewer, &target, &directory.entries.items).await
    } else {
        None
    };
    let title = if target.path.is_empty() {
        format!("{}/{}", target.header.owner, target.header.name)
    } else {
        format!("{} · {}/{}", target.path, target.header.owner, target.header.name)
    };
    let show_clone = target.path.is_empty();
    let code = CodeHeader::new(&target, show_clone);
    let page = TreePage {
        shell,
        repo: target.header.clone(),
        code,
        title,
        latest,
        history_url: target.commits_url(&target.path),
        entries,
        deferred,
        gave_up,
        reload_url: deferred_url,
        next_url,
        readme,
        add: super::edit::ChangeLinks::of(&target).map(|links| AddLinks {
            new_file: links.new_file(&target.path),
            upload: links.upload(&target.path),
        }),
        recent_url: (params.home
            && target.header.signed_in
            && target.header.pulls_enabled
            && !target.header.archived
            && !target.header.empty)
            .then(|| target.header.path("/-/recent-pushes")),
        ci_url: ci_url(&target),
        side_url: params
            .home
            .then(|| target.header.path("/-/home-extras?part=side")),
        search_url: target.header.path("/search"),
        language_bar: if params.home {
            super::languages::language_bar(target.header.languages.as_ref())
        } else {
            String::new()
        },
    };
    // A page that still lacks the last commits is not final: it must not be revalidated into a 304.
    finish(render(&page), (!incomplete).then_some(tag))
}

/// The URL of the fragment that loads the last commits of `target`'s directory.
fn fragment_url(target: &CodeTarget, cursor: &str, round: u32) -> String {
    let mut pairs: Vec<(&str, String)> = vec![
        ("kind", target.kind.segment().to_owned()),
        ("ref", target.ref_name.clone()),
    ];
    if !target.path.is_empty() {
        pairs.push(("path", target.path.clone()));
    }
    if !cursor.is_empty() {
        pairs.push(("cursor", cursor.to_owned()));
    }
    pairs.push(("n", round.to_string()));
    let query = serde_urlencoded::to_string(pairs).unwrap_or_default();
    format!(
        "/{}/{}/-/last-commits?{query}",
        target.header.owner, target.header.name
    )
}

fn row(target: &CodeTarget, entry: &DirectoryEntry) -> EntryRow {
    let (class, icon, note) = match entry.kind {
        EntryKind::Directory => ("dir", "folder", None),
        EntryKind::File => ("file", "file", None),
        EntryKind::Executable => ("exec", "file-code", Some(i18n::t("code.executable").into_owned())),
        EntryKind::Symlink => (
            "symlink",
            "external-link",
            Some(i18n::t("code.symlink").into_owned()),
        ),
        EntryKind::Submodule => {
            let short: String = entry.id.chars().take(8).collect();
            (
                "submodule",
                "git-commit-horizontal",
                Some(i18n::tf("code.submodule_at", "id", &short)),
            )
        }
    };
    let url = (entry.kind != EntryKind::Submodule).then(|| target.src_url(&entry.path));
    EntryRow {
        name: entry.name.clone(),
        url,
        class,
        icon,
        note,
        size: match entry.kind {
            EntryKind::File | EntryKind::Executable => entry.size.map(human_size),
            _ => None,
        },
        commit: entry.last_commit.as_ref().map(|commit| RowCommit {
            summary: commit.summary.clone(),
            url: target.commit_url(&commit.id),
            when: commit.time.map(i18n::ago).unwrap_or_default(),
            when_title: commit.time.map(i18n::datetime).unwrap_or_default(),
        }),
    }
}

/// The newest commit that changed the directory (the tip for the root); none when it cannot be found in
/// time (the page does not depend on it).
async fn latest_commit(ctx: &Ctx, viewer: &Viewer, target: &CodeTarget) -> Option<LatestCommit> {
    let mut input = ListCommits::new(target.repo.clone(), Some(target.revision.commit.clone()));
    input.page = PageRequest::first().with_limit(1);
    if !target.path.is_empty() {
        input.path = Some(target.path.clone());
    }
    let list = code::list_commits(ctx, viewer.actor(), input).await.ok()?;
    let commit = list.commits.items.into_iter().next()?;
    Some(LatestCommit {
        short: commit.id.chars().take(8).collect(),
        url: target.commit_url(&commit.id),
        summary: commit.summary,
        author: commit.author.name,
        when: commit.committer.time.map(i18n::ago).unwrap_or_default(),
        when_title: commit.committer.time.map(i18n::datetime).unwrap_or_default(),
    })
}

/// The README of the listing, rendered.
async fn readme(
    ctx: &Ctx,
    viewer: &Viewer,
    target: &CodeTarget,
    entries: &[DirectoryEntry],
) -> Option<Readme> {
    const ORDER: [&str; 6] = [
        "readme.md",
        "readme.markdown",
        "readme.mdown",
        "readme.rst",
        "readme.txt",
        "readme",
    ];
    let (entry, _) = entries
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::File | EntryKind::Executable))
        .filter_map(|e| {
            let lower = e.name.to_lowercase();
            ORDER.iter().position(|n| *n == lower).map(|rank| (e, rank))
        })
        .min_by_key(|(_, rank)| *rank)?;
    let content = code::read_file(
        ctx,
        viewer.actor(),
        ReadFile {
            repo: target.repo.clone(),
            rev: Some(target.revision.commit.clone()),
            path: entry.path.clone(),
            lines: None,
            max_bytes: Some(README_BYTES),
        },
    )
    .await
    .ok()?;
    if content.kind != ContentKind::Text {
        return None;
    }
    let text = content.text?;
    let lower = entry.name.to_lowercase();
    let markdown = lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".mdown");
    let (html, text) = if markdown {
        let context = RenderContext::document(target.links(&target.path));
        let rendered = MARKDOWN.render(Some(&entry.id), &text, &context);
        (Some(rendered.html().to_owned()), None)
    } else {
        (None, Some(text))
    };
    Some(Readme {
        name: entry.name.clone(),
        url: target.src_url(&entry.path),
        html,
        text,
        truncated: content.truncated,
    })
}

/// The fragment that shows the combined check state of the commit of `target`.
pub(super) fn ci_url(target: &CodeTarget) -> String {
    let query = serde_urlencoded::to_string([("part", "ci"), ("rev", target.revision.commit.as_str())])
        .unwrap_or_default();
    target.header.path(&format!("/-/home-extras?{query}"))
}
