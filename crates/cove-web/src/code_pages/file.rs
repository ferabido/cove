//! The file view: **a placeholder**. The issue that builds the file view (and the raw endpoints) replaces this
//! file and `templates/pages/code/file.html` completely; the contract is [`file_page`], called by the tree
//! route for every path that is not a directory (see the module documentation of `code_pages`).

use askama::Template;
use axum::response::Response;
use cove_auth_web::Viewer;
use cove_core::Ctx;
use cove_core::code::PathStat;

use super::{CodeHeader, CodeTarget, finish};
use crate::pages::repo_header::RepoHeader;
use crate::pages::shell::Shell;
use crate::render;

#[derive(Template)]
#[template(path = "pages/code/file.html")]
struct FilePage {
    shell: Shell,
    repo: RepoHeader,
    code: CodeHeader,
    title: String,
    kind: String,
    size: String,
}

/// The page of a path that is a file, a symbolic link or a submodule at the revision of `target`. `stat` is
/// what `code::stat_path` said, `etag` the tag of this page (the tree route has already answered a matching
/// `If-None-Match` with 304; hand it to `finish` for a final page), `uri` the request's path and query.
pub(crate) async fn file_page(
    _ctx: &Ctx,
    _viewer: &Viewer,
    target: CodeTarget,
    shell: Shell,
    stat: PathStat,
    etag: &str,
    _uri: &str,
) -> Response {
    let page = FilePage {
        shell,
        repo: target.header.clone(),
        code: CodeHeader::new(&target, false),
        title: format!("{} · {}/{}", target.path, target.header.owner, target.header.name),
        kind: format!("{:?}", stat.kind),
        size: stat.size.to_string(),
    };
    finish(render(&page), Some(etag))
}
