//! The search page (E16.1): `/search?q=...` over `cove_core::search`. Without a tab it shows the first hits of
//! every kind with a link to each kind's tab; with `kind=` it is one kind, paged by cursor. The query takes
//! qualifiers (`repo:`, `is:open`, `author:`, `label:`, ...); the page lists them when the query is empty.
//! Everything shown is filtered by the services, so a private repository never appears for somebody who may
//! not read it. The code tab (E16.3) lives in `search_code.rs`.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::issues::{IssueKind, IssueState, ListedIssue};
use cove_core::search::{self, Results, SearchKind};
use cove_core::{Ctx, Error};
use serde::Deserialize;

use super::dashboard::{RepoRow, row};
use super::profile::{request, url};
use super::search_code::{FileHit, index_hit};
use super::shell::{Shell, sign_in_url};
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/search", get(page))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SearchQuery {
    q: String,
    kind: String,
    cursor: String,
}

pub(super) struct Tab {
    pub(super) label: String,
    pub(super) href: String,
    pub(super) current: bool,
}

struct IssueHit {
    href: String,
    title: String,
    repository: String,
    number: i64,
    is_pull: bool,
    open: bool,
    state: String,
    author: String,
    updated: String,
}

struct PersonHit {
    name: String,
    display_name: String,
    organization: bool,
}

/// The hits of one kind.
struct Section {
    /// The heading, with a link to the kind's tab when the overview shows only the first hits.
    title: String,
    more_url: Option<String>,
    repos: Vec<RepoRow>,
    issues: Vec<IssueHit>,
    people: Vec<PersonHit>,
    files: Vec<FileHit>,
}

impl Section {
    fn is_empty(&self) -> bool {
        self.repos.is_empty() && self.issues.is_empty() && self.people.is_empty() && self.files.is_empty()
    }
}

#[derive(Template)]
#[template(path = "pages/search/index.html")]
struct SearchPage {
    shell: Shell,
    q: String,
    kind: String,
    tabs: Vec<Tab>,
    sections: Vec<Section>,
    next_url: Option<String>,
    first_url: Option<String>,
    /// A query was given (else the help is shown).
    searched: bool,
    nothing: bool,
}

fn issue_hit(item: &ListedIssue) -> IssueHit {
    let is_pull = item.issue.kind == IssueKind::PullRequest;
    let repository = format!("{}/{}", item.repository.owner, item.repository.name);
    let open = item.issue.state == IssueState::Open;
    IssueHit {
        href: format!(
            "/{repository}/{}/{}",
            if is_pull { "pulls" } else { "issues" },
            item.issue.number
        ),
        title: item.issue.title.clone(),
        repository,
        number: item.issue.number,
        is_pull,
        open,
        state: i18n::t(if open {
            "search.state_open"
        } else {
            "search.state_closed"
        })
        .into_owned(),
        author: item
            .issue
            .author
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_default(),
        updated: i18n::ago(item.issue.updated_at.as_unix_millis() / 1000),
    }
}

/// The tabs: the overview and one per kind; the code tab only when the instance indexes code.
pub(super) fn tabs(q: &str, current: &str, code: bool) -> Vec<Tab> {
    let mut entries = vec![
        ("", "search.tab_all"),
        ("repositories", "search.tab_repositories"),
        ("issues", "search.tab_issues"),
        ("pull_requests", "search.tab_pull_requests"),
    ];
    if code {
        entries.push(("code", "search.tab_code"));
    }
    entries.extend([
        ("users", "search.tab_users"),
        ("organizations", "search.tab_organizations"),
    ]);
    entries
        .into_iter()
        .map(|(kind, label)| Tab {
            label: i18n::t(label).into_owned(),
            href: url("/search", &[("q", q), ("kind", kind)]),
            current: kind == current,
        })
        .collect()
}

fn empty_section(title: &str) -> Section {
    Section {
        title: title.to_owned(),
        more_url: None,
        repos: Vec::new(),
        issues: Vec::new(),
        people: Vec::new(),
        files: Vec::new(),
    }
}

async fn page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<SearchQuery>,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let q = query.q.trim().to_owned();
    let code_on = search::code_enabled(&ctx);
    let kind = SearchKind::parse(&query.kind).filter(|k| code_on || *k != SearchKind::Code);
    let kind_value = kind.map(SearchKind::as_str).unwrap_or("").to_owned();
    let mut out = SearchPage {
        shell: Shell::new(&ctx, &viewer, &path, "search").await,
        tabs: tabs(&q, &kind_value, code_on),
        kind: kind_value.clone(),
        sections: Vec::new(),
        next_url: None,
        first_url: None,
        searched: !q.is_empty(),
        nothing: false,
        q: q.clone(),
    };
    if q.is_empty() {
        return render(&out);
    }
    let result: Result<(), Error> = async {
        match kind {
            Some(kind) => {
                let found = search::search(&ctx, viewer.actor(), &q, kind, request(&query.cursor)).await?;
                let next = |cursor: Option<cove_core::Cursor>| {
                    cursor.map(|c| {
                        url(
                            "/search",
                            &[("q", &q), ("kind", &kind_value), ("cursor", c.as_str())],
                        )
                    })
                };
                let mut section = empty_section("");
                match found {
                    Results::Repositories(page) => {
                        section.repos = page.items.iter().map(row).collect();
                        out.next_url = next(page.next_cursor);
                    }
                    Results::Issues(page) => {
                        section.issues = page.items.iter().map(issue_hit).collect();
                        out.next_url = next(page.next_cursor);
                    }
                    Results::Users(page) => {
                        section.people = page
                            .items
                            .iter()
                            .map(|u| person(&u.name, &u.display_name, false))
                            .collect();
                        out.next_url = next(page.next_cursor);
                    }
                    Results::Organizations(page) => {
                        section.people = page
                            .items
                            .iter()
                            .map(|o| person(&o.name, &o.display_name, true))
                            .collect();
                        out.next_url = next(page.next_cursor);
                    }
                    Results::Code(page) => {
                        section.files = page.items.iter().map(index_hit).collect();
                        out.next_url = next(page.next_cursor);
                    }
                    _ => {}
                }
                if !query.cursor.is_empty() {
                    out.first_url = Some(url("/search", &[("q", &q), ("kind", &kind_value)]));
                }
                out.nothing = section.is_empty();
                out.sections.push(section);
            }
            None => {
                let all = search::overview(&ctx, viewer.actor(), &q, 5).await?;
                let more = |kind: &str, has_more: bool| {
                    has_more.then(|| url("/search", &[("q", &q), ("kind", kind)]))
                };
                let mut sections = Vec::new();
                let mut s = empty_section(&i18n::t("search.tab_repositories"));
                s.repos = all.repositories.items.iter().map(row).collect();
                s.more_url = more("repositories", all.repositories.has_more);
                sections.push(s);
                let mut s = empty_section(&i18n::t("search.tab_issues"));
                s.issues = all.issues.items.iter().map(issue_hit).collect();
                s.more_url = more("issues", all.issues.has_more);
                sections.push(s);
                let mut s = empty_section(&i18n::t("search.tab_pull_requests"));
                s.issues = all.pull_requests.items.iter().map(issue_hit).collect();
                s.more_url = more("pull_requests", all.pull_requests.has_more);
                sections.push(s);
                let mut s = empty_section(&i18n::t("search.tab_users"));
                s.people = all
                    .users
                    .items
                    .iter()
                    .map(|u| person(&u.name, &u.display_name, false))
                    .collect();
                s.more_url = more("users", all.users.has_more);
                sections.push(s);
                let mut s = empty_section(&i18n::t("search.tab_organizations"));
                s.people = all
                    .organizations
                    .items
                    .iter()
                    .map(|o| person(&o.name, &o.display_name, true))
                    .collect();
                s.more_url = more("organizations", all.organizations.has_more);
                sections.push(s);
                if let Some(code) = &all.code {
                    let mut s = empty_section(&i18n::t("search.tab_code"));
                    s.files = code.items.iter().map(index_hit).collect();
                    s.more_url = more("code", code.has_more);
                    sections.insert(3, s);
                }
                sections.retain(|s| !s.is_empty());
                out.nothing = sections.is_empty();
                out.sections = sections;
            }
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => render(&out),
        Err(Error::Unauthenticated) => Redirect::to(&sign_in_url(&path)).into_response(),
        Err(Error::Invalid { .. }) if !query.cursor.is_empty() => {
            Redirect::to(&url("/search", &[("q", &q), ("kind", &kind_value)])).into_response()
        }
        Err(Error::Invalid { .. }) => {
            // A query that is too long: the page says so instead of searching.
            out.searched = true;
            out.nothing = true;
            out.sections.clear();
            render(&out)
        }
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            tracing::error!(%error, "the search page could not be built");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn person(name: &str, display_name: &str, organization: bool) -> PersonHit {
    PersonHit {
        name: name.to_owned(),
        display_name: display_name.to_owned(),
        organization,
    }
}
