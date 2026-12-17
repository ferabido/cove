//! Activity feeds, the heatmap, following and topics (E09.14): `/users/{username}/activities/feeds`,
//! `/orgs/{org}/activities/feeds`, `/repos/{owner}/{repo}/activities/feeds`, `/users/{username}/heatmap`,
//! `/user/following`, `/user/followers`, `/user/following/{username}`, `/users/{username}/following`,
//! `/users/{username}/followers`, `/users/{username}/following/{target}`, `/repos/{owner}/{repo}/topics`,
//! `/repos/{owner}/{repo}/topics/{topic}` and `/topics/search`.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use cove_core::activity::{self, Activity, ActivityFilter, ActivityKind};
use cove_core::follows::{self, Person};
use cove_core::orgs::OrgRef;
use cove_core::repos::{self, RepoRef, Repository};
use cove_core::users::UserRef;
use cove_core::{Actor, Error, Timestamp, topics};
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, repository, time};
use crate::paging::PageCx;
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/users/{username}/activities/feeds", user_feed);
    routes.get("/orgs/{org}/activities/feeds", org_feed);
    routes.get("/repos/{owner}/{repo}/activities/feeds", repo_feed);
    routes.get("/users/{username}/heatmap", heatmap);
    routes.get("/user/following", own_following);
    routes.get("/user/followers", own_followers);
    routes.get("/user/following/{username}", is_following);
    routes.put("/user/following/{username}", follow);
    routes.delete("/user/following/{username}", unfollow);
    routes.get("/users/{username}/following", following_of);
    routes.get("/users/{username}/followers", followers_of);
    routes.get("/users/{username}/following/{target}", follows_target);
    routes.get("/repos/{owner}/{repo}/topics", repo_topics);
    routes.put("/repos/{owner}/{repo}/topics", set_topics);
    routes.put("/repos/{owner}/{repo}/topics/{topic}", add_topic);
    routes.delete("/repos/{owner}/{repo}/topics/{topic}", remove_topic);
    routes.get("/topics/search", search_topics);
}

// ---------------------------------------------------------------------------------------------------
// Activity
// ---------------------------------------------------------------------------------------------------

/// Gitea's `op_type` of an activity kind.
fn op_type(kind: ActivityKind) -> &'static str {
    match kind {
        ActivityKind::RepositoryCreated | ActivityKind::RepositoryForked => "create_repo",
        ActivityKind::Push | ActivityKind::BranchCreated => "commit_repo",
        ActivityKind::BranchDeleted => "delete_branch",
        ActivityKind::TagCreated => "push_tag",
        ActivityKind::TagDeleted => "delete_tag",
        ActivityKind::IssueOpened => "create_issue",
        ActivityKind::IssueClosed => "close_issue",
        ActivityKind::IssueReopened => "reopen_issue",
        ActivityKind::IssueCommented => "comment_issue",
        ActivityKind::PullOpened => "create_pull_request",
        ActivityKind::PullClosed => "close_pull_request",
        ActivityKind::PullReopened => "reopen_pull_request",
        ActivityKind::PullMerged => "merge_pull_request",
        ActivityKind::PullCommented => "comment_pull",
        ActivityKind::PullReviewed => "approve_pull_request",
        ActivityKind::ReleasePublished => "publish_release",
        ActivityKind::RepositoryStarred => "star_repo",
        _ => "commit_repo",
    }
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The `date` parameter (`YYYY-MM-DD`) as the start and end of that day (UTC).
fn day_range(params: &Params) -> ApiResult<(Option<Timestamp>, Option<Timestamp>)> {
    let Some(text) = params.get("date") else {
        return Ok((None, None));
    };
    let bad = || ApiError::invalid("date", "invalid");
    let mut parts = text.split('-');
    let (Some(y), Some(m), Some(d), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(bad());
    };
    let (y, m, d): (i64, i64, i64) = (
        y.parse().map_err(|_| bad())?,
        m.parse().map_err(|_| bad())?,
        d.parse().map_err(|_| bad())?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    let start = days_from_civil(y, m, d) * 86_400_000;
    Ok((
        Some(Timestamp::from_unix_millis(start)),
        Some(Timestamp::from_unix_millis(start + 86_400_000)),
    ))
}

pub(crate) fn feed_filter(params: &Params) -> ApiResult<ActivityFilter> {
    let (since, until) = day_range(params)?;
    Ok(ActivityFilter {
        since,
        until,
        ..Default::default()
    })
}

pub(crate) async fn feed_json(
    api: &Api,
    actor: &Actor,
    urls: &Urls,
    items: &[Activity],
    owner: i64,
) -> Vec<Value> {
    let mut repositories: BTreeMap<i64, Option<Repository>> = BTreeMap::new();
    let mut out = Vec::new();
    for a in items {
        let id = a.repository.id.get();
        #[allow(clippy::map_entry)] // the lookup is async; an entry cannot be held across it
        if !repositories.contains_key(&id) {
            let found = repos::get_repository(&api.ctx, actor, RepoRef::Id(a.repository.id))
                .await
                .ok();
            repositories.insert(id, found);
        }
        let Some(Some(repo)) = repositories.get(&id) else {
            continue;
        };
        let content = match &a.thread {
            Some(t) => format!("{}|{}", t.number, t.title),
            None => String::new(),
        };
        out.push(json!({
            "id": a.id,
            "user_id": owner,
            "op_type": op_type(a.kind),
            "act_user_id": a.actor.id.get(),
            "act_user": GUser::named(urls, a.actor.id, &a.actor.name, &a.actor.display_name),
            "repo_id": id,
            "repo": repository(urls, repo),
            "comment_id": 0,
            "content": content,
            "ref_name": a.ref_name.clone().unwrap_or_default(),
            "is_private": repo.visibility != cove_core::repos::Visibility::Public,
            "created": time(a.at),
        }));
    }
    out
}

/// `GET /users/{username}/activities/feeds`: what the user did, as far as the caller may see it. The
/// `only-performed-by` parameter changes nothing (the feed is always the user's own actions).
async fn user_feed(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let filter = feed_filter(&params)?;
    let user = users_id(&api, &actor, &username).await?;
    let listed = cx
        .collect(|page| {
            activity::list_user_activity(
                &api.ctx,
                &actor,
                UserRef::Name(username.clone()),
                filter.clone(),
                page,
            )
        })
        .await?;
    let urls = Urls::new(&api);
    let items = feed_json(&api, &actor, &urls, &listed.items, user).await;
    cx.respond(crate::paging::Listed {
        items,
        total: listed.total,
        has_more: listed.has_more,
    })
}

async fn users_id(api: &Api, actor: &Actor, name: &str) -> ApiResult<i64> {
    Ok(
        cove_core::users::get_user(&api.ctx, actor, UserRef::Name(name.to_owned()))
            .await?
            .id
            .get(),
    )
}

/// `GET /orgs/{org}/activities/feeds`.
async fn org_feed(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let filter = feed_filter(&params)?;
    let id = cove_core::orgs::get_organization(&api.ctx, &actor, OrgRef::Name(org.clone()))
        .await?
        .id
        .get();
    let listed = cx
        .collect(|page| {
            activity::list_organization_activity(
                &api.ctx,
                &actor,
                OrgRef::Name(org.clone()),
                filter.clone(),
                page,
            )
        })
        .await?;
    let urls = Urls::new(&api);
    let items = feed_json(&api, &actor, &urls, &listed.items, id).await;
    cx.respond(crate::paging::Listed {
        items,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /repos/{owner}/{repo}/activities/feeds`.
async fn repo_feed(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let filter = feed_filter(&params)?;
    let target = repo_ref(owner, repo);
    let found = repos::get_repository(&api.ctx, &actor, target.clone()).await?;
    let listed = cx
        .collect(|page| {
            activity::list_repository_activity(&api.ctx, &actor, target.clone(), filter.clone(), page)
        })
        .await?;
    let urls = Urls::new(&api);
    let items = feed_json(&api, &actor, &urls, &listed.items, found.owner.id.get()).await;
    cx.respond(crate::paging::Listed {
        items,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /users/{username}/heatmap`: `[{timestamp, contributions}]` of the last year.
async fn heatmap(State(api): State<Api>, Caller(actor): Caller, Path(username): Path<String>) -> ApiResult {
    let days = activity::contribution_heatmap(&api.ctx, &actor, UserRef::Name(username)).await?;
    Ok(json(&days))
}

// ---------------------------------------------------------------------------------------------------
// Following
// ---------------------------------------------------------------------------------------------------

fn person(urls: &Urls, p: &Person) -> GUser {
    GUser::named(urls, p.id, &p.name, &p.display_name)
}

async fn people(api: &Api, actor: &Actor, cx: &PageCx, user: UserRef, followers: bool) -> ApiResult {
    let urls = Urls::new(api);
    let listed = cx
        .collect(|page| {
            let user = user.clone();
            async move {
                if followers {
                    follows::list_followers(&api.ctx, actor, user, page).await
                } else {
                    follows::list_following(&api.ctx, actor, user, page).await
                }
            }
        })
        .await?;
    cx.respond(listed.map(|p| person(&urls, &p)))
}

/// `GET /user/following`.
async fn own_following(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    let me = signed_in(&actor)?;
    people(&api, &actor, &cx, UserRef::Id(me), false).await
}

/// `GET /user/followers`.
async fn own_followers(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    let me = signed_in(&actor)?;
    people(&api, &actor, &cx, UserRef::Id(me), true).await
}

/// `GET /users/{username}/following`.
async fn following_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    people(&api, &actor, &cx, UserRef::Name(username), false).await
}

/// `GET /users/{username}/followers`.
async fn followers_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    people(&api, &actor, &cx, UserRef::Name(username), true).await
}

/// `GET /user/following/{username}`: `204` when the caller follows the user, else `404`.
async fn is_following(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
) -> ApiResult {
    signed_in(&actor)?;
    let state = follows::get_follow_state(&api.ctx, &actor, UserRef::Name(username)).await?;
    if state.followed_by_actor {
        Ok(no_content())
    } else {
        Err(ApiError::not_found())
    }
}

/// `PUT /user/following/{username}`: following oneself is `403`.
async fn follow(State(api): State<Api>, Caller(actor): Caller, Path(username): Path<String>) -> ApiResult {
    signed_in(&actor)?;
    match follows::follow_user(&api.ctx, &actor, UserRef::Name(username)).await {
        Ok(_) => Ok(no_content()),
        Err(Error::Invalid { .. }) => Err(ApiError::new(StatusCode::FORBIDDEN, "you cannot follow yourself")),
        Err(other) => Err(other.into()),
    }
}

/// `DELETE /user/following/{username}`.
async fn unfollow(State(api): State<Api>, Caller(actor): Caller, Path(username): Path<String>) -> ApiResult {
    signed_in(&actor)?;
    follows::unfollow_user(&api.ctx, &actor, UserRef::Name(username)).await?;
    Ok(no_content())
}

/// `GET /users/{username}/following/{target}`: `204` when the first follows the second, else `404`.
async fn follows_target(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((username, target)): Path<(String, String)>,
) -> ApiResult {
    let mut cursor = None;
    for _ in 0..100 {
        let page = follows::list_following(
            &api.ctx,
            &actor,
            UserRef::Name(username.clone()),
            cove_core::PageRequest {
                cursor: cursor.take(),
                limit: Some(cove_core::PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        if page.items.iter().any(|p| p.name.eq_ignore_ascii_case(&target)) {
            return Ok(no_content());
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    // The target must exist for a clean 404 about the pair; an unknown user is a 404 either way.
    Err(ApiError::not_found())
}

// ---------------------------------------------------------------------------------------------------
// Topics
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/topics`.
async fn repo_topics(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let list = topics::list_repository_topics(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(json(&json!({ "topics": list })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RepoTopicOptions {
    topics: Vec<String>,
}

/// Gitea answers `422` with the list of invalid topics.
fn topic_error(error: Error) -> ApiError {
    match error {
        Error::Invalid { .. } => ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid topics"),
        other => other.into(),
    }
}

/// `PUT /repos/{owner}/{repo}/topics`: replaces the topics.
async fn set_topics(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: RepoTopicOptions = json_body(&body)?;
    topics::set_repository_topics(&api.ctx, &actor, repo_ref(owner, repo), input.topics)
        .await
        .map_err(topic_error)?;
    Ok(no_content())
}

/// `PUT /repos/{owner}/{repo}/topics/{topic}`.
async fn add_topic(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, topic)): Path<(String, String, String)>,
) -> ApiResult {
    topics::add_repository_topic(&api.ctx, &actor, repo_ref(owner, repo), &topic)
        .await
        .map_err(topic_error)?;
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/topics/{topic}`.
async fn remove_topic(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, topic)): Path<(String, String, String)>,
) -> ApiResult {
    topics::remove_repository_topic(&api.ctx, &actor, repo_ref(owner, repo), &topic)
        .await
        .map_err(topic_error)?;
    Ok(no_content())
}

/// `GET /topics/search?q=`: the topics containing the text, with the number of repositories the caller may
/// see. `id` is 0 and `created` and `updated` are the epoch (topics are not stored as rows of their own).
async fn search_topics(
    State(api): State<Api>,
    Caller(actor): Caller,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let q = params
        .get("q")
        .ok_or_else(|| ApiError::bad_request("q is required"))?
        .to_owned();
    let listed = cx
        .collect(|page| topics::search_topics(&api.ctx, &actor, Some(q.as_str()), page))
        .await?;
    let epoch = time(Timestamp::from_unix_millis(0));
    cx.respond(listed.map(|t| {
        json!({
            "id": 0,
            "topic_name": t.name,
            "repo_count": t.repositories,
            "created": epoch,
            "updated": epoch,
        })
    }))
}
