//! The repository home (E07.15, E07.16): `/{owner}/{repo}` is the root of the default branch, rendered by the
//! tree view; a repository without references shows the page with the push instructions.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{self, ListBranches};
use cove_core::{Ctx, PageRequest};
use serde::Deserialize;

use super::tree::{Params, serve};
use super::{finish, request_uri, resolve_target};
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}", get(home))
}

#[derive(Default, Deserialize)]
struct HomeQuery {
    #[serde(default)]
    cursor: String,
}

#[derive(Template)]
#[template(path = "pages/code/empty.html")]
struct EmptyPage {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    /// The visitor may push.
    can_push: bool,
    clone_http: String,
    clone_ssh: String,
    /// The URL to push to in the instructions: SSH when the instance has it, else HTTP.
    push_url: String,
    branch: String,
    name: String,
}

async fn home(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<HomeQuery>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let mut rest = format!("branch/{}", header.default_branch);
    let mut resolved = resolve_target(&ctx, &viewer, header.clone(), &rest, &uri).await;
    if matches!(&resolved, Err(response) if response.status() == StatusCode::NOT_FOUND) {
        // The default branch does not exist: an empty repository, or a `HEAD` that points nowhere.
        let branches = code::list_branches(
            &ctx,
            viewer.actor(),
            ListBranches {
                repo: header.repo_ref(),
                query: None,
                divergence: false,
                page: PageRequest::first().with_limit(1),
            },
        )
        .await;
        match branches {
            Ok(page) => match page.items.into_iter().next() {
                None => return empty_page(&ctx, &viewer, header, &uri).await,
                Some(first) => {
                    rest = format!("branch/{}", first.name);
                    resolved = resolve_target(&ctx, &viewer, header, &rest, &uri).await;
                }
            },
            Err(error) => return repo_header::failure(&error, &uri),
        }
    }
    let target = match resolved {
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
            home: true,
        },
    )
    .await
}

/// The page of a repository without references: how to push the first commit.
async fn empty_page(ctx: &Ctx, viewer: &Viewer, header: RepoHeader, uri: &str) -> Response {
    let shell = Shell::new(ctx, viewer, uri, "").await;
    let push_url = if header.clone_ssh.is_empty() {
        header.clone_http.clone()
    } else {
        header.clone_ssh.clone()
    };
    let page = EmptyPage {
        shell,
        title: format!("{}/{}", header.owner, header.name),
        can_push: header.can_write,
        clone_http: header.clone_http.clone(),
        clone_ssh: header.clone_ssh.clone(),
        push_url,
        branch: header.default_branch.clone(),
        name: header.name.clone(),
        repo: header,
    };
    // Never cached: the first push changes the page without changing any commit.
    finish(render(&page), None)
}
