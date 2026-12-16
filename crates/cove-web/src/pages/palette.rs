//! The data of the command palette (E08.6): `GET /-/palette?q=<text>[&repo=<owner>/<name>]` answers JSON with
//! the best few repositories, issues, pull requests, people, and (with `repo`) the files and branches of that
//! repository. Everything comes from the services, so what the viewer may not read never appears. Failures
//! (not signed in where that is required, a repository that is not there) give an empty list: the palette
//! then still offers its fixed actions. The answer is never cached.

use axum::extract::{Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use cove_auth_web::Viewer;
use cove_core::code::{self, FindFiles, ListBranches};
use cove_core::issues::IssueKind;
use cove_core::repos::RepoRef;
use cove_core::search;
use cove_core::{Ctx, PageRequest};
use serde::{Deserialize, Serialize};

use crate::code_pages::{RefKind, src_link};

/// Hits per kind.
const PER_KIND: u32 = 5;
/// Files in the answer.
const FILES: u32 = 8;
const MAX_QUERY: usize = 100;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/-/palette", get(palette))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PaletteQuery {
    q: String,
    repo: String,
}

#[derive(Serialize)]
struct Item {
    kind: &'static str,
    title: String,
    detail: String,
    href: String,
}

#[derive(Serialize)]
struct Answer {
    items: Vec<Item>,
}

async fn palette(State(ctx): State<Ctx>, viewer: Viewer, Query(query): Query<PaletteQuery>) -> Response {
    let q: String = query.q.trim().chars().take(MAX_QUERY).collect();
    let mut items = Vec::new();
    if !q.is_empty() {
        let actor = viewer.actor();
        if let Some((owner, name)) = query.repo.split_once('/') {
            repository_items(&ctx, actor, owner, name, &q, &mut items).await;
        }
        if let Ok(all) = search::overview(&ctx, actor, &q, PER_KIND).await {
            for repo in &all.repositories.items {
                items.push(Item {
                    kind: "repository",
                    title: repo.full_name.clone(),
                    detail: repo.description.clone(),
                    href: format!("/{}", repo.full_name),
                });
            }
            for (list, kind) in [
                (&all.issues.items, "issue"),
                (&all.pull_requests.items, "pull_request"),
            ] {
                for found in list {
                    let repository = format!("{}/{}", found.repository.owner, found.repository.name);
                    let path = if found.issue.kind == IssueKind::PullRequest {
                        "pulls"
                    } else {
                        "issues"
                    };
                    items.push(Item {
                        kind,
                        title: found.issue.title.clone(),
                        detail: format!("{repository}#{}", found.issue.number),
                        href: format!("/{repository}/{path}/{}", found.issue.number),
                    });
                }
            }
            for user in &all.users.items {
                items.push(Item {
                    kind: "user",
                    title: user.name.clone(),
                    detail: user.display_name.clone(),
                    href: format!("/{}", user.name),
                });
            }
            for org in &all.organizations.items {
                items.push(Item {
                    kind: "organization",
                    title: org.name.clone(),
                    detail: org.display_name.clone(),
                    href: format!("/{}", org.name),
                });
            }
        }
    }
    let mut response = Json(Answer { items }).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The files (fuzzy path) and branches of the repository the user is looking at.
async fn repository_items(
    ctx: &Ctx,
    actor: &cove_core::Actor,
    owner: &str,
    name: &str,
    q: &str,
    items: &mut Vec<Item>,
) {
    let repo = RepoRef::name(owner, name);
    let Ok(found) = cove_core::repos::get_repository(ctx, actor, repo.clone()).await else {
        return;
    };
    let branch = found.default_branch.clone();
    if let Ok(files) = code::find_files(
        ctx,
        actor,
        FindFiles {
            repo: repo.clone(),
            rev: None,
            query: q.to_owned(),
            under: None,
            limit: Some(FILES),
        },
    )
    .await
    {
        for file in files.matches {
            items.push(Item {
                kind: "file",
                detail: format!("{}/{}", found.owner.name, found.name),
                href: src_link(
                    &found.owner.name,
                    &found.name,
                    RefKind::Branch,
                    &branch,
                    &file.path,
                ),
                title: file.path,
            });
        }
    }
    let page = PageRequest::first().with_limit(PER_KIND);
    if let Ok(branches) = code::list_branches(
        ctx,
        actor,
        ListBranches {
            repo,
            query: Some(q.to_owned()),
            divergence: false,
            page,
        },
    )
    .await
    {
        for found_branch in branches.items {
            items.push(Item {
                kind: "branch",
                detail: format!("{}/{}", found.owner.name, found.name),
                href: src_link(
                    &found.owner.name,
                    &found.name,
                    RefKind::Branch,
                    &found_branch.name,
                    "",
                ),
                title: found_branch.name,
            });
        }
    }
}
