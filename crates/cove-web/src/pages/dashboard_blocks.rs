//! The two deferred blocks of the dashboard: "Needs your attention" (`/-/dashboard/attention`: pull requests
//! a review is requested for, issues assigned to the user) and "Recent runs" (`/-/dashboard/runs`: the latest
//! action runs of the user's most recently updated repositories). Each is its own small page whose section is
//! swapped into the dashboard by `defer.js`; without the runtime the dashboard shows a link to that page.
//! They keep the queries of the dashboard itself unchanged.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::actions::runs::{self, RunQuery, Status};
use cove_core::discovery::{self, RepositorySearch, Sort, SortOrder};
use cove_core::issues::{self, IssueQuery};
use cove_core::orgs::{self, OrganizationQuery};
use cove_core::pulls::{self, ListPullRequests};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, PageRequest};

use super::shell::Shell;
use crate::i18n;
use crate::render;

/// Items per block.
const ITEMS: u32 = 5;
/// Repositories whose runs are looked at, and runs read from each.
const RUN_REPOS: u32 = 4;
const RUNS_PER_REPO: u32 = 3;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/dashboard/attention", get(attention))
        .route("/-/dashboard/runs", get(recent_runs))
}

struct AttentionRow {
    url: String,
    badge: String,
    title: String,
    number: i64,
    repository: String,
    why: String,
    when: String,
    sort_key: i64,
}

struct RunRow {
    url: String,
    /// `open`, `running` or `closed`: the colour class of the dot.
    class: &'static str,
    label: String,
    title: String,
    number: i64,
    ago: String,
    sort_key: i64,
}

#[derive(Template)]
#[template(path = "pages/dashboard/attention.html")]
struct AttentionPage {
    shell: Shell,
    rows: Vec<AttentionRow>,
}

#[derive(Template)]
#[template(path = "pages/dashboard/runs.html")]
struct RunsPage {
    shell: Shell,
    rows: Vec<RunRow>,
}

fn when(time: cove_core::Timestamp) -> String {
    i18n::ago(time.as_unix_millis() / 1000)
}

async fn attention(State(ctx): State<Ctx>, user: SignedInUser, OriginalUri(uri): OriginalUri) -> Response {
    let path = uri.path().to_owned();
    let shell = Shell::new(&ctx, user.viewer(), &path, "dashboard").await;
    let mut rows = Vec::new();
    let page = PageRequest::first().with_limit(ITEMS);
    let mut requested = ListPullRequests::default();
    requested.review_requested_from_me = true;
    if let Ok(found) = pulls::list_pull_requests(&ctx, user.actor(), requested, page.clone()).await {
        for item in found.items {
            let issue = &item.listed.issue;
            let repository = &item.listed.repository;
            let by = issue.author.as_ref().map_or_else(String::new, |u| u.name.clone());
            rows.push(AttentionRow {
                url: format!("/{}/{}/pulls/{}", repository.owner, repository.name, issue.number),
                badge: i18n::t("home.pull_request").into_owned(),
                title: issue.title.clone(),
                number: issue.number,
                repository: format!("{}/{}", repository.owner, repository.name),
                why: i18n::tf("home.review_requested", "who", &by),
                when: when(issue.updated_at),
                sort_key: issue.updated_at.as_unix_millis(),
            });
        }
    }
    let mut assigned = IssueQuery::default();
    assigned.assignee = shell.user.as_ref().map(|u| u.name.clone());
    if let Ok(found) = issues::list_issues(&ctx, user.actor(), assigned, page).await {
        for item in found.items {
            let issue = &item.issue;
            let repository = &item.repository;
            rows.push(AttentionRow {
                url: format!(
                    "/{}/{}/issues/{}",
                    repository.owner, repository.name, issue.number
                ),
                badge: i18n::t("home.issue").into_owned(),
                title: issue.title.clone(),
                number: issue.number,
                repository: format!("{}/{}", repository.owner, repository.name),
                why: i18n::t("home.assigned_to_you").into_owned(),
                when: when(issue.updated_at),
                sort_key: issue.updated_at.as_unix_millis(),
            });
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.sort_key));
    rows.truncate(ITEMS as usize);
    render(&AttentionPage { shell, rows })
}

async fn recent_runs(State(ctx): State<Ctx>, user: SignedInUser, OriginalUri(uri): OriginalUri) -> Response {
    let path = uri.path().to_owned();
    let shell = Shell::new(&ctx, user.viewer(), &path, "dashboard").await;
    let mut rows = Vec::new();
    if let Some(me) = shell.user.as_ref().map(|u| u.name.clone()) {
        let mut owners = vec![me];
        owners.extend(
            orgs::list_organizations(
                &ctx,
                user.actor(),
                OrganizationQuery {
                    name_prefix: None,
                    mine: true,
                },
                PageRequest::first().with_limit(10),
            )
            .await
            .map(|page| page.items.into_iter().map(|org| org.name).collect::<Vec<_>>())
            .unwrap_or_default(),
        );
        let mut repos = Vec::new();
        for owner in owners {
            let search = RepositorySearch {
                text: None,
                owner: Some(owner),
                topic: None,
                sort: Sort::Updated,
                order: Some(SortOrder::Desc),
            };
            repos.extend(
                discovery::search_repositories(
                    &ctx,
                    user.actor(),
                    search,
                    PageRequest::first().with_limit(RUN_REPOS),
                )
                .await
                .map(|page| page.items)
                .unwrap_or_default(),
            );
        }
        for repo in repos {
            let reference = RepoRef::name(repo.owner.name.clone(), repo.name.clone());
            let Ok(found) = runs::list_runs(
                &ctx,
                user.actor(),
                reference,
                RunQuery::default(),
                PageRequest::first().with_limit(RUNS_PER_REPO),
            )
            .await
            else {
                continue;
            };
            for run in found.items {
                let (class, key) = match run.status {
                    Status::Success => ("open", "home.run_passed"),
                    Status::Failure => ("closed", "home.run_failed"),
                    Status::Running => ("running", "home.run_running"),
                    Status::Waiting | Status::Blocked => ("running", "home.run_waiting"),
                    Status::Cancelled | Status::Skipped => ("draft", "home.run_stopped"),
                };
                rows.push(RunRow {
                    url: format!("/{}/{}/actions/runs/{}", repo.owner.name, repo.name, run.number),
                    class,
                    label: i18n::t(key).into_owned(),
                    title: format!("{} · {}/{}", run.workflow_name, repo.owner.name, repo.name),
                    number: run.number,
                    ago: when(run.created_at),
                    sort_key: run.created_at.as_unix_millis(),
                });
            }
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.sort_key));
    rows.truncate(ITEMS as usize);
    render(&RunsPage { shell, rows })
}
