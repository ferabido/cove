//! The ref switcher (E07.16): `/{owner}/{repo}/-/refs`, the list of branches or tags with a filter. It is a
//! plain `GET` form and plain links, so it works without JavaScript; the code pages' switcher links to it,
//! and with JavaScript loads the same list into the open panel (`#ref-list`, a deferred fragment).
//!
//! Query: `kind` (`branch` or `tag`), `q` (the filter, a substring of the name), `rk`/`ref` (the reference
//! the visitor is on, to mark it), `path` (kept in the links), `cursor`. The default branch comes first
//! when it matches the filter; a page lists at most [`PAGE_SIZE`] names.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{self, ListBranches, ListTags};
use cove_core::{Ctx, Cursor, PageRequest};
use serde::Deserialize;

use super::{CodeTarget, RefKind, request_uri, src_link};
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;
use crate::render;

/// Names per page.
const PAGE_SIZE: u32 = 50;
/// The longest filter text looked at.
const MAX_QUERY: usize = 128;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/-/refs", get(page))
}

/// One name of the list.
pub(crate) struct RefItem {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) is_default: bool,
    pub(crate) current: bool,
}

/// The list of the switcher: the form (always) and the names (when loaded).
pub(crate) struct RefList {
    /// `branch` or `tag`.
    pub(crate) kind: &'static str,
    pub(crate) is_branch: bool,
    pub(crate) loaded: bool,
    /// Links and forms swap in place (the refs page) instead of navigating (the panel).
    pub(crate) swap: bool,
    pub(crate) query: String,
    pub(crate) items: Vec<RefItem>,
    pub(crate) next_url: Option<String>,
    /// The form's action.
    pub(crate) action: String,
    /// The reference the visitor is on: kind, name, path (hidden fields of the form).
    pub(crate) rk: &'static str,
    pub(crate) current: String,
    pub(crate) path: String,
    pub(crate) branches_url: String,
    pub(crate) tags_url: String,
    /// What the panel loads.
    pub(crate) list_url: String,
    /// The page that lists every branch or tag with details (E07.25).
    pub(crate) all_url: String,
}

/// The URL of the list page.
#[allow(clippy::too_many_arguments, reason = "the pieces of one URL")]
fn list_url(
    owner: &str,
    repo: &str,
    kind: &str,
    rk: &str,
    current: &str,
    path: &str,
    query: &str,
    cursor: Option<&str>,
) -> String {
    let mut pairs = vec![("kind", kind), ("rk", rk), ("ref", current)];
    for (name, value) in [("path", path), ("q", query)] {
        if !value.is_empty() {
            pairs.push((name, value));
        }
    }
    if let Some(cursor) = cursor {
        pairs.push(("cursor", cursor));
    }
    let query = serde_urlencoded::to_string(pairs).unwrap_or_default();
    format!("/{owner}/{repo}/-/refs?{query}")
}

impl RefList {
    /// The icon of the names.
    pub(crate) fn kind_icon(&self) -> &'static str {
        if self.is_branch { "git-branch" } else { "tag" }
    }

    #[allow(clippy::too_many_arguments, reason = "the pieces of one URL")]
    fn new(
        owner: &str,
        repo: &str,
        kind: &'static str,
        rk: &'static str,
        current: &str,
        path: &str,
        query: &str,
        loaded: bool,
        swap: bool,
    ) -> RefList {
        let url = |kind: &str| list_url(owner, repo, kind, rk, current, path, "", None);
        RefList {
            kind,
            is_branch: kind == "branch",
            loaded,
            swap,
            query: query.to_owned(),
            items: Vec::new(),
            next_url: None,
            action: format!("/{owner}/{repo}/-/refs"),
            rk,
            current: current.to_owned(),
            path: path.to_owned(),
            branches_url: url("branch"),
            tags_url: url("tag"),
            list_url: list_url(owner, repo, kind, rk, current, path, "", None),
            all_url: format!(
                "/{owner}/{repo}/{}",
                if kind == "tag" { "tags" } else { "branches" }
            ),
        }
    }

    /// The list of a code page's panel: only the form and the links, the names come on demand.
    pub(super) fn closed(target: &CodeTarget, kind: &'static str) -> RefList {
        RefList::new(
            &target.header.owner,
            &target.header.name,
            kind,
            target.kind.segment(),
            &target.ref_name,
            &target.path,
            "",
            false,
            false,
        )
    }
}

#[derive(Default, Deserialize)]
struct RefsQuery {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    rk: String,
    #[serde(default, rename = "ref")]
    current: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    cursor: String,
}

/// What the template of `code/ref_list.html` reads as `code`.
struct Holder {
    refs: RefList,
}

#[derive(Template)]
#[template(path = "pages/code/refs.html")]
struct RefsPage {
    shell: Shell,
    repo: RepoHeader,
    code: Holder,
    back_url: String,
}

async fn page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<RefsQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let (kind, is_tag) = if query.kind == "tag" {
        ("tag", true)
    } else {
        ("branch", false)
    };
    let rk = match RefKind::parse(&query.rk) {
        Some(kind) => kind.segment(),
        None => "branch",
    };
    let filter: String = query.q.trim().chars().take(MAX_QUERY).collect();
    let current_kind = RefKind::parse(rk).unwrap_or(RefKind::Branch);
    let page = match query.cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let first_page = query.cursor.is_empty();
    let repo = header.repo_ref();
    let want_query = (!filter.is_empty()).then(|| filter.clone());
    // (name, is_default) in the order of the service.
    type Found = Result<(Vec<(String, bool)>, Option<Cursor>), cove_core::Error>;
    let found: Found = if is_tag {
        code::list_tags(
            &ctx,
            viewer.actor(),
            ListTags {
                repo,
                query: want_query,
                divergence: false,
                page,
            },
        )
        .await
        .map(|p| {
            (
                p.items.into_iter().map(|t| (t.name, false)).collect(),
                p.next_cursor,
            )
        })
    } else {
        code::list_branches(
            &ctx,
            viewer.actor(),
            ListBranches {
                repo,
                query: want_query,
                divergence: false,
                page,
            },
        )
        .await
        .map(|p| {
            (
                p.items.into_iter().map(|b| (b.name, b.is_default)).collect(),
                p.next_cursor,
            )
        })
    };
    let (mut names, next) = match found {
        Ok(found) => found,
        Err(cove_core::Error::Invalid { .. }) => (Vec::new(), None),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    // The default branch first: on the first page when it matches the filter; elsewhere it is left out.
    if !is_tag {
        let default = header.default_branch.clone();
        names.retain(|(name, _)| *name != default);
        if first_page && (filter.is_empty() || default.contains(&filter)) {
            names.insert(0, (default, true));
        }
    }
    let item_kind = if is_tag { RefKind::Tag } else { RefKind::Branch };
    let mut list = RefList::new(
        &header.owner,
        &header.name,
        kind,
        rk,
        &query.current,
        &query.path,
        &filter,
        true,
        true,
    );
    list.items = names
        .into_iter()
        .map(|(name, is_default)| RefItem {
            url: src_link(&header.owner, &header.name, item_kind, &name, &query.path),
            current: item_kind == current_kind && name == query.current,
            name,
            is_default,
        })
        .collect();
    list.next_url = next.map(|cursor| {
        list_url(
            &header.owner,
            &header.name,
            kind,
            rk,
            &query.current,
            &query.path,
            &filter,
            Some(cursor.as_str()),
        )
    });
    let back_url = if query.current.is_empty() {
        format!("/{}/{}", header.owner, header.name)
    } else {
        src_link(
            &header.owner,
            &header.name,
            current_kind,
            &query.current,
            &query.path,
        )
    };
    render(&RefsPage {
        shell,
        repo: header,
        code: Holder { refs: list },
        back_url,
    })
}
