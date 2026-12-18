//! Small deferred fragments of the code pages (design redesign): the facts of the repository home that are
//! not worth a query on every page view, and the file tree of the file view.
//!
//! - `GET /{owner}/{repo}/-/home-extras?part=side|counts|ci[&rev=]`: the side column of the home page
//!   (`side`: releases, milestones, contributors), the number of branches and tags (`counts`), the combined
//!   check state of `rev` (`ci`). Each part is its own request with its own services; a failure leaves the
//!   element empty.
//! - `GET /{owner}/{repo}/-/file-tree?kind=&ref=&path=`: the tree of the file view, the root directory and
//!   the directories on the way to `path` opened.
//!
//! Both answer a small complete page (the runtime takes the element with the id of the placeholder).

use std::collections::VecDeque;

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{self, EntryKind, ListBranches, ListDirectory, ListTags};
use cove_core::issues::{self, IssueState};
use cove_core::releases::{self, Drafts, ListReleases};
use cove_core::statuses::{self, CommitState};
use cove_core::{Ctx, PageRequest};
use serde::Deserialize;

use super::{enc_path, not_found, request_uri, resolve_target};
use crate::i18n;
use crate::pages::repo_header;
use crate::render;

/// Branches and tags are counted up to this many.
const COUNT_LIMIT: u32 = 100;
/// Entries of a directory in the file tree.
const TREE_ENTRIES: u32 = 200;
/// Directories on the way to the file that are opened.
const TREE_DEPTH: usize = 8;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/-/home-extras", get(home_extras))
        .route("/{owner}/{repo}/-/file-tree", get(file_tree))
}

#[derive(Deserialize)]
struct ExtrasQuery {
    part: String,
    #[serde(default)]
    rev: String,
}

struct ReleaseItem {
    tag: String,
    url: String,
    latest: bool,
}

struct MilestoneItem {
    title: String,
    url: String,
}

struct Person {
    name: String,
    initial: char,
}

#[derive(Default)]
struct Side {
    release_count: i64,
    releases_url: String,
    latest: Option<ReleaseItem>,
    milestones: Vec<MilestoneItem>,
    people: Vec<Person>,
    insights_url: String,
}

struct Counts {
    branches: String,
    branches_url: String,
    tags: String,
    tags_url: String,
}

struct Ci {
    class: &'static str,
    title: String,
}

#[derive(Template)]
#[template(path = "pages/code/frag_extras.html")]
struct ExtrasPage {
    part: String,
    side: Side,
    counts: Option<Counts>,
    ci: Option<Ci>,
}

async fn home_extras(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ExtrasQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let actor = viewer.actor();
    let repo = header.repo_ref();
    let mut page = ExtrasPage {
        part: query.part.clone(),
        side: Side::default(),
        counts: None,
        ci: None,
    };
    match query.part.as_str() {
        "side" => {
            page.side.releases_url = header.path("/releases");
            page.side.insights_url = header.path("/insights");
            if header.releases_enabled {
                page.side.release_count = releases::count_releases(&ctx, actor, repo.clone())
                    .await
                    .map_or(0, i64::from);
                if page.side.release_count > 0
                    && let Ok(found) = releases::list_releases(
                        &ctx,
                        actor,
                        ListReleases {
                            repo: repo.clone(),
                            drafts: Drafts::Hide,
                            prerelease: None,
                            page: PageRequest::first().with_limit(1),
                        },
                    )
                    .await
                    && let Some(release) = found.items.into_iter().next()
                {
                    page.side.latest = Some(ReleaseItem {
                        url: header.path(&format!("/releases/tag/{}", enc_path(&release.tag_name))),
                        tag: release.tag_name,
                        latest: release.latest,
                    });
                }
            }
            if header.issues_enabled
                && let Ok(found) = issues::list_milestones(
                    &ctx,
                    actor,
                    repo.clone(),
                    Some(IssueState::Open),
                    PageRequest::first().with_limit(5),
                )
                .await
            {
                page.side.milestones = found
                    .items
                    .into_iter()
                    .map(|m| MilestoneItem {
                        url: header.path(&format!("/milestones/{}", m.id)),
                        title: m.title,
                    })
                    .collect();
            }
            if let Ok(view) = cove_core::insights::get_repository_insights(&ctx, actor, repo.clone()).await
                && let Some(insights) = view.insights
            {
                page.side.people = insights
                    .contributors
                    .into_iter()
                    .take(12)
                    .map(|c| Person {
                        initial: c.name.chars().next().unwrap_or('?'),
                        name: c.name,
                    })
                    .collect();
            }
        }
        "counts" => {
            let branches = code::list_branches(
                &ctx,
                actor,
                ListBranches {
                    repo: repo.clone(),
                    query: None,
                    divergence: false,
                    page: PageRequest::first().with_limit(COUNT_LIMIT),
                },
            )
            .await;
            let tags = code::list_tags(
                &ctx,
                actor,
                ListTags {
                    repo: repo.clone(),
                    query: None,
                    divergence: false,
                    page: PageRequest::first().with_limit(COUNT_LIMIT),
                },
            )
            .await;
            if let (Ok(branches), Ok(tags)) = (branches, tags) {
                page.counts = Some(Counts {
                    branches: count_text(
                        "home.branches",
                        "home.branches_more",
                        branches.items.len(),
                        branches.next_cursor.is_some(),
                    ),
                    branches_url: header.path("/branches"),
                    tags: count_text(
                        "home.tags",
                        "home.tags_more",
                        tags.items.len(),
                        tags.next_cursor.is_some(),
                    ),
                    tags_url: header.path("/tags"),
                });
            }
        }
        "ci" => {
            if !query.rev.is_empty()
                && let Ok(status) = statuses::get_combined_status(&ctx, actor, repo, &query.rev).await
                && status.total_count > 0
            {
                let (class, key) = match status.state {
                    CommitState::Success | CommitState::Skipped => ("open", "home.ci_success"),
                    CommitState::Failure | CommitState::Error | CommitState::Warning => {
                        ("closed", "home.ci_failure")
                    }
                    CommitState::Running => ("running", "home.ci_running"),
                    CommitState::Pending => ("running", "home.ci_pending"),
                };
                page.ci = Some(Ci {
                    class,
                    title: i18n::t(key).into_owned(),
                });
            }
        }
        _ => return not_found(),
    }
    render(&page)
}

fn count_text(key: &str, more_key: &str, n: usize, more: bool) -> String {
    let n = i64::try_from(n).unwrap_or(i64::MAX);
    if more {
        i18n::tf(more_key, "n", &n.to_string())
    } else {
        i18n::tn(key, n)
    }
}

// ---------------------------------------------------------------------------------------------------
// The file tree

#[derive(Deserialize)]
struct TreeQuery {
    kind: String,
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    path: String,
}

struct TreeRow {
    name: String,
    url: String,
    depth: usize,
    dir: bool,
    open: bool,
    current: bool,
}

#[derive(Template)]
#[template(path = "pages/code/frag_tree.html")]
struct TreePage {
    rows: Vec<TreeRow>,
    label: String,
}

async fn file_tree(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<TreeQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let rest = format!("{}/{}/", query.kind, query.reference);
    let target = match resolve_target(&ctx, &viewer, header, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let wanted: Vec<&str> = query.path.split('/').filter(|p| !p.is_empty()).collect();
    // One listing per level: the root and every directory on the way to the file.
    let mut levels: Vec<(Vec<TreeRow>, Option<usize>)> = Vec::new();
    let mut dir = String::new();
    for depth in 0..=wanted.len().min(TREE_DEPTH) {
        let listing = code::list_directory(
            &ctx,
            viewer.actor(),
            ListDirectory {
                repo: target.repo.clone(),
                rev: Some(target.revision.commit.clone()),
                path: dir.clone(),
                last_commits: false,
                page: PageRequest::first().with_limit(TREE_ENTRIES),
            },
        )
        .await;
        let Ok(listing) = listing else { break };
        let next = wanted.get(depth).copied();
        let mut opened = None;
        let mut rows = Vec::new();
        for entry in listing.entries.items {
            let is_dir = entry.kind == EntryKind::Directory;
            let open = is_dir && depth < TREE_DEPTH && next == Some(entry.name.as_str());
            let current = !is_dir && depth + 1 == wanted.len() && next == Some(entry.name.as_str());
            if open {
                opened = Some(rows.len());
            }
            rows.push(TreeRow {
                url: target.src_url(&entry.path),
                name: entry.name,
                depth,
                dir: is_dir,
                open,
                current,
            });
        }
        levels.push((rows, opened));
        match (opened, next) {
            (Some(_), Some(part)) => {
                dir = if dir.is_empty() {
                    part.to_owned()
                } else {
                    format!("{dir}/{part}")
                };
            }
            _ => break,
        }
    }
    let mut rows = Vec::new();
    assemble(&mut levels.into(), &mut rows);
    render(&TreePage {
        rows,
        label: i18n::t("home.files").into_owned(),
    })
}

/// Puts the levels in order: the content of an opened directory follows its row.
fn assemble(levels: &mut VecDeque<(Vec<TreeRow>, Option<usize>)>, out: &mut Vec<TreeRow>) {
    let Some((rows, opened)) = levels.pop_front() else {
        return;
    };
    for (index, row) in rows.into_iter().enumerate() {
        out.push(row);
        if opened == Some(index) {
            assemble(levels, out);
        }
    }
}
