//! Profiles and discovery (E05.18): `/{name}` is the profile of a user (or, when the name belongs to an
//! organization, its profile page, `orgs.rs`), with the repositories the viewer may see; `/explore/repos`,
//! `/explore/users` and `/explore/orgs` are the discovery queries with a text filter, a sort and cursor
//! pages. Everything the viewer may not see is filtered by the services (`discovery`, `users`, `orgs`).

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::discovery::{self, OrganizationSearch, RepositorySearch, Sort, SortOrder, UserSearch};
use cove_core::follows;
use cove_core::orgs::Organization;
use cove_core::topics;
use cove_core::users::{self, UserRef, UserSummary};
use cove_core::{Ctx, Cursor, Error, PageRequest};
use serde::Deserialize;

use super::activity::ActivityRow;
use super::dashboard::{RepoRow, row};
use super::orgs;
use super::profile_tabs;
use super::shell::{Shell, sign_in_url};
use crate::i18n;
use crate::render;

/// Entries per page.
pub(super) const PAGE_SIZE: u32 = 20;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/explore", get(explore_root))
        .route("/explore/repos", get(explore_repos))
        .route("/explore/users", get(explore_users))
        .route("/explore/orgs", get(explore_orgs))
        .route("/explore/topics", get(explore_topics))
}

/// The profile route `/{name}`, which matches every one-segment path: the router puts it behind a gate
/// that lets reads through only.
pub(crate) fn catch_routes() -> Router<Ctx> {
    Router::new().route("/{name}", get(profile))
}

/// The request for the page at `cursor`; an unknown cursor means the first page.
pub(super) fn request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

/// `base?...` with the non-empty pairs.
pub(super) fn url(base: &str, pairs: &[(&str, &str)]) -> String {
    let pairs: Vec<_> = pairs.iter().filter(|(_, value)| !value.is_empty()).collect();
    if pairs.is_empty() {
        return base.to_owned();
    }
    format!(
        "{base}?{}",
        serde_urlencoded::to_string(&pairs).unwrap_or_default()
    )
}

/// The repositories of the owner `owner` that the viewer may see, one page.
pub(super) async fn repositories_of(
    ctx: &Ctx,
    viewer: &Viewer,
    owner: &str,
    cursor: &str,
    base: &str,
) -> (Vec<RepoRow>, Option<String>) {
    let search = RepositorySearch {
        owner: Some(owner.to_owned()),
        sort: Sort::Updated,
        order: Some(SortOrder::Desc),
        ..Default::default()
    };
    match discovery::search_repositories(ctx, viewer.actor(), search, request(cursor)).await {
        Ok(page) => (
            page.items.iter().map(row).collect(),
            page.next_cursor.and_then(|c| next(base, &c)),
        ),
        Err(error) => {
            tracing::warn!(%error, "a profile could not list repositories");
            (Vec::new(), None)
        }
    }
}

fn next(base: &str, cursor: &Cursor) -> Option<String> {
    Some(url(base, &[("cursor", cursor.as_str())]))
}

// ---------------------------------------------------------------------------------------------------
// The profile of a user

#[derive(Default, Deserialize)]
struct ProfileQuery {
    #[serde(default)]
    cursor: String,
    /// `overview` (default), `activity` or `starred`.
    #[serde(default)]
    tab: String,
}

#[derive(Template)]
#[template(path = "pages/profile/user.html")]
struct UserPage {
    shell: Shell,
    name: String,
    display_name: String,
    biography: String,
    website: String,
    joined: i64,
    own: bool,
    /// `overview`, `activity` or `starred`.
    tab: &'static str,
    followers: i64,
    following_text: String,
    followed: bool,
    can_follow: bool,
    heatmap: Option<profile_tabs::Heatmap>,
    readme: Option<String>,
    activities: Vec<ActivityRow>,
    repos: Vec<RepoRow>,
    next_url: Option<String>,
}

async fn profile(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(name): Path<String>,
    Query(query): Query<ProfileQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    // Gitea's `/<name>.keys` and `/<name>.gpg` (E18.10): plain text, no sign-in. User names may contain
    // dots, so a user with such a name still has the page; the suffix is tried only when no user has it.
    if let Some((user, suffix)) = name.rsplit_once('.')
        && matches!(suffix, "keys" | "gpg")
        && matches!(
            users::get_user(&ctx, &cove_core::Actor::Anonymous, UserRef::Name(name.clone())).await,
            Err(Error::NotFound)
        )
    {
        let body = match suffix {
            "keys" => match cove_core::ssh_keys::public_keys_of(&ctx, user).await {
                Ok(keys) => keys.join("\n") + if keys.is_empty() { "" } else { "\n" },
                Err(_) => return StatusCode::NOT_FOUND.into_response(),
            },
            // No GPG keys are stored; Gitea answers an empty body for a user without any.
            _ => match users::get_user(&ctx, &cove_core::Actor::Anonymous, UserRef::Name(user.to_owned()))
                .await
            {
                Ok(_) => String::new(),
                Err(_) => return StatusCode::NOT_FOUND.into_response(),
            },
        };
        return (
            [(axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            body,
        )
            .into_response();
    }
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let user = match users::get_user(&ctx, viewer.actor(), UserRef::Name(name.clone())).await {
        Ok(user) => user,
        Err(Error::NotFound) => return orgs::profile(&ctx, &viewer, &name, &query.cursor, &path).await,
        Err(Error::Unauthenticated) => return Redirect::to(&sign_in_url(&path)).into_response(),
        Err(Error::Forbidden) => return StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            tracing::error!(%error, "a profile could not be loaded");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let details = users::get_profile(&ctx, viewer.actor(), UserRef::Id(user.id))
        .await
        .unwrap_or_default();
    let base = format!("/{}", user.name);
    let target = UserRef::Id(user.id);
    let follow = follows::get_follow_state(&ctx, viewer.actor(), target.clone())
        .await
        .ok();
    let tab = match query.tab.as_str() {
        "activity" => "activity",
        "starred" => "starred",
        _ => "overview",
    };
    let (repos, next_url, activities, heatmap, readme) = match tab {
        "activity" => {
            let (rows, next) = profile_tabs::activity_of(
                &ctx,
                &viewer,
                &target,
                &query.cursor,
                &format!("{base}?tab=activity"),
            )
            .await;
            let next = next.map(|url| url.replace("?tab=activity?", "?tab=activity&"));
            (Vec::new(), next, rows, None, None)
        }
        "starred" => {
            let (repos, next) = profile_tabs::starred_of(&ctx, &viewer, &target, &query.cursor, &base).await;
            let next = next.map(|url| url.replacen('?', "?tab=starred&", 1));
            (repos, next, Vec::new(), None, None)
        }
        _ => {
            let (repos, next) = repositories_of(&ctx, &viewer, &user.name, &query.cursor, &base).await;
            let heatmap = profile_tabs::heatmap_of(&ctx, &viewer, &target).await;
            let readme = profile_tabs::readme_of(&ctx, &viewer, &target, &user.name).await;
            (repos, next, Vec::new(), Some(heatmap), readme)
        }
    };
    render(&UserPage {
        tab,
        followers: follow
            .as_ref()
            .map_or(0, |f| i64::try_from(f.followers).unwrap_or(i64::MAX)),
        following_text: i18n::tf(
            "profile.following",
            "n",
            &follow.as_ref().map_or(0, |f| f.following).to_string(),
        ),
        followed: follow.as_ref().is_some_and(|f| f.followed_by_actor),
        can_follow: viewer.user_id().is_some_and(|me| me != user.id),
        heatmap,
        readme,
        activities,
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        own: viewer.user_id() == Some(user.id),
        name: user.name,
        display_name: user.display_name,
        biography: details.biography,
        website: details.website,
        joined: user.created_at.as_unix_millis() / 1000,
        repos,
        next_url,
    })
}

// ---------------------------------------------------------------------------------------------------
// Explore

#[derive(Debug, Default, Deserialize)]
struct ExploreQuery {
    #[serde(default)]
    q: String,
    /// Only repositories with this topic (E17.7).
    #[serde(default)]
    topic: String,
    #[serde(default)]
    sort: String,
    #[serde(default)]
    cursor: String,
}

/// The sort choices of the explore pages: URL value, label key, sort and order.
const SORTS: [(&str, &str, Sort, SortOrder); 4] = [
    ("name-asc", "explore.sort_name", Sort::Name, SortOrder::Asc),
    (
        "updated-desc",
        "explore.sort_updated",
        Sort::Updated,
        SortOrder::Desc,
    ),
    (
        "created-desc",
        "explore.sort_created",
        Sort::Created,
        SortOrder::Desc,
    ),
    ("stars-desc", "explore.sort_stars", Sort::Stars, SortOrder::Desc),
];

pub(super) struct SortOption {
    pub(super) value: &'static str,
    pub(super) label: String,
    pub(super) selected: bool,
}

fn sorts(selected: &str, with_stars: bool) -> Vec<SortOption> {
    SORTS
        .iter()
        .filter(|(value, ..)| with_stars || *value != "stars-desc")
        .map(|(value, key, ..)| SortOption {
            value,
            label: i18n::t(key).into_owned(),
            selected: *value == selected,
        })
        .collect()
}

fn pick_sort(value: &str, with_stars: bool) -> (&'static str, Sort, SortOrder) {
    let default = if with_stars { SORTS[3] } else { SORTS[1] };
    let entry = SORTS
        .iter()
        .find(|(v, ..)| *v == value && (with_stars || *v != "stars-desc"))
        .copied()
        .unwrap_or(default);
    (entry.0, entry.2, entry.3)
}

struct PersonRow {
    name: String,
    display_name: String,
}

struct TopicRow {
    name: String,
    url: String,
    repositories: i64,
}

struct OrgRow {
    name: String,
    display_name: String,
    description: String,
}

#[derive(Template)]
#[template(path = "pages/profile/explore.html")]
struct ExplorePage {
    shell: Shell,
    /// `repos`, `users` or `orgs`.
    kind: &'static str,
    q: String,
    sorts: Vec<SortOption>,
    repos: Vec<RepoRow>,
    people: Vec<PersonRow>,
    orgs: Vec<OrgRow>,
    topics: Vec<TopicRow>,
    /// The topic the repositories are filtered by.
    topic: String,
    next_url: Option<String>,
    first_url: Option<String>,
}

async fn explore_root() -> Response {
    Redirect::to("/explore/repos").into_response()
}

fn person(item: &UserSummary) -> PersonRow {
    PersonRow {
        name: item.name.clone(),
        display_name: item.display_name.clone(),
    }
}

fn org_row(item: &Organization) -> OrgRow {
    OrgRow {
        name: item.name.clone(),
        display_name: item.display_name.clone(),
        description: item.description.clone(),
    }
}

async fn explore(
    ctx: Ctx,
    viewer: Viewer,
    uri: axum::http::Uri,
    query: ExploreQuery,
    kind: &'static str,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let base = format!("/explore/{kind}");
    let (sort_value, sort, order) = pick_sort(&query.sort, kind == "repos");
    let q: String = query.q.trim().chars().take(discovery::TEXT_MAX_LEN).collect();
    let text = (!q.is_empty()).then(|| q.clone());
    let paged = !query.cursor.is_empty();
    let topic = query.topic.trim().to_lowercase();
    let mut page = ExplorePage {
        topics: Vec::new(),
        topic: topic.clone(),
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        kind,
        sorts: sorts(sort_value, kind == "repos"),
        repos: Vec::new(),
        people: Vec::new(),
        orgs: Vec::new(),
        next_url: None,
        first_url: paged.then(|| url(&base, &[("q", &q), ("sort", sort_value), ("topic", &topic)])),
        q: q.clone(),
    };
    let paging = |cursor: Option<Cursor>| {
        cursor.map(|cursor| {
            url(
                &base,
                &[
                    ("q", &q),
                    ("sort", sort_value),
                    ("topic", &topic),
                    ("cursor", cursor.as_str()),
                ],
            )
        })
    };
    let result: Result<(), Error> = async {
        match kind {
            "repos" => {
                let search = RepositorySearch {
                    text,
                    owner: None,
                    topic: (!topic.is_empty()).then(|| topic.clone()),
                    sort,
                    order: Some(order),
                };
                let found =
                    discovery::search_repositories(&ctx, viewer.actor(), search, request(&query.cursor))
                        .await?;
                page.repos = found.items.iter().map(row).collect();
                page.next_url = paging(found.next_cursor);
            }
            "topics" => {
                let found =
                    topics::search_topics(&ctx, viewer.actor(), text.as_deref(), request(&query.cursor))
                        .await?;
                page.topics = found
                    .items
                    .iter()
                    .map(|t| TopicRow {
                        name: t.name.clone(),
                        url: url("/explore/repos", &[("topic", &t.name)]),
                        repositories: i64::try_from(t.repositories).unwrap_or(i64::MAX),
                    })
                    .collect();
                page.next_url = paging(found.next_cursor);
            }
            "users" => {
                let search = UserSearch {
                    text,
                    sort,
                    order: Some(order),
                };
                let found =
                    discovery::search_users(&ctx, viewer.actor(), search, request(&query.cursor)).await?;
                page.people = found.items.iter().map(person).collect();
                page.next_url = paging(found.next_cursor);
            }
            _ => {
                let search = OrganizationSearch {
                    text,
                    sort,
                    order: Some(order),
                };
                let found =
                    discovery::search_organizations(&ctx, viewer.actor(), search, request(&query.cursor))
                        .await?;
                page.orgs = found.items.iter().map(org_row).collect();
                page.next_url = paging(found.next_cursor);
            }
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => render(&page),
        Err(Error::Unauthenticated) => Redirect::to(&sign_in_url(&path)).into_response(),
        Err(Error::Invalid { .. }) if paged => {
            Redirect::to(&url(&base, &[("q", &q), ("sort", sort_value)])).into_response()
        }
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            tracing::error!(%error, "an explore page could not be built");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn explore_repos(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<ExploreQuery>,
) -> Response {
    explore(ctx, viewer, uri, query, "repos").await
}

async fn explore_users(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<ExploreQuery>,
) -> Response {
    explore(ctx, viewer, uri, query, "users").await
}

async fn explore_topics(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<ExploreQuery>,
) -> Response {
    explore(ctx, viewer, uri, query, "topics").await
}

async fn explore_orgs(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<ExploreQuery>,
) -> Response {
    explore(ctx, viewer, uri, query, "orgs").await
}
