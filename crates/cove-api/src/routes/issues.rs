//! Issues, comments, labels, milestones, assignees and subscriptions: `/repos/{owner}/{repo}/issues`,
//! `/labels` and `/milestones`.
//!
//! Gitea does what a request asks for in one transaction; here the creation of an issue and its first
//! labels, assignees and milestone are separate service calls, in this order. A failure of a later step
//! leaves the issue as far as it got and answers the error (documented in `docs/dev/api.md`).

use axum::extract::{Path, State};
use cove_core::issues::{
    self, AssigneeChange, Comment, CreateComment, CreateIssue, CreateLabel, CreateMilestone, EditComment,
    Issue, IssueKind, IssueQuery, IssueRef, IssueState, IssueUser, Label, LabelRef, LockReason, Milestone,
    MilestoneRef, StateFilter, StateReason, TimelineEvent, UpdateIssue, UpdateLabel, UpdateMilestone,
};
use cove_core::notifications;
use cove_core::repos::{self, RepoRef, Repository};
use cove_core::users::UserRef;
use cove_core::{Actor, CommentId, Error, LabelId, MilestoneId, Page, PageRequest, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, json_status, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, time, time_opt};
use crate::paging::PageCx;
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/issues/search", search_issues);
    routes.get("/repos/{owner}/{repo}/issues", list);
    routes.post("/repos/{owner}/{repo}/issues", create);
    routes.get("/repos/{owner}/{repo}/issues/{index}", get_one);
    routes.patch("/repos/{owner}/{repo}/issues/{index}", edit);
    routes.get("/repos/{owner}/{repo}/issues/{index}/comments", list_comments);
    routes.post("/repos/{owner}/{repo}/issues/{index}/comments", create_comment);
    routes.patch("/repos/{owner}/{repo}/issues/{index}/comments/{id}", edit_comment);
    routes.delete(
        "/repos/{owner}/{repo}/issues/{index}/comments/{id}",
        delete_comment,
    );
    routes.get("/repos/{owner}/{repo}/issues/{index}/labels", issue_labels);
    routes.post("/repos/{owner}/{repo}/issues/{index}/labels", add_labels);
    routes.put("/repos/{owner}/{repo}/issues/{index}/labels", replace_labels);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/labels", clear_labels);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/labels/{id}", remove_label);
    routes.put("/repos/{owner}/{repo}/issues/{index}/lock", lock);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/lock", unlock);
    routes.post("/repos/{owner}/{repo}/issues/{index}/pin", pin);
    routes.delete("/repos/{owner}/{repo}/issues/{index}/pin", unpin);
    routes.post("/repos/{owner}/{repo}/issues/{index}/deadline", deadline);
    routes.get(
        "/repos/{owner}/{repo}/issues/{index}/subscriptions/check",
        check_subscription,
    );
    routes.put(
        "/repos/{owner}/{repo}/issues/{index}/subscriptions/{user}",
        subscribe,
    );
    routes.delete(
        "/repos/{owner}/{repo}/issues/{index}/subscriptions/{user}",
        unsubscribe,
    );
    routes.get("/repos/{owner}/{repo}/labels", list_labels);
    routes.post("/repos/{owner}/{repo}/labels", create_label);
    routes.get("/repos/{owner}/{repo}/labels/{id}", get_label);
    routes.patch("/repos/{owner}/{repo}/labels/{id}", edit_label);
    routes.delete("/repos/{owner}/{repo}/labels/{id}", delete_label);
    routes.get("/repos/{owner}/{repo}/milestones", list_milestones);
    routes.post("/repos/{owner}/{repo}/milestones", create_milestone);
    routes.get("/repos/{owner}/{repo}/milestones/{id}", get_milestone);
    routes.patch("/repos/{owner}/{repo}/milestones/{id}", edit_milestone);
    routes.delete("/repos/{owner}/{repo}/milestones/{id}", delete_milestone);
}

// ---------------------------------------------------------------------------------------------------
// Shapes
// ---------------------------------------------------------------------------------------------------

pub(crate) fn issue_user(urls: &Urls, user: &IssueUser) -> GUser {
    GUser::named(urls, user.id, &user.name, &user.display_name)
}

pub(crate) fn author_json(urls: &Urls, user: Option<&IssueUser>) -> Value {
    match user {
        Some(user) => json!(issue_user(urls, user)),
        // The account is gone: Gitea shows the ghost user.
        None => json!(GUser::basic(urls, cove_core::UserId::new(-1), "Ghost")),
    }
}

/// Gitea's `Label`: the color has no `#`.
pub(crate) fn label_json(urls: &Urls, repo: &Repository, label: &Label) -> Value {
    json!({
        "id": label.id.get(),
        "name": label.name,
        "exclusive": label.exclusive,
        "is_archived": false,
        "color": label.color.trim_start_matches('#'),
        "description": label.description,
        "url": urls.api(&format!("/repos/{}/labels/{}", repo.full_name, label.id.get())),
    })
}

pub(crate) fn milestone_json(milestone: &Milestone) -> Value {
    json!({
        "id": milestone.id.get(),
        "title": milestone.title,
        "description": milestone.description,
        "state": state_name(milestone.state),
        "open_issues": milestone.open_issues,
        "closed_issues": milestone.closed_issues,
        "created_at": time(milestone.created_at),
        "updated_at": time(milestone.updated_at),
        "closed_at": time_opt(milestone.closed_at),
        "due_on": time_opt(milestone.due_at),
    })
}

fn state_name(state: IssueState) -> &'static str {
    match state {
        IssueState::Open => "open",
        IssueState::Closed => "closed",
    }
}

/// Gitea's `Issue` (and the issue part of a pull request). `pull` is the pull request's meta, `None` for
/// an issue.
pub(crate) async fn issue_json(
    api: &Api,
    actor: &Actor,
    repo: &Repository,
    issue: &Issue,
    pull: Option<Value>,
) -> ApiResult<Value> {
    let urls = Urls::new(api);
    let target = IssueRef::new(RepoRef::Id(repo.id), issue.number);
    let labels = issues::list_issue_labels(&api.ctx, actor, target.clone()).await?;
    let assignees = issues::list_assignees(&api.ctx, actor, target.clone()).await?;
    let milestone = issues::issue_milestone(&api.ctx, actor, target).await?;
    let kind_path = if issue.kind == IssueKind::PullRequest {
        "pulls"
    } else {
        "issues"
    };
    let assignee_users: Vec<GUser> = assignees.iter().map(|u| issue_user(&urls, u)).collect();
    Ok(json!({
        "id": issue.id.get(),
        "url": urls.api(&format!("/repos/{}/issues/{}", repo.full_name, issue.number)),
        "html_url": urls.html(&format!("/{}/{kind_path}/{}", repo.full_name, issue.number)),
        "number": issue.number,
        "user": author_json(&urls, issue.author.as_ref()),
        "original_author": "",
        "original_author_id": 0,
        "title": issue.title,
        "body": issue.body,
        "ref": "",
        "assets": [],
        "labels": labels.iter().map(|l| label_json(&urls, repo, l)).collect::<Vec<_>>(),
        "milestone": milestone.as_ref().map(milestone_json),
        "assignee": assignee_users.first(),
        "assignees": assignee_users,
        "state": state_name(issue.state),
        "is_locked": issue.locked,
        "comments": issue.comment_count,
        "created_at": time(issue.created_at),
        "updated_at": time(issue.updated_at),
        "closed_at": time_opt(issue.closed_at),
        "due_date": time_opt(issue.due_at),
        "pull_request": pull,
        "repository": {
            "id": repo.id.get(),
            "name": repo.name,
            "owner": repo.owner.name,
            "full_name": repo.full_name,
        },
        "pin_order": issue.pin_position.unwrap_or(0),
    }))
}

/// What the comment shapes need of a comment, from the service's `Comment` or a timeline entry.
struct CommentView {
    id: CommentId,
    author: Option<IssueUser>,
    body: String,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl From<Comment> for CommentView {
    fn from(c: Comment) -> Self {
        Self {
            id: c.id,
            author: c.author,
            body: c.body,
            created_at: c.created_at,
            updated_at: c.updated_at,
        }
    }
}

fn comment_json(urls: &Urls, repo: &Repository, number: i64, comment: &CommentView) -> Value {
    let id = comment.id.get();
    json!({
        "id": id,
        "html_url": urls.html(&format!("/{}/issues/{number}#issuecomment-{id}", repo.full_name)),
        "pull_request_url": "",
        "issue_url": urls.html(&format!("/{}/issues/{number}", repo.full_name)),
        "user": author_json(urls, comment.author.as_ref()),
        "original_author": "",
        "original_author_id": 0,
        "body": comment.body,
        "assets": [],
        "created_at": time(comment.created_at),
        "updated_at": time(comment.updated_at),
    })
}

// ---------------------------------------------------------------------------------------------------
// Request helpers
// ---------------------------------------------------------------------------------------------------

pub(crate) fn number_of(text: &str) -> ApiResult<i64> {
    text.parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| ApiError::bad_request("index: not a number"))
}

pub(crate) fn issue_ref(owner: String, repo: String, index: &str) -> ApiResult<IssueRef> {
    Ok(IssueRef::new(repo_ref(owner, repo), number_of(index)?))
}

fn timestamp(text: &str, field: &str) -> ApiResult<Timestamp> {
    text.parse().map_err(|_| ApiError::invalid(field, "invalid"))
}

fn optional_timestamp(params: &Params, name: &str) -> ApiResult<Option<Timestamp>> {
    params.get(name).map(|text| timestamp(text, name)).transpose()
}

/// The labels or milestones named in a comma separated query value.
fn names(text: Option<&str>) -> Vec<String> {
    text.map(|text| {
        text.split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

/// The filters of the issue lists that Gitea has in common (issues and pull requests).
pub(crate) fn list_query(params: &Params, repo: RepoRef, kind: IssueKind) -> ApiResult<IssueQuery> {
    let mut query = IssueQuery::default();
    query.repo = Some(repo);
    query.kind = kind;
    query.state = match params.get("state") {
        None | Some("open") => StateFilter::Open,
        Some("closed") => StateFilter::Closed,
        Some("all") => StateFilter::All,
        Some(_) => return Err(ApiError::invalid("state", "invalid")),
    };
    query.labels = names(params.get("labels"));
    query.text = params.get("q").map(str::to_owned);
    query.milestone = names(params.get("milestones")).into_iter().next();
    query.updated_from = optional_timestamp(params, "since")?;
    query.updated_until = optional_timestamp(params, "before")?;
    query.author = params.get("created_by").map(str::to_owned);
    query.assignee = params.get("assigned_by").map(str::to_owned);
    query.mentioned = params.get("mentioned_by").map(str::to_owned);
    Ok(query)
}

async fn repository_of(api: &Api, actor: &Actor, owner: String, repo: String) -> ApiResult<Repository> {
    Ok(repos::get_repository(&api.ctx, actor, repo_ref(owner, repo)).await?)
}

/// `tea` sends `[0]` for no labels and `[""]` for no assignees: a zero or empty entry is none.
fn is_blank(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.as_i64().is_some_and(|id| id <= 0),
        Value::String(text) => text.is_empty(),
        Value::Null => true,
        _ => false,
    }
}

/// A label of the request: a number is an id, text a name.
fn label_of(value: &Value) -> ApiResult<LabelRef> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .map(|id| LabelRef::Id(LabelId::new(id)))
            .ok_or_else(|| ApiError::invalid("labels", "invalid")),
        Value::String(name) => Ok(LabelRef::Name(name.clone())),
        _ => Err(ApiError::invalid("labels", "invalid")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Issues
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/issues`: `type` is `issues` (default) or `pulls`.
async fn list(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let kind = match params.get("type") {
        None | Some("issues") => IssueKind::Issue,
        Some("pulls") => IssueKind::PullRequest,
        Some(_) => return Err(ApiError::invalid("type", "invalid")),
    };
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let query = list_query(&params, RepoRef::Id(found.id), kind)?;
    let listed = cx
        .collect(|page| issues::list_issues(&api.ctx, &actor, query.clone(), page))
        .await?;
    let mut out = Vec::with_capacity(listed.items.len());
    for item in &listed.items {
        let pull =
            (item.issue.kind == IssueKind::PullRequest).then(|| json!({"merged": false, "draft": false}));
        out.push(issue_json(&api, &actor, &found, &item.issue, pull).await?);
    }
    cx.respond(crate::paging::Listed {
        items: out,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /repos/issues/search`: issues and pull requests of every repository the caller may read (the same
/// service as the global search). `state` (default open), `labels`, `milestones`, `q`, `type` (`issues`,
/// `pulls`), `since`, `before`, `created`, `assigned` and `mentioned` (the caller), `owner` (a repository
/// owner; the issues of other owners are left out of the page). `team` and `priority_repo_id` are not
/// applied.
async fn search_issues(
    State(api): State<Api>,
    Caller(actor): Caller,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let kind = match params.get("type") {
        None | Some("issues") => IssueKind::Issue,
        Some("pulls") => IssueKind::PullRequest,
        Some(_) => return Err(ApiError::invalid("type", "invalid")),
    };
    let mut query = IssueQuery::default();
    query.kind = kind;
    query.state = match params.get("state") {
        None | Some("open") => StateFilter::Open,
        Some("closed") => StateFilter::Closed,
        Some("all") => StateFilter::All,
        Some(_) => return Err(ApiError::invalid("state", "invalid")),
    };
    query.labels = names(params.get("labels"));
    query.text = params.get("q").map(str::to_owned);
    query.milestone = names(params.get("milestones")).into_iter().next();
    query.updated_from = optional_timestamp(&params, "since")?;
    query.updated_until = optional_timestamp(&params, "before")?;
    let me = if ["created", "assigned", "mentioned"]
        .iter()
        .any(|name| params.flag(name).ok().flatten() == Some(true))
    {
        let id = signed_in(&actor)?;
        Some(
            cove_core::users::get_user(&api.ctx, &actor, cove_core::users::UserRef::Id(id))
                .await?
                .name,
        )
    } else {
        None
    };
    if params.flag("created")? == Some(true) {
        query.author = me.clone();
    }
    if params.flag("assigned")? == Some(true) {
        query.assignee = me.clone();
    }
    if params.flag("mentioned")? == Some(true) {
        query.mentioned = me;
    }
    let owner = params.get("owner").map(str::to_lowercase);
    let listed = cx
        .collect(|page| issues::list_issues(&api.ctx, &actor, query.clone(), page))
        .await?;
    let mut found: std::collections::HashMap<cove_core::RepoId, Repository> =
        std::collections::HashMap::new();
    let mut out = Vec::with_capacity(listed.items.len());
    for item in &listed.items {
        if owner
            .as_ref()
            .is_some_and(|o| item.repository.owner.to_lowercase() != *o)
        {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = found.entry(item.repository.id) {
            slot.insert(repos::get_repository(&api.ctx, &actor, RepoRef::Id(item.repository.id)).await?);
        }
        let repo = &found[&item.repository.id];
        let pull =
            (item.issue.kind == IssueKind::PullRequest).then(|| json!({"merged": false, "draft": false}));
        out.push(issue_json(&api, &actor, repo, &item.issue, pull).await?);
    }
    cx.respond(crate::paging::Listed {
        items: out,
        total: listed.total,
        has_more: listed.has_more,
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateIssueOption {
    title: String,
    body: String,
    assignee: Option<String>,
    assignees: Vec<String>,
    labels: Vec<Value>,
    milestone: Option<i64>,
    due_date: Option<String>,
    closed: bool,
}

/// `POST /repos/{owner}/{repo}/issues`.
async fn create(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreateIssueOption = json_body(&body)?;
    let found = repository_of(&api, &actor, owner, repo).await?;
    let made = issues::create_issue(
        &api.ctx,
        &actor,
        CreateIssue {
            repo: RepoRef::Id(found.id),
            title: input.title,
            body: input.body,
        },
    )
    .await?;
    let target = IssueRef::new(RepoRef::Id(found.id), made.number);
    add_labels_by_value(&api.ctx, &actor, &target, &input.labels).await?;
    for name in input
        .assignees
        .iter()
        .chain(input.assignee.iter())
        .filter(|n| !n.is_empty())
    {
        issues::add_assignee(
            &api.ctx,
            &actor,
            AssigneeChange {
                issue: target.clone(),
                user: UserRef::Name(name.clone()),
            },
        )
        .await?;
    }
    if let Some(id) = input.milestone.filter(|id| *id > 0) {
        issues::set_issue_milestone(
            &api.ctx,
            &actor,
            target.clone(),
            Some(MilestoneRef::Id(MilestoneId::new(id))),
        )
        .await?;
    }
    if let Some(due) = input.due_date.as_deref().filter(|d| !d.is_empty()) {
        issues::set_due_date(
            &api.ctx,
            &actor,
            target.clone(),
            Some(timestamp(due, "due_date")?),
        )
        .await?;
    }
    if input.closed {
        issues::close_issue(&api.ctx, &actor, target.clone(), StateReason::Completed).await?;
    }
    let current = issues::get_issue(&api.ctx, &actor, target).await?;
    Ok(created(&issue_json(&api, &actor, &found, &current, None).await?))
}

/// `GET /repos/{owner}/{repo}/issues/{index}`.
async fn get_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let target = issue_ref(owner, repo, &index)?;
    let issue = issues::get_issue(&api.ctx, &actor, target.clone()).await?;
    let pull = pull_meta(&api, &actor, &issue, target).await?;
    Ok(json(&issue_json(&api, &actor, &found, &issue, pull).await?))
}

/// The pull request meta of an issue that is one.
pub(crate) async fn pull_meta(
    api: &Api,
    actor: &Actor,
    issue: &Issue,
    target: IssueRef,
) -> ApiResult<Option<Value>> {
    if issue.kind != IssueKind::PullRequest {
        return Ok(None);
    }
    let pull = cove_core::pulls::get_pull_request(&api.ctx, actor, target).await?;
    Ok(Some(json!({
        "merged": pull.pull_state == cove_core::pulls::PullState::Merged,
        "merged_at": time_opt(pull.merged_at),
        "draft": pull.draft,
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditIssueOption {
    title: Option<String>,
    body: Option<String>,
    state: Option<String>,
    assignee: Option<String>,
    assignees: Option<Vec<String>>,
    milestone: Option<i64>,
    due_date: Option<String>,
    unset_due_date: bool,
}

/// Makes `wanted` the assignees of the issue: the others are removed, the missing ones added.
pub(crate) async fn replace_assignees(
    ctx: &cove_core::Ctx,
    actor: &Actor,
    target: &IssueRef,
    wanted: &[String],
) -> ApiResult<()> {
    let wanted: Vec<String> = wanted.iter().filter(|n| !n.is_empty()).cloned().collect();
    let wanted = wanted.as_slice();
    let now = issues::list_assignees(ctx, actor, target.clone()).await?;
    for user in &now {
        if !wanted.iter().any(|w| w.eq_ignore_ascii_case(&user.name)) {
            issues::remove_assignee(
                ctx,
                actor,
                AssigneeChange {
                    issue: target.clone(),
                    user: UserRef::Id(user.id),
                },
            )
            .await?;
        }
    }
    for name in wanted {
        if !now.iter().any(|u| u.name.eq_ignore_ascii_case(name)) {
            issues::add_assignee(
                ctx,
                actor,
                AssigneeChange {
                    issue: target.clone(),
                    user: UserRef::Name(name.clone()),
                },
            )
            .await?;
        }
    }
    Ok(())
}

/// The milestone of an edit option: `0` clears it.
pub(crate) async fn set_milestone(
    ctx: &cove_core::Ctx,
    actor: &Actor,
    target: &IssueRef,
    id: i64,
) -> ApiResult<()> {
    let milestone = (id > 0).then(|| MilestoneRef::Id(MilestoneId::new(id)));
    issues::set_issue_milestone(ctx, actor, target.clone(), milestone).await?;
    Ok(())
}

/// The deadline of an edit option.
pub(crate) async fn set_deadline(
    ctx: &cove_core::Ctx,
    actor: &Actor,
    target: &IssueRef,
    unset: bool,
    due: Option<&str>,
) -> ApiResult<()> {
    if unset {
        issues::set_due_date(ctx, actor, target.clone(), None).await?;
    } else if let Some(due) = due.filter(|d| !d.is_empty()) {
        issues::set_due_date(ctx, actor, target.clone(), Some(timestamp(due, "due_date")?)).await?;
    }
    Ok(())
}

/// The labels of a create or edit option, added by id or by name.
pub(crate) async fn add_labels_by_value(
    ctx: &cove_core::Ctx,
    actor: &Actor,
    target: &IssueRef,
    labels: &[Value],
) -> ApiResult<()> {
    for label in labels.iter().filter(|l| !is_blank(l)) {
        issues::add_issue_label(ctx, actor, target.clone(), label_of(label)?).await?;
    }
    Ok(())
}

/// `PATCH /repos/{owner}/{repo}/issues/{index}`: answers `201` with the issue, as Gitea does.
async fn edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditIssueOption = json_body(&body)?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let target = issue_ref(owner, repo, &index)?;
    let ctx = &api.ctx;
    let mut current = issues::get_issue(ctx, &actor, target.clone()).await?;
    if input.title.is_some() || input.body.is_some() {
        current = issues::update_issue(
            ctx,
            &actor,
            UpdateIssue {
                issue: target.clone(),
                title: input.title,
                body: input.body,
            },
        )
        .await?;
    }
    if input.assignees.is_some() || input.assignee.is_some() {
        let mut wanted: Vec<String> = input.assignees.clone().unwrap_or_default();
        wanted.extend(input.assignee.clone());
        replace_assignees(ctx, &actor, &target, &wanted).await?;
    }
    if let Some(id) = input.milestone {
        set_milestone(ctx, &actor, &target, id).await?;
    }
    set_deadline(
        ctx,
        &actor,
        &target,
        input.unset_due_date,
        input.due_date.as_deref(),
    )
    .await?;
    match input.state.as_deref() {
        None | Some("") => {}
        Some("closed") => {
            if current.state == IssueState::Open {
                issues::close_issue(ctx, &actor, target.clone(), StateReason::Completed).await?;
            }
        }
        Some("open") => {
            if current.state == IssueState::Closed {
                issues::reopen_issue(ctx, &actor, target.clone()).await?;
            }
        }
        Some(_) => return Err(ApiError::invalid("state", "invalid")),
    }
    let issue = issues::get_issue(ctx, &actor, target.clone()).await?;
    let pull = pull_meta(&api, &actor, &issue, target).await?;
    Ok(created(&issue_json(&api, &actor, &found, &issue, pull).await?))
}

// ---------------------------------------------------------------------------------------------------
// Comments
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/issues/{index}/comments`: the comments of the timeline; `since` and `before`
/// filter by update time.
async fn list_comments(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let target = issue_ref(owner, repo, &index)?;
    let since = optional_timestamp(&params, "since")?;
    let before = optional_timestamp(&params, "before")?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page: PageRequest| {
            let target = target.clone();
            let api = &api;
            let actor = &actor;
            async move {
                let page = issues::list_timeline(&api.ctx, actor, target.clone(), page).await?;
                let items = page
                    .items
                    .into_iter()
                    .filter_map(|entry| match entry.event {
                        TimelineEvent::Comment {
                            body,
                            updated_at,
                            edited_at: _,
                        } => Some(CommentView {
                            id: CommentId::new(entry.id.get()),
                            author: entry.actor,
                            body,
                            created_at: entry.created_at,
                            updated_at,
                        }),
                        _ => None,
                    })
                    .filter(|c| {
                        since.is_none_or(|s| c.updated_at >= s) && before.is_none_or(|b| c.updated_at <= b)
                    })
                    .collect();
                Ok::<_, Error>(Page {
                    items,
                    next_cursor: page.next_cursor,
                })
            }
        })
        .await?;
    cx.respond(listed.map(|c| comment_json(&urls, &found, target.number, &c)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CommentOption {
    body: String,
}

/// `POST /repos/{owner}/{repo}/issues/{index}/comments`.
async fn create_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CommentOption = json_body(&body)?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let target = issue_ref(owner, repo, &index)?;
    let made = issues::create_comment(
        &api.ctx,
        &actor,
        CreateComment {
            issue: target.clone(),
            body: input.body,
        },
    )
    .await?;
    Ok(created(&comment_json(
        &Urls::new(&api),
        &found,
        target.number,
        &made.into(),
    )))
}

fn comment_id(text: &str) -> ApiResult<CommentId> {
    text.parse::<i64>()
        .map(CommentId::new)
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

/// `PATCH /repos/{owner}/{repo}/issues/{index}/comments/{id}`.
async fn edit_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CommentOption = json_body(&body)?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let target = issue_ref(owner, repo, &index)?;
    let changed = issues::edit_comment(
        &api.ctx,
        &actor,
        EditComment {
            issue: target.clone(),
            comment: comment_id(&id)?,
            body: input.body,
        },
    )
    .await?;
    Ok(json(&comment_json(
        &Urls::new(&api),
        &found,
        target.number,
        &changed.into(),
    )))
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/comments/{id}`.
async fn delete_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
) -> ApiResult {
    issues::delete_comment(
        &api.ctx,
        &actor,
        issue_ref(owner, repo, &index)?,
        comment_id(&id)?,
    )
    .await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Labels of an issue
// ---------------------------------------------------------------------------------------------------

async fn labels_response(
    api: &Api,
    owner: String,
    repo: String,
    actor: &Actor,
    labels: &[Label],
) -> ApiResult {
    let found = repository_of(api, actor, owner, repo).await?;
    let urls = Urls::new(api);
    Ok(json(
        &labels
            .iter()
            .map(|l| label_json(&urls, &found, l))
            .collect::<Vec<_>>(),
    ))
}

/// `GET /repos/{owner}/{repo}/issues/{index}/labels`.
async fn issue_labels(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    let labels =
        issues::list_issue_labels(&api.ctx, &actor, issue_ref(owner.clone(), repo.clone(), &index)?).await?;
    labels_response(&api, owner, repo, &actor, &labels).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct IssueLabelsOption {
    labels: Vec<Value>,
}

/// `POST /repos/{owner}/{repo}/issues/{index}/labels`: adds labels, by id or by name.
async fn add_labels(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: IssueLabelsOption = json_body(&body)?;
    let target = issue_ref(owner.clone(), repo.clone(), &index)?;
    let mut labels = issues::list_issue_labels(&api.ctx, &actor, target.clone()).await?;
    for label in &input.labels {
        labels = issues::add_issue_label(&api.ctx, &actor, target.clone(), label_of(label)?).await?;
    }
    labels_response(&api, owner, repo, &actor, &labels).await
}

/// `PUT /repos/{owner}/{repo}/issues/{index}/labels`: the labels of the issue become exactly these.
async fn replace_labels(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: IssueLabelsOption = json_body(&body)?;
    let target = issue_ref(owner.clone(), repo.clone(), &index)?;
    let wanted = input.labels.iter().map(label_of).collect::<ApiResult<Vec<_>>>()?;
    let now = issues::list_issue_labels(&api.ctx, &actor, target.clone()).await?;
    for label in &now {
        let keep = wanted.iter().any(|w| match w {
            LabelRef::Id(id) => *id == label.id,
            LabelRef::Name(name) => name.eq_ignore_ascii_case(&label.name),
            LabelRef::Organization { .. } => false,
        });
        if !keep {
            issues::remove_issue_label(&api.ctx, &actor, target.clone(), LabelRef::Id(label.id)).await?;
        }
    }
    let mut labels = issues::list_issue_labels(&api.ctx, &actor, target.clone()).await?;
    for label in wanted {
        labels = issues::add_issue_label(&api.ctx, &actor, target.clone(), label).await?;
    }
    labels_response(&api, owner, repo, &actor, &labels).await
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/labels`.
async fn clear_labels(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    let target = issue_ref(owner, repo, &index)?;
    for label in issues::list_issue_labels(&api.ctx, &actor, target.clone()).await? {
        issues::remove_issue_label(&api.ctx, &actor, target.clone(), LabelRef::Id(label.id)).await?;
    }
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/labels/{id}`.
async fn remove_label(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
) -> ApiResult {
    let label = match id.parse::<i64>() {
        Ok(id) => LabelRef::Id(LabelId::new(id)),
        Err(_) => LabelRef::Name(id),
    };
    issues::remove_issue_label(&api.ctx, &actor, issue_ref(owner, repo, &index)?, label).await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Lock, pin, deadline, subscriptions
// ---------------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct LockIssueOption {
    lock_reason: String,
}

/// `PUT /repos/{owner}/{repo}/issues/{index}/lock`.
async fn lock(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: LockIssueOption = json_body(&body)?;
    let reason = match input.lock_reason.as_str() {
        "" => None,
        text => Some(LockReason::parse(text).ok_or_else(|| ApiError::invalid("lock_reason", "invalid"))?),
    };
    issues::lock_issue(&api.ctx, &actor, issue_ref(owner, repo, &index)?, reason).await?;
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/lock`.
async fn unlock(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    issues::unlock_issue(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    Ok(no_content())
}

/// `POST /repos/{owner}/{repo}/issues/{index}/pin`.
async fn pin(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    issues::pin_issue(&api.ctx, &actor, issue_ref(owner, repo, &index)?, None).await?;
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/pin`.
async fn unpin(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    issues::unpin_issue(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    Ok(no_content())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditDeadlineOption {
    due_date: Option<String>,
}

/// `POST /repos/{owner}/{repo}/issues/{index}/deadline`: `201` with the new date (`null` clears it).
async fn deadline(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditDeadlineOption = json_body(&body)?;
    let due = input
        .due_date
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| timestamp(d, "due_date"))
        .transpose()?;
    let issue = issues::set_due_date(&api.ctx, &actor, issue_ref(owner, repo, &index)?, due).await?;
    Ok(created(&json!({"due_date": time_opt(issue.due_at)})))
}

fn watch_info(
    urls: &Urls,
    repo: &Repository,
    number: i64,
    subscription: &notifications::IssueSubscription,
) -> Value {
    json!({
        "subscribed": subscription.state == notifications::SubscriptionState::Following,
        "ignored": subscription.state == notifications::SubscriptionState::Muted,
        "reason": null,
        "created_at": time(Timestamp::now()),
        "url": urls.api(&format!("/repos/{}/issues/{number}/subscriptions", repo.full_name)),
        "repository_url": urls.api(&format!("/repos/{}", repo.full_name)),
    })
}

/// `GET /repos/{owner}/{repo}/issues/{index}/subscriptions/check`.
async fn check_subscription(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    signed_in(&actor)?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let target = issue_ref(owner, repo, &index)?;
    let state = notifications::get_issue_subscription(&api.ctx, &actor, target.clone()).await?;
    Ok(json(&watch_info(&Urls::new(&api), &found, target.number, &state)))
}

/// The subscription of the named user; only one's own can be changed here.
async fn set_subscription(
    api: Api,
    actor: Actor,
    owner: String,
    repo: String,
    index: String,
    user: String,
    subscribed: bool,
) -> ApiResult {
    let me = signed_in(&actor)?;
    let account = cove_core::users::get_user(&api.ctx, &actor, UserRef::Name(user)).await?;
    if account.id != me {
        return Err(Error::Forbidden.into());
    }
    let target = issue_ref(owner.clone(), repo.clone(), &index)?;
    let before = notifications::get_issue_subscription(&api.ctx, &actor, target.clone()).await?;
    let following = before.state == notifications::SubscriptionState::Following;
    // Gitea answers 201 when the subscription changed and 200 when it was as asked.
    let status = if following == subscribed {
        http::StatusCode::OK
    } else {
        notifications::set_issue_subscription(&api.ctx, &actor, target, subscribed).await?;
        http::StatusCode::CREATED
    };
    Ok(json_status(status, &Value::Null))
}

/// `PUT /repos/{owner}/{repo}/issues/{index}/subscriptions/{user}`.
async fn subscribe(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, user)): Path<(String, String, String, String)>,
) -> ApiResult {
    set_subscription(api, actor, owner, repo, index, user, true).await
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}/subscriptions/{user}`.
async fn unsubscribe(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, user)): Path<(String, String, String, String)>,
) -> ApiResult {
    set_subscription(api, actor, owner, repo, index, user, false).await
}

// ---------------------------------------------------------------------------------------------------
// Labels of a repository
// ---------------------------------------------------------------------------------------------------

fn label_ref(text: &str) -> LabelRef {
    match text.parse::<i64>() {
        Ok(id) => LabelRef::Id(LabelId::new(id)),
        Err(_) => LabelRef::Name(text.to_owned()),
    }
}

/// A color as the service stores it (`#rrggbb`); Gitea's clients send it with or without the `#`.
fn color_of(text: &str) -> String {
    format!("#{}", text.trim_start_matches('#'))
}

/// `GET /repos/{owner}/{repo}/labels`.
async fn list_labels(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner, repo).await?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| issues::list_labels(&api.ctx, &actor, RepoRef::Id(found.id), page))
        .await?;
    cx.respond(listed.map(|l| label_json(&urls, &found, &l)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LabelOption {
    name: Option<String>,
    color: Option<String>,
    description: Option<String>,
    exclusive: Option<bool>,
}

/// `POST /repos/{owner}/{repo}/labels`.
async fn create_label(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: LabelOption = json_body(&body)?;
    let found = repository_of(&api, &actor, owner, repo).await?;
    let made = issues::create_label(
        &api.ctx,
        &actor,
        CreateLabel {
            repo: RepoRef::Id(found.id),
            name: input.name.unwrap_or_default(),
            color: color_of(&input.color.unwrap_or_default()),
            description: input.description.unwrap_or_default(),
            exclusive: input.exclusive.unwrap_or(false),
        },
    )
    .await?;
    Ok(created(&label_json(&Urls::new(&api), &found, &made)))
}

/// `GET /repos/{owner}/{repo}/labels/{id}`.
async fn get_label(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner, repo).await?;
    let label = issues::get_label(&api.ctx, &actor, RepoRef::Id(found.id), label_ref(&id)).await?;
    Ok(json(&label_json(&Urls::new(&api), &found, &label)))
}

/// `PATCH /repos/{owner}/{repo}/labels/{id}`.
async fn edit_label(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: LabelOption = json_body(&body)?;
    let found = repository_of(&api, &actor, owner, repo).await?;
    let changed = issues::update_label(
        &api.ctx,
        &actor,
        UpdateLabel {
            repo: RepoRef::Id(found.id),
            label: label_ref(&id),
            name: input.name,
            color: input.color.as_deref().map(color_of),
            description: input.description,
            exclusive: input.exclusive,
        },
    )
    .await?;
    Ok(json(&label_json(&Urls::new(&api), &found, &changed)))
}

/// `DELETE /repos/{owner}/{repo}/labels/{id}`.
async fn delete_label(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    issues::delete_label(&api.ctx, &actor, repo_ref(owner, repo), label_ref(&id)).await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Milestones
// ---------------------------------------------------------------------------------------------------

fn milestone_ref(text: &str) -> MilestoneRef {
    match text.parse::<i64>() {
        Ok(id) => MilestoneRef::Id(MilestoneId::new(id)),
        Err(_) => MilestoneRef::Title(text.to_owned()),
    }
}

/// `GET /repos/{owner}/{repo}/milestones`: `state` is `open` (default), `closed` or `all`; `name` filters
/// by title.
async fn list_milestones(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let state = match params.get("state") {
        None | Some("open") => Some(IssueState::Open),
        Some("closed") => Some(IssueState::Closed),
        Some("all") => None,
        Some(_) => return Err(ApiError::invalid("state", "invalid")),
    };
    let name = params.get("name").map(str::to_lowercase);
    let target = repo_ref(owner, repo);
    let mut listed = cx
        .collect(|page| issues::list_milestones(&api.ctx, &actor, target.clone(), state, page))
        .await?;
    if let Some(name) = name {
        listed.items.retain(|m| m.title.to_lowercase() == name);
    }
    cx.respond(listed.map(|m| milestone_json(&m)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MilestoneOption {
    title: Option<String>,
    description: Option<String>,
    due_on: Option<String>,
    state: Option<String>,
}

fn due_of(option: &MilestoneOption) -> ApiResult<Option<Timestamp>> {
    option
        .due_on
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| timestamp(d, "due_on"))
        .transpose()
}

/// `POST /repos/{owner}/{repo}/milestones`.
async fn create_milestone(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: MilestoneOption = json_body(&body)?;
    let target = repo_ref(owner, repo);
    let made = issues::create_milestone(
        &api.ctx,
        &actor,
        CreateMilestone {
            repo: target.clone(),
            title: input.title.clone().unwrap_or_default(),
            description: input.description.clone().unwrap_or_default(),
            due_at: due_of(&input)?,
        },
    )
    .await?;
    let made = if input.state.as_deref() == Some("closed") {
        issues::close_milestone(&api.ctx, &actor, target, MilestoneRef::Id(made.id)).await?
    } else {
        made
    };
    Ok(created(&milestone_json(&made)))
}

/// `GET /repos/{owner}/{repo}/milestones/{id}`: by id or by title.
async fn get_milestone(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    let found = issues::get_milestone(&api.ctx, &actor, repo_ref(owner, repo), milestone_ref(&id)).await?;
    Ok(json(&milestone_json(&found)))
}

/// `PATCH /repos/{owner}/{repo}/milestones/{id}`.
async fn edit_milestone(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: MilestoneOption = json_body(&body)?;
    let target = repo_ref(owner, repo);
    let reference = milestone_ref(&id);
    let mut current = issues::update_milestone(
        &api.ctx,
        &actor,
        UpdateMilestone {
            repo: target.clone(),
            milestone: reference.clone(),
            title: input.title.clone(),
            description: input.description.clone(),
            due_at: due_of(&input)?,
            clear_due_at: false,
        },
    )
    .await?;
    match input.state.as_deref() {
        Some("closed") if current.state == IssueState::Open => {
            current = issues::close_milestone(&api.ctx, &actor, target, MilestoneRef::Id(current.id)).await?;
        }
        Some("open") if current.state == IssueState::Closed => {
            current =
                issues::reopen_milestone(&api.ctx, &actor, target, MilestoneRef::Id(current.id)).await?;
        }
        _ => {}
    }
    Ok(json(&milestone_json(&current)))
}

/// `DELETE /repos/{owner}/{repo}/milestones/{id}`.
async fn delete_milestone(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    issues::delete_milestone(&api.ctx, &actor, repo_ref(owner, repo), milestone_ref(&id)).await?;
    Ok(no_content())
}
