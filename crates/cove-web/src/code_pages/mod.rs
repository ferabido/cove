//! The code pages of a repository (M20): the home page and the tree view (E07.15), the ref switcher, the
//! clone widget and the page of an empty repository (E07.16). The file view, the raw endpoints and the
//! language statistics are written by other issues of the milestone on top of the pieces below.
//!
//! | Module | Content |
//! |---|---|
//! | `home` | `/{owner}/{repo}`: the default branch's root, or the empty-repository page |
//! | `tree` | `/{owner}/{repo}/src/{branch,tag,commit}/{ref}/{path}` for directories, and the deferred fragment `/{owner}/{repo}/-/last-commits` |
//! | `refs` | `/{owner}/{repo}/-/refs`: the branch and tag list of the switcher (a plain GET form) |
//! | `file` | the file view; **`file::file_page` is the contract of the file-view issue** (see below) |
//! | `branches` | `/{owner}/{repo}/branches` and `/tags`: the lists, create and delete (E07.25) |
//! | `edit` | the web editor, new file, upload, delete and rename (E07.28, E07.29) |
//! | `blame` | `/{owner}/{repo}/blame/{kind}/{ref}/{path}`: the streamed blame view (E07.26) |
//! | `commits` | `/{owner}/{repo}/commits/{kind}/{ref}/{path}`: the history (E07.20) |
//!
//! # URLs
//!
//! `/src/{kind}/{ref...}/{path...}` with `kind` one of `branch`, `tag`, `commit`. A reference may contain
//! slashes (`feature/alpha/one`), so the split between the reference and the path is found by asking the
//! service: the longest prefix of the segments (at most [`MAX_REF_SEGMENTS`]) that names an existing branch
//! (`refs/heads/..`) or tag (`refs/tags/..`) wins. A `commit` has exactly one segment (an object id, 4 hex
//! digits or more; the page continues under the full id).
//!
//! # For the file-view issue
//!
//! The tree route resolves the reference and stats the path. A **directory** is rendered here; **anything
//! else** (file, symbolic link, submodule) is handed to
//!
//! ```ignore
//! pub(crate) async fn file_page(ctx: &Ctx, viewer: &Viewer, target: CodeTarget, uri: &str,
//!                               headers: &HeaderMap, stat: PathStat) -> Response
//! ```
//!
//! in `file.rs` (this issue ships a placeholder; replace the file and its template
//! `templates/pages/code/file.html` completely). The helpers a code page uses:
//!
//! - [`CodeTarget`]: the repository header, the reference (`kind`, `ref_name`, resolved revision) and the
//!   path; `src_url(path)` / `raw_url(path)` / `ref_root_url()` build links that keep the reference, `links()`
//!   gives the `RepoLinks` for `cove-markup`.
//! - [`CodeHeader`] and `{% include "code/header.html" %}`: the bar with the ref switcher, the breadcrumb
//!   of the path and the clone widget. A page struct that includes it has the fields `repo: RepoHeader`
//!   (for `repo/header.html`, `repo.active == "code"`) and `code: CodeHeader`; build it with
//!   [`CodeHeader::new`] (`show_clone` false below the root).
//! - [`page_key`] / [`conditional`] / [`finish`]: conditional requests (below).
//! - [`enc_path`]: percent-encodes a path or ref name for a URL (keeps `/`).
//!
//! # Conditional requests (E24.8)
//!
//! A code page answers `304 Not Modified` for an unchanged tip. The `ETag` is a hash over
//! [`page_key`] (everything on the page that is not derived from the commit: instance name, the signed-in
//! user, their unread counter, the **CSRF token**, theme and language and form, the repository header's
//! state such as stars, watch level, visibility, default branch and clone URLs, the request URI) plus the
//! **commit id** and a bucket of 10 minutes (the pages show relative times) plus a stamp of the server
//! start (a new build never answers 304 for an old page). The CSRF token is in the key on purpose: the
//! page carries it in forms (star, watch, sign out), a token comes from the session (or from a seed cookie
//! for anonymous visitors, so it is stable once the cookie is stored), and a page cached for one session
//! must never be revalidated for another. The key is computed *before* any git work, so a 304 costs only the
//! header queries and the reference lookup. A page that is not final (the last commits are still being
//! computed) carries no `ETag`. A page that adds data not derived from the commit (say the language bar)
//! must add it to the key. Responses are `Cache-Control: private, no-cache` and `Vary: Cookie,
//! Accept-Language`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use cove_auth_web::Viewer;
use cove_core::code::{self, ResolvedRevision, RevisionKind};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error};
use cove_markup::RepoLinks;

use crate::i18n;
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;

mod archive;
mod blame;
mod branches;
mod commit;
mod commits;
mod compare;
pub(crate) mod diff;
mod edit;
pub(crate) mod file;
mod fragments;
mod home;
pub(crate) mod languages;
pub(crate) mod raw;
mod refs;
mod tree;

/// A reference name has at most this many segments in a URL (a longer one is not found).
pub(crate) const MAX_REF_SEGMENTS: usize = 8;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .merge(home::routes())
        .merge(fragments::routes())
        .merge(tree::routes())
        .merge(raw::routes())
        .merge(archive::routes())
        .merge(refs::routes())
        .merge(diff::routes())
        .merge(commit::routes())
        .merge(compare::routes())
        .merge(commits::routes())
        .merge(branches::routes())
        .merge(blame::routes())
        .merge(edit::routes())
}

/// What a reference in a URL is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefKind {
    Branch,
    Tag,
    Commit,
}

impl RefKind {
    /// The URL segment.
    pub(crate) fn segment(self) -> &'static str {
        match self {
            RefKind::Branch => "branch",
            RefKind::Tag => "tag",
            RefKind::Commit => "commit",
        }
    }

    pub(crate) fn parse(segment: &str) -> Option<RefKind> {
        match segment {
            "branch" => Some(RefKind::Branch),
            "tag" => Some(RefKind::Tag),
            "commit" => Some(RefKind::Commit),
            _ => None,
        }
    }

    /// The icon of the switcher.
    pub(crate) fn icon(self) -> &'static str {
        match self {
            RefKind::Branch => "git-branch",
            RefKind::Tag => "tag",
            RefKind::Commit => "git-commit-horizontal",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            RefKind::Branch => "code.kind_branch",
            RefKind::Tag => "code.kind_tag",
            RefKind::Commit => "code.kind_commit",
        }
    }
}

/// Where a code page is: the repository, the reference and the path.
pub(crate) struct CodeTarget {
    pub(crate) repo: RepoRef,
    pub(crate) header: RepoHeader,
    pub(crate) kind: RefKind,
    /// The branch or tag name, or the full commit id: what the URLs carry.
    pub(crate) ref_name: String,
    /// The reference resolved to a commit.
    pub(crate) revision: ResolvedRevision,
    /// The path inside the repository (no slashes at the ends; empty for the root).
    pub(crate) path: String,
}

impl CodeTarget {
    /// `/{owner}/{repo}/{route}/{kind}/{ref}` (route `src` or `raw`), without the path.
    fn base(&self, route: &str) -> String {
        format!(
            "/{}/{}/{route}/{}/{}",
            self.header.owner,
            self.header.name,
            self.kind.segment(),
            enc_path(&self.ref_name)
        )
    }

    /// The root of the reference: `/{owner}/{repo}/src/{kind}/{ref}`.
    pub(crate) fn ref_root_url(&self) -> String {
        self.base("src")
    }

    /// The page of `path` at this reference (a directory or a file).
    pub(crate) fn src_url(&self, path: &str) -> String {
        join(&self.base("src"), path)
    }

    /// The raw content of `path` at this reference.
    #[allow(dead_code, reason = "used by the file view and the raw endpoints")]
    pub(crate) fn raw_url(&self, path: &str) -> String {
        join(&self.base("raw"), path)
    }

    /// The bases a document of `dir` resolves its relative links against.
    pub(crate) fn links(&self, dir: &str) -> RepoLinks {
        RepoLinks {
            blob_base: self.base("src"),
            tree_base: self.base("src"),
            raw_base: self.base("raw"),
            dir: dir.to_owned(),
        }
    }

    /// The same path at another reference, for the switcher.
    pub(crate) fn url_at(&self, kind: RefKind, name: &str, path: &str) -> String {
        src_link(&self.header.owner, &self.header.name, kind, name, path)
    }

    /// The history of `path` at this reference: `/{owner}/{repo}/commits/{kind}/{ref}/{path}` (E07.20).
    pub(crate) fn commits_url(&self, path: &str) -> String {
        join(&self.base("commits"), path)
    }

    /// The blame view of the file `path` at this reference: `/{owner}/{repo}/blame/{kind}/{ref}/{path}`
    /// (E07.26).
    pub(crate) fn blame_url(&self, path: &str) -> String {
        join(&self.base("blame"), path)
    }

    /// The commit page of `id` (the page itself belongs to the history issues).
    pub(crate) fn commit_url(&self, id: &str) -> String {
        format!("/{}/{}/commit/{id}", self.header.owner, self.header.name)
    }
}

/// `/{owner}/{repo}/src/{kind}/{name}/{path}`.
pub(crate) fn src_link(owner: &str, repo: &str, kind: RefKind, name: &str, path: &str) -> String {
    join(
        &format!("/{owner}/{repo}/src/{}/{}", kind.segment(), enc_path(name)),
        path,
    )
}

fn join(base: &str, path: &str) -> String {
    if path.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{}", enc_path(path))
    }
}

/// Percent-encodes a path or a reference name for a URL; `/` and the unreserved characters stay.
pub(crate) fn enc_path(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(char::from(byte));
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// One step of the breadcrumb.
pub(crate) struct Crumb {
    pub(crate) name: String,
    /// `None` for the last step (the page itself).
    pub(crate) url: Option<String>,
}

/// What the code bar (`code/header.html`) shows.
pub(crate) struct CodeHeader {
    /// `branch`, `tag` or `commit`.
    pub(crate) kind: &'static str,
    pub(crate) icon: &'static str,
    /// The text of the kind ("Branch").
    pub(crate) kind_label: String,
    /// The branch or tag name, or the short commit id.
    pub(crate) ref_label: String,
    /// The repository name (the first step of the breadcrumb).
    pub(crate) root_name: String,
    pub(crate) root_url: String,
    pub(crate) crumbs: Vec<Crumb>,
    /// The default branch at the same path, unless the page is on it.
    pub(crate) default_url: Option<String>,
    pub(crate) default_branch: String,
    /// The list of the switcher, loaded on demand (or by the refs page).
    pub(crate) refs: refs::RefList,
    pub(crate) show_clone: bool,
    pub(crate) clone_http: String,
    pub(crate) clone_ssh: String,
    /// The fragment with the number of branches and tags (the code bar).
    pub(crate) counts_url: String,
}

impl CodeHeader {
    /// The bar for `target`. `show_clone`: the clone widget (the repository root).
    pub(crate) fn new(target: &CodeTarget, show_clone: bool) -> CodeHeader {
        let on_default = target.kind == RefKind::Branch && target.ref_name == target.header.default_branch;
        let mut crumbs = Vec::new();
        let parts: Vec<&str> = target.path.split('/').filter(|p| !p.is_empty()).collect();
        for (index, part) in parts.iter().enumerate() {
            let url = (index + 1 < parts.len()).then(|| target.src_url(&parts[..=index].join("/")));
            crumbs.push(Crumb {
                name: (*part).to_owned(),
                url,
            });
        }
        let ref_label = match target.kind {
            RefKind::Commit => target.ref_name.chars().take(8).collect(),
            _ => target.ref_name.clone(),
        };
        let list_kind = if target.kind == RefKind::Tag {
            "tag"
        } else {
            "branch"
        };
        CodeHeader {
            kind: target.kind.segment(),
            icon: target.kind.icon(),
            kind_label: i18n::t(target.kind.label_key()).into_owned(),
            ref_label,
            root_name: target.header.name.clone(),
            root_url: target.ref_root_url(),
            crumbs,
            default_url: (!on_default)
                .then(|| target.url_at(RefKind::Branch, &target.header.default_branch, &target.path)),
            default_branch: target.header.default_branch.clone(),
            refs: refs::RefList::closed(target, list_kind),
            show_clone,
            clone_http: target.header.clone_http.clone(),
            clone_ssh: target.header.clone_ssh.clone(),
            counts_url: target.header.path("/-/home-extras?part=counts"),
        }
    }
}

/// The response for a reference or path that does not exist: a plain 404.
pub(crate) fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// Resolves the `{kind}/{ref...}/{path...}` of a URL to a [`CodeTarget`], or the response to give instead.
pub(crate) async fn resolve_target(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    rest: &str,
    uri: &str,
) -> Result<CodeTarget, Response> {
    let repo = header.repo_ref();
    let mut segments = rest.split('/');
    let kind = segments.next().and_then(RefKind::parse).ok_or_else(not_found)?;
    let segments: Vec<&str> = segments.collect();
    // `a//b` and a trailing `/` are not part of any name; only the end may be empty.
    let trimmed: &[&str] = match segments.split_last() {
        Some((&"", head)) => head,
        _ => &segments,
    };
    if trimmed.is_empty() || trimmed.iter().any(|s| s.is_empty()) {
        return Err(not_found());
    }
    let ask = |spec: String| {
        let repo = repo.clone();
        async move { code::resolve_revision(ctx, viewer.actor(), repo, Some(&spec)).await }
    };
    let fail = |error: Error| repo_header::failure(&error, uri);
    let (ref_name, revision, used) = match kind {
        RefKind::Commit => {
            let spec = trimmed[0];
            if spec.len() < 4 || !spec.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(not_found());
            }
            match ask(spec.to_ascii_lowercase()).await {
                Ok(revision) if revision.kind == RevisionKind::Commit => {
                    (revision.commit.clone(), revision, 1)
                }
                Ok(_) => return Err(not_found()),
                Err(Error::Invalid { .. }) => return Err(not_found()),
                Err(error) => return Err(fail(error)),
            }
        }
        RefKind::Branch | RefKind::Tag => {
            let prefix = if kind == RefKind::Branch {
                "refs/heads/"
            } else {
                "refs/tags/"
            };
            let longest = trimmed.len().min(MAX_REF_SEGMENTS);
            let mut found = None;
            for used in (1..=longest).rev() {
                let name = trimmed[..used].join("/");
                match ask(format!("{prefix}{name}")).await {
                    Ok(revision) => {
                        found = Some((name, revision, used));
                        break;
                    }
                    Err(Error::Invalid { .. }) => continue,
                    Err(error) => return Err(fail(error)),
                }
            }
            found.ok_or_else(not_found)?
        }
    };
    let path = trimmed[used..].join("/");
    Ok(CodeTarget {
        repo,
        header,
        kind,
        ref_name,
        revision,
        path,
    })
}

// ---------------------------------------------------------------------------------------------------
// Conditional requests

static STARTED: LazyLock<u64> = LazyLock::new(|| {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
});

/// The part of a page's `ETag` that does not come from the commit (see the module documentation).
pub(crate) fn page_key(shell: &Shell, repo: &RepoHeader, uri: &str) -> String {
    let locale = i18n::current();
    let user = shell.user.as_ref().map_or("", |u| u.name.as_str());
    let watch = repo
        .watch
        .as_ref()
        .map_or(String::new(), |w| format!("{}/{}/{}", w.level, w.csrf, w.back));
    [
        uri.to_owned(),
        shell.instance_name.clone(),
        user.to_owned(),
        shell.unread.to_string(),
        shell.csrf.clone(),
        crate::prefs::theme_attribute().to_owned(),
        locale.code().to_owned(),
        locale.form().unwrap_or("").to_owned(),
        repo.visibility_class.to_owned(),
        repo.archived.to_string(),
        repo.can_write.to_string(),
        repo.star_count.to_string(),
        repo.starred.to_string(),
        repo.signed_in.to_string(),
        repo.return_to.clone(),
        watch,
        repo.default_branch.clone(),
        repo.empty.to_string(),
        repo.clone_http.clone(),
        repo.clone_ssh.clone(),
        repo.description.clone(),
        repo.owner.clone(),
        repo.name.clone(),
        // The language bar of the home page is not derived from the commit being shown.
        repo.languages
            .as_ref()
            .map_or(String::new(), |l| l.commit.clone()),
    ]
    .join("|")
}

/// The `ETag` of a page: [`page_key`], the commit and the time bucket.
pub(crate) fn etag(key: &str, commit: &str) -> String {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    commit.hash(&mut hasher);
    let bucket = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 600);
    bucket.hash(&mut hasher);
    STARTED.hash(&mut hasher);
    format!("W/\"{:016x}\"", hasher.finish())
}

fn vary(headers: &mut HeaderMap) {
    headers.insert(header::VARY, HeaderValue::from_static("Cookie, Accept-Language"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
}

/// `Some(304)` when the request's `If-None-Match` names `etag`.
pub(crate) fn conditional(request: &HeaderMap, etag: &str) -> Option<Response> {
    let sent = request.get(header::IF_NONE_MATCH)?.to_str().ok()?;
    let bare = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    let ours = bare(etag);
    let matches = sent.trim() == "*" || sent.split(',').any(|tag| bare(tag) == ours);
    if !matches {
        return None;
    }
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    if let Ok(value) = HeaderValue::from_str(etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    vary(response.headers_mut());
    Some(response)
}

/// Adds the cache headers to a rendered page: with `etag` for a final page, else only `private, no-cache`.
pub(crate) fn finish(mut response: Response, etag: Option<&str>) -> Response {
    if let Some(value) = etag.and_then(|e| HeaderValue::from_str(e).ok()) {
        response.headers_mut().insert(header::ETAG, value);
    }
    vary(response.headers_mut());
    response
}

/// A file size as the listing shows it (`1.5 KiB`).
pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// The path and query of a request, for links and the way back after signing in.
pub(crate) fn request_uri(uri: &axum::http::Uri) -> String {
    uri.path_and_query().map_or("/", |p| p.as_str()).to_owned()
}
