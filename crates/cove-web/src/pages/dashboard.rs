//! The dashboard `/` (E08.5): the signed-in user's repositories with filter, sort and cursor pages; for an
//! anonymous visitor a sign-in prompt and, where the instance allows discovery, the public repositories.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Query, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::discovery::{self, RepositorySearch, Sort, SortOrder};
use cove_core::orgs::{self, OrganizationQuery};
use cove_core::repos::{self, Repository, Visibility};
use cove_core::{Ctx, Cursor, PageRequest};
use serde::Deserialize;

use super::shell::Shell;
use crate::i18n;
use crate::render;

/// Repositories per page.
const PAGE_SIZE: u32 = 20;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/", get(page))
}

/// The sort choices: the value in the URL and the catalogue key of its label.
const SORTS: [(&str, &str, Sort, SortOrder); 7] = [
    ("name-asc", "dashboard.sort_name_asc", Sort::Name, SortOrder::Asc),
    (
        "name-desc",
        "dashboard.sort_name_desc",
        Sort::Name,
        SortOrder::Desc,
    ),
    (
        "updated-desc",
        "dashboard.sort_updated_desc",
        Sort::Updated,
        SortOrder::Desc,
    ),
    (
        "updated-asc",
        "dashboard.sort_updated_asc",
        Sort::Updated,
        SortOrder::Asc,
    ),
    (
        "created-desc",
        "dashboard.sort_created_desc",
        Sort::Created,
        SortOrder::Desc,
    ),
    (
        "created-asc",
        "dashboard.sort_created_asc",
        Sort::Created,
        SortOrder::Asc,
    ),
    (
        "stars-desc",
        "dashboard.sort_stars_desc",
        Sort::Stars,
        SortOrder::Desc,
    ),
];

#[derive(Debug, Default, Deserialize)]
struct DashboardQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    sort: String,
    #[serde(default)]
    cursor: String,
    /// `owner/name` of a repository just created (the form redirects here).
    #[serde(default)]
    created: String,
    /// The owner whose repositories to show: the user themself (empty) or one of their organizations.
    #[serde(default)]
    context: String,
    /// `owner/name` of a repository just deleted (the danger zone redirects here).
    #[serde(default)]
    deleted: String,
}

struct SortOption {
    value: &'static str,
    label: String,
    selected: bool,
}

pub(super) struct RepoRow {
    pub(super) owner: String,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) visibility_label: String,
    /// `private`, `internal` or `public`.
    pub(super) visibility_class: &'static str,
    pub(super) default_branch: String,
    pub(super) empty: bool,
    pub(super) updated: String,
    pub(super) stars: i64,
}

#[derive(Template)]
#[template(path = "pages/dashboard/index.html")]
struct DashboardPage {
    shell: Shell,
    signed_in: bool,
    /// Whether the list is shown at all (not for an anonymous visitor of an instance without discovery).
    show_list: bool,
    created: Option<String>,
    q: String,
    sorts: Vec<SortOption>,
    filtered: bool,
    repos: Vec<RepoRow>,
    next_url: Option<String>,
    first_url: Option<String>,
    /// The user and their organizations, to switch between.
    contexts: Vec<ContextOption>,
    /// The owner shown now.
    context: String,
    deleted: Option<String>,
    /// How many repository transfers wait for the user.
    transfers: i64,
}

struct ContextOption {
    name: String,
    /// The `context` query value: empty for the user themself.
    value: String,
    org: bool,
    selected: bool,
}

pub(super) fn row(repo: &Repository) -> RepoRow {
    let (label, class) = match repo.visibility {
        Visibility::Public => ("repo.visibility_public", "public"),
        Visibility::Internal => ("repo.visibility_internal", "internal"),
        Visibility::Private => ("repo.visibility_private", "private"),
    };
    RepoRow {
        owner: repo.owner.name.clone(),
        name: repo.name.clone(),
        description: repo.description.clone(),
        visibility_label: i18n::t(label).into_owned(),
        visibility_class: class,
        default_branch: repo.default_branch.clone(),
        empty: repo.empty,
        updated: i18n::ago(repo.updated_at.as_unix_millis() / 1000),
        stars: i64::try_from(repo.star_count).unwrap_or(i64::MAX),
    }
}

fn url(context: &str, q: &str, sort: &str, cursor: Option<&str>) -> String {
    let mut pairs = vec![("context", context), ("q", q), ("sort", sort)];
    if let Some(cursor) = cursor {
        pairs.push(("cursor", cursor));
    }
    pairs.retain(|(key, value)| !value.is_empty() && !(*key == "sort" && *value == "name-asc"));
    if pairs.is_empty() {
        return "/".to_owned();
    }
    format!("/?{}", serde_urlencoded::to_string(&pairs).unwrap_or_default())
}

async fn page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<DashboardQuery>,
) -> Response {
    let shell = Shell::new(
        &ctx,
        &viewer,
        uri.path_and_query().map_or("/", |p| p.as_str()),
        "dashboard",
    )
    .await;
    let (sort_value, sort, order) = SORTS
        .iter()
        .find(|(value, ..)| *value == query.sort)
        .map_or(SORTS[0], |entry| *entry)
        .into_parts();
    let q = query
        .q
        .trim()
        .chars()
        .take(discovery::TEXT_MAX_LEN)
        .collect::<String>();
    let signed_in = shell.user.is_some();
    let (contexts, context, transfers) = contexts(&ctx, &viewer, &shell, query.context.trim()).await;
    let search = RepositorySearch {
        text: (!q.is_empty()).then(|| q.clone()),
        owner: if context.is_empty() {
            shell.user.as_ref().map(|user| user.name.clone())
        } else {
            Some(context.clone())
        },
        topic: None,
        sort,
        order: Some(order),
    };
    let mut request = PageRequest::first().with_limit(PAGE_SIZE);
    let paged = !query.cursor.is_empty();
    if paged {
        // `Cursor` parses infallibly; an unknown cursor is rejected by the service below.
        let Ok(cursor) = query.cursor.parse::<Cursor>();
        request = PageRequest::after(cursor).with_limit(PAGE_SIZE);
    }
    let mut found = discovery::search_repositories(&ctx, viewer.actor(), search.clone(), request).await;
    if paged && matches!(found, Err(cove_core::Error::Invalid { .. })) {
        // A cursor that is not (or no longer) valid: the first page.
        let first = PageRequest::first().with_limit(PAGE_SIZE);
        found = discovery::search_repositories(&ctx, viewer.actor(), search, first).await;
    }
    let context_for_urls = context.clone();
    let (show_list, repos, next_url) = match found {
        Ok(page) => (
            true,
            page.items.iter().map(row).collect(),
            page.next_cursor
                .map(|cursor| url(&context, &q, sort_value, Some(cursor.as_str()))),
        ),
        Err(error) => {
            // An anonymous visitor of an instance that hides discovery sees the prompt only.
            if signed_in {
                tracing::warn!(%error, "the dashboard could not list repositories");
            }
            (signed_in, Vec::new(), None)
        }
    };
    let created = Some(query.created.trim())
        .filter(|name| !name.is_empty() && name.len() <= 200 && signed_in)
        .map(str::to_owned);
    let deleted = Some(query.deleted.trim())
        .filter(|name| !name.is_empty() && name.len() <= 200 && signed_in)
        .map(str::to_owned);
    render(&DashboardPage {
        contexts,
        context,
        deleted,
        transfers,
        signed_in,
        show_list,
        created,
        filtered: !q.is_empty(),
        sorts: SORTS
            .iter()
            .map(|(value, key, ..)| SortOption {
                value,
                label: i18n::t(key).into_owned(),
                selected: *value == sort_value,
            })
            .collect(),
        first_url: paged.then(|| url(&context_for_urls, &q, sort_value, None)),
        q,
        repos,
        next_url,
        shell,
    })
}

/// The switcher of the dashboard: the user and the organizations they belong to; the chosen one (only
/// when it is one of them) and the number of transfers waiting.
async fn contexts(
    ctx: &Ctx,
    viewer: &Viewer,
    shell: &Shell,
    chosen: &str,
) -> (Vec<ContextOption>, String, i64) {
    let Some(me) = shell.user.as_ref() else {
        return (Vec::new(), String::new(), 0);
    };
    let organizations = orgs::list_organizations(
        ctx,
        viewer.actor(),
        OrganizationQuery {
            name_prefix: None,
            mine: true,
        },
        PageRequest::first().with_limit(100),
    )
    .await
    .map(|page| page.items)
    .unwrap_or_default();
    let chosen = organizations
        .iter()
        .find(|org| org.name.eq_ignore_ascii_case(chosen))
        .map(|org| org.name.clone())
        .unwrap_or_default();
    let mut options = vec![ContextOption {
        name: me.name.clone(),
        value: String::new(),
        org: false,
        selected: chosen.is_empty(),
    }];
    options.extend(organizations.into_iter().map(|org| ContextOption {
        selected: org.name == chosen,
        value: org.name.clone(),
        name: org.name,
        org: true,
    }));
    let waiting = repos::list_incoming_transfers(ctx, viewer.actor(), PageRequest::first().with_limit(100))
        .await
        .map_or(0, |page| i64::try_from(page.items.len()).unwrap_or(0));
    (options, chosen, waiting)
}

trait IntoParts {
    fn into_parts(self) -> (&'static str, Sort, SortOrder);
}

impl IntoParts for (&'static str, &'static str, Sort, SortOrder) {
    fn into_parts(self) -> (&'static str, Sort, SortOrder) {
        (self.0, self.2, self.3)
    }
}
