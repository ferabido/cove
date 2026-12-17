//! Pull requests, their reviews and review requests: `/repos/{owner}/{repo}/pulls`.

// The core's option structs are `#[non_exhaustive]`: they are built from `Default` and filled in.
#![allow(clippy::field_reassign_with_default)]

use axum::extract::{Path, State};
use axum::response::IntoResponse;
use cove_core::code::{DiffDetail, DiffFile, FileStatus};
use cove_core::issues::{IssueKind, IssueRef, IssueState};
use cove_core::pulls::{
    self, CreatePullRequest, DiffScope, DismissReview, ListPullCommits, ListPullRequests, ListReviewThreads,
    MergeOutcome, MergePullRequest, MergeStyle, Mergeability, PullDiffRequest, PullRequest, PullState,
    PullStateFilter, Review, ReviewRequestChange, ReviewState, ReviewTarget, ReviewVerdict, SubmitReview,
    ThreadFilter, UpdateBranch, UpdateMethod, UpdatePullRequest,
};
use cove_core::repos::{self, RepoRef, Repository};
use cove_core::users::UserRef;
use cove_core::{Actor, Error, PageRequest, ReviewId};
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

use super::issues::{
    add_labels_by_value, issue_json, issue_ref, issue_user, list_query, number_of, replace_assignees,
    set_deadline, set_milestone,
};
use super::{created, json, json_status, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, repository, time, time_opt};
use crate::paging::{Listed, PageCx};
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::git_data::commit_json;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/pulls", list);
    routes.post("/repos/{owner}/{repo}/pulls", create);
    routes.get("/repos/{owner}/{repo}/pulls/{base}/{head}", get_by_branches);
    routes.get("/repos/{owner}/{repo}/pulls/{index}", get_one);
    routes.alias("get", "/repos/{owner}/{repo}/pulls/{index}.{diffType}");
    routes.patch("/repos/{owner}/{repo}/pulls/{index}", edit);
    routes.get("/repos/{owner}/{repo}/pulls/{index}/commits", commits);
    routes.get("/repos/{owner}/{repo}/pulls/{index}/files", files);
    routes.get("/repos/{owner}/{repo}/pulls/{index}/merge", is_merged);
    routes.post("/repos/{owner}/{repo}/pulls/{index}/merge", merge);
    routes.post("/repos/{owner}/{repo}/pulls/{index}/update", update_branch);
    routes.post(
        "/repos/{owner}/{repo}/pulls/{index}/requested_reviewers",
        request_reviewers,
    );
    routes.delete(
        "/repos/{owner}/{repo}/pulls/{index}/requested_reviewers",
        remove_requested_reviewers,
    );
    routes.get("/repos/{owner}/{repo}/pulls/{index}/reviews", list_reviews);
    routes.post("/repos/{owner}/{repo}/pulls/{index}/reviews", create_review);
    routes.get("/repos/{owner}/{repo}/pulls/{index}/reviews/{id}", get_review);
    routes.post("/repos/{owner}/{repo}/pulls/{index}/reviews/{id}", submit_review);
    routes.delete("/repos/{owner}/{repo}/pulls/{index}/reviews/{id}", delete_review);
    routes.get(
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/comments",
        review_comments,
    );
    routes.post(
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/dismissals",
        dismiss_review,
    );
    routes.post(
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/undismissals",
        undismiss_review,
    );
    routes.delete("/repos/{owner}/{repo}/pulls/{index}/merge", cancel_auto_merge);
    routes.get("/repos/{owner}/{repo}/commits/{sha}/pull", commit_pull);
}

// ---------------------------------------------------------------------------------------------------
// Shapes
// ---------------------------------------------------------------------------------------------------

fn branch_info(urls: &Urls, label_owner: &str, branch: &str, sha: &str, repo: Option<&Repository>) -> Value {
    json!({
        "label": format!("{label_owner}:{branch}"),
        "ref": branch,
        "sha": sha,
        "repo_id": repo.map_or(0, |r| r.id.get()),
        "repo": repo.map(|r| repository(urls, r)),
    })
}

/// Gitea's `PullRequest`. The line counts (`additions`, `deletions`, `changed_files`) are `0`: they need the
/// whole diff, which `/pulls/{index}/files` has; `merged_by` is `null`.
pub(crate) async fn pull_json(
    api: &Api,
    actor: &Actor,
    repo: &Repository,
    pull: &PullRequest,
) -> ApiResult<Value> {
    let urls = Urls::new(api);
    let number = pull.issue.number;
    let target = IssueRef::new(RepoRef::Id(repo.id), number);
    let merged = pull.pull_state == PullState::Merged;
    let meta = json!({"merged": merged, "merged_at": time_opt(pull.merged_at), "draft": pull.draft});
    let base_issue = issue_json(api, actor, repo, &pull.issue, Some(meta)).await?;
    let head_repo = match pull.head_repository.as_ref().and_then(|h| h.id) {
        Some(id) if id != repo.id => repos::get_repository(&api.ctx, actor, RepoRef::Id(id)).await.ok(),
        _ => None,
    };
    let head_owner = match (&pull.head_repository, &head_repo) {
        (_, Some(found)) => found.owner.name.clone(),
        (Some(h), None) => h.full_name.split('/').next().unwrap_or_default().to_owned(),
        (None, None) => repo.owner.name.clone(),
    };
    let head_repo_ref = head_repo.as_ref().or_else(|| {
        pull.head_repository
            .as_ref()
            .is_none_or(|h| h.id.is_none_or(|id| id == repo.id))
            .then_some(repo)
    });
    let requests = pulls::list_review_requests(&api.ctx, actor, target)
        .await
        .unwrap_or_default();
    let requested: Vec<GUser> = requests
        .iter()
        .filter_map(|r| r.user.as_ref())
        .map(|u| issue_user(&urls, u))
        .collect();
    let mergeable = matches!(pull.mergeability, Mergeability::Mergeable);
    let path = &repo.full_name;
    let mut out = json!({
        "id": pull.issue.id.get(),
        "url": urls.html(&format!("/{path}/pulls/{number}")),
        "html_url": urls.html(&format!("/{path}/pulls/{number}")),
        "diff_url": urls.html(&format!("/{path}/pulls/{number}.diff")),
        "patch_url": urls.html(&format!("/{path}/pulls/{number}.patch")),
        "number": number,
        "state": if pull.pull_state == PullState::Open { "open" } else { "closed" },
        "title": pull.issue.title,
        "body": pull.issue.body,
        "draft": pull.draft,
        "merged": merged,
        "merged_at": time_opt(pull.merged_at),
        "merged_by": null,
        "merge_commit_sha": pull.merge_commit,
        "merge_base": pull.merge_base.clone().unwrap_or_default(),
        "mergeable": mergeable,
        "allow_maintainer_edit": false,
        "additions": 0,
        "deletions": 0,
        "changed_files": 0,
        "review_comments": 0,
        "requested_reviewers": requested,
        "requested_reviewers_teams": [],
        "base": branch_info(&urls, &repo.owner.name, &pull.base_branch, &pull.base_commit, Some(repo)),
        "head": branch_info(&urls, &head_owner, &pull.head_branch, &pull.head_commit, head_repo_ref),
    });
    // The shared part comes from the issue: author, labels, milestone, assignees, times.
    if let (Some(target), Some(source)) = (out.as_object_mut(), base_issue.as_object()) {
        for key in [
            "user",
            "labels",
            "milestone",
            "assignee",
            "assignees",
            "comments",
            "is_locked",
            "created_at",
            "updated_at",
            "closed_at",
            "due_date",
            "pin_order",
        ] {
            if let Some(value) = source.get(key) {
                target.insert(key.to_owned(), value.clone());
            }
        }
    }
    Ok(out)
}

async fn repository_of(api: &Api, actor: &Actor, owner: String, repo: String) -> ApiResult<Repository> {
    Ok(repos::get_repository(&api.ctx, actor, repo_ref(owner, repo)).await?)
}

async fn load(
    api: &Api,
    actor: &Actor,
    owner: String,
    repo: String,
    index: &str,
) -> ApiResult<(Repository, PullRequest)> {
    let found = repository_of(api, actor, owner.clone(), repo.clone()).await?;
    let number = number_of(index.split('.').next().unwrap_or(index))?;
    let pull = pulls::get_pull_request(&api.ctx, actor, IssueRef::new(repo_ref(owner, repo), number)).await?;
    Ok((found, pull))
}

fn target(owner: String, repo: String, index: &str) -> ApiResult<IssueRef> {
    issue_ref(owner, repo, index)
}

// ---------------------------------------------------------------------------------------------------
// Listing, creating, reading and editing
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/pulls`: `state` is `open` (default), `closed` (closed or merged) or `all`.
async fn list(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner, repo).await?;
    let mut query = ListPullRequests::in_repo(RepoRef::Id(found.id));
    query.state = match params.get("state") {
        None | Some("open") => PullStateFilter::Open,
        Some("closed") => PullStateFilter::Finished,
        Some("all") => PullStateFilter::All,
        Some(_) => return Err(ApiError::invalid("state", "invalid")),
    };
    query.filters = list_query(&params, RepoRef::Id(found.id), IssueKind::PullRequest)?;
    query.filters.author = params.get("poster").map(str::to_owned);
    query.base = params.get("base_branch").map(str::to_owned);
    let listed = cx
        .collect(|page| pulls::list_pull_requests(&api.ctx, &actor, query.clone(), page))
        .await?;
    let mut out = Vec::with_capacity(listed.items.len());
    for item in &listed.items {
        let number = item.listed.issue.number;
        let pull =
            pulls::get_pull_request(&api.ctx, &actor, IssueRef::new(RepoRef::Id(found.id), number)).await?;
        out.push(pull_json(&api, &actor, &found, &pull).await?);
    }
    cx.respond(Listed {
        items: out,
        total: listed.total,
        has_more: listed.has_more,
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreatePullRequestOption {
    title: String,
    body: String,
    head: String,
    base: String,
    assignee: Option<String>,
    assignees: Vec<String>,
    labels: Vec<Value>,
    milestone: Option<i64>,
    due_date: Option<String>,
    reviewers: Vec<String>,
    team_reviewers: Vec<String>,
}

/// The head of a request: `branch`, or `owner:branch` for a branch of the owner's fork.
async fn head_of(
    api: &Api,
    actor: &Actor,
    base: &Repository,
    head: &str,
) -> ApiResult<(Option<RepoRef>, String)> {
    let Some((owner, branch)) = head.split_once(':') else {
        return Ok((None, head.to_owned()));
    };
    if owner.eq_ignore_ascii_case(&base.owner.name) {
        return Ok((None, branch.to_owned()));
    }
    let mut cursor = None;
    for _ in 0..20 {
        let page = repos::list_forks(
            &api.ctx,
            actor,
            RepoRef::Id(base.id),
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        if let Some(fork) = page
            .items
            .iter()
            .find(|f| f.owner.name.eq_ignore_ascii_case(owner))
        {
            return Ok((Some(RepoRef::Id(fork.id)), branch.to_owned()));
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Err(ApiError::invalid("head", "unknown"))
}

/// `POST /repos/{owner}/{repo}/pulls`.
async fn create(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreatePullRequestOption = json_body(&body)?;
    let found = repository_of(&api, &actor, owner, repo).await?;
    let (head_repo, head) = head_of(&api, &actor, &found, &input.head).await?;
    let made = pulls::create_pull_request(
        &api.ctx,
        &actor,
        CreatePullRequest {
            repo: RepoRef::Id(found.id),
            head_repo,
            head,
            base: Some(input.base).filter(|b| !b.is_empty()),
            title: Some(input.title).filter(|t| !t.is_empty()),
            body: Some(input.body).filter(|b| !b.is_empty()),
            draft: false,
        },
    )
    .await?;
    let reference = IssueRef::new(RepoRef::Id(found.id), made.issue.number);
    add_labels_by_value(&api.ctx, &actor, &reference, &input.labels).await?;
    let mut assignees = input.assignees.clone();
    assignees.extend(input.assignee.clone());
    assignees.retain(|a| !a.is_empty());
    if !assignees.is_empty() {
        replace_assignees(&api.ctx, &actor, &reference, &assignees).await?;
    }
    if let Some(id) = input.milestone.filter(|id| *id > 0) {
        set_milestone(&api.ctx, &actor, &reference, id).await?;
    }
    set_deadline(&api.ctx, &actor, &reference, false, input.due_date.as_deref()).await?;
    if !input.reviewers.is_empty() || !input.team_reviewers.is_empty() {
        pulls::request_reviews(
            &api.ctx,
            &actor,
            ReviewRequestChange {
                pull: reference.clone(),
                users: input.reviewers.iter().cloned().map(UserRef::Name).collect(),
                teams: input.team_reviewers.clone(),
            },
        )
        .await?;
    }
    let current = pulls::get_pull_request(&api.ctx, &actor, reference).await?;
    Ok(created(&pull_json(&api, &actor, &found, &current).await?))
}

/// `GET /repos/{owner}/{repo}/pulls/{base}/{head}`: the pull request from `head` into `base`.
async fn get_by_branches(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, base, head)): Path<(String, String, String, String)>,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner, repo).await?;
    let mut query = ListPullRequests::in_repo(RepoRef::Id(found.id));
    query.state = PullStateFilter::All;
    query.base = Some(base);
    query.head = Some(head.rsplit(':').next().unwrap_or(&head).to_owned());
    let page = pulls::list_pull_requests(&api.ctx, &actor, query, PageRequest::first().with_limit(1)).await?;
    let item = page.items.first().ok_or_else(ApiError::not_found)?;
    let pull = pulls::get_pull_request(
        &api.ctx,
        &actor,
        IssueRef::new(RepoRef::Id(found.id), item.listed.issue.number),
    )
    .await?;
    Ok(json(&pull_json(&api, &actor, &found, &pull).await?))
}

/// `GET /repos/{owner}/{repo}/pulls/{index}`, and `{index}.diff` and `{index}.patch`.
async fn get_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    if let Some((_, kind)) = index.split_once('.') {
        if kind != "diff" && kind != "patch" {
            return Err(ApiError::not_found());
        }
        return diff_text(&api, &actor, owner, repo, &index).await;
    }
    let (found, pull) = load(&api, &actor, owner, repo, &index).await?;
    Ok(json(&pull_json(&api, &actor, &found, &pull).await?))
}

/// The pages of a diff read for a download (a bounded number: the answer is cut after that).
const DIFF_PAGES_MAX: usize = 20;

/// `GET /repos/{owner}/{repo}/pulls/{index}.diff|.patch`: the unified diff against the merge base. `.patch`
/// has the same text (git's mail headers are not written).
async fn diff_text(api: &Api, actor: &Actor, owner: String, repo: String, index: &str) -> ApiResult {
    let number = number_of(index.split('.').next().unwrap_or(index))?;
    let reference = IssueRef::new(repo_ref(owner, repo), number);
    let mut text = String::new();
    let mut cursor = None;
    for _ in 0..DIFF_PAGES_MAX {
        let mut view = cove_core::code::DiffView::default();
        view.detail = DiffDetail::Hunks;
        view.totals = false;
        view.files = Some(300);
        view.cursor = cursor.take();
        let result = pulls::get_pull_diff(
            &api.ctx,
            actor,
            PullDiffRequest {
                pull: reference.clone(),
                scope: DiffScope::Whole,
                view,
            },
        )
        .await?;
        for file in &result.diff.files.items {
            file.write_patch(&mut text);
        }
        match result.diff.files.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let mut response = (StatusCode::OK, text).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok(response)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditPullRequestOption {
    title: Option<String>,
    body: Option<String>,
    base: Option<String>,
    state: Option<String>,
    assignee: Option<String>,
    assignees: Option<Vec<String>>,
    labels: Option<Vec<Value>>,
    milestone: Option<i64>,
    due_date: Option<String>,
    unset_due_date: bool,
}

/// `PATCH /repos/{owner}/{repo}/pulls/{index}`: `201` with the pull request, as Gitea answers.
async fn edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditPullRequestOption = json_body(&body)?;
    let (found, mut current) = load(&api, &actor, owner.clone(), repo.clone(), &index).await?;
    let reference = target(owner, repo, &index)?;
    let ctx = &api.ctx;
    if input.title.is_some() || input.body.is_some() || input.base.is_some() {
        current = pulls::update_pull_request(
            ctx,
            &actor,
            UpdatePullRequest {
                pull: reference.clone(),
                title: input.title,
                body: input.body,
                draft: None,
                base: input.base.filter(|b| !b.is_empty()),
            },
        )
        .await?;
    }
    if input.assignees.is_some() || input.assignee.is_some() {
        let mut wanted = input.assignees.clone().unwrap_or_default();
        wanted.extend(input.assignee.clone());
        replace_assignees(ctx, &actor, &reference, &wanted).await?;
    }
    if let Some(labels) = &input.labels {
        let now = cove_core::issues::list_issue_labels(ctx, &actor, reference.clone()).await?;
        for label in now {
            cove_core::issues::remove_issue_label(
                ctx,
                &actor,
                reference.clone(),
                cove_core::issues::LabelRef::Id(label.id),
            )
            .await?;
        }
        add_labels_by_value(ctx, &actor, &reference, labels).await?;
    }
    if let Some(id) = input.milestone {
        set_milestone(ctx, &actor, &reference, id).await?;
    }
    set_deadline(
        ctx,
        &actor,
        &reference,
        input.unset_due_date,
        input.due_date.as_deref(),
    )
    .await?;
    match input.state.as_deref() {
        None | Some("") => {}
        Some("closed") if current.issue.state == IssueState::Open => {
            current = pulls::close_pull_request(ctx, &actor, reference.clone()).await?;
        }
        Some("open") if current.issue.state == IssueState::Closed => {
            current = pulls::reopen_pull_request(ctx, &actor, reference.clone()).await?;
        }
        Some("open" | "closed") => {}
        Some(_) => return Err(ApiError::invalid("state", "invalid")),
    }
    let current = pulls::get_pull_request(ctx, &actor, reference)
        .await
        .unwrap_or(current);
    Ok(created(&pull_json(&api, &actor, &found, &current).await?))
}

// ---------------------------------------------------------------------------------------------------
// Commits and files
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/pulls/{index}/commits`: `verification` and `files` are ignored.
async fn commits(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| {
            let reference = reference.clone();
            let api = &api;
            let actor = &actor;
            async move {
                pulls::list_pull_commits(
                    &api.ctx,
                    actor,
                    ListPullCommits {
                        pull: reference,
                        with_total: false,
                        page,
                    },
                )
                .await
                .map(|list| list.commits)
            }
        })
        .await?;
    cx.respond(listed.map(|c| commit_json(&urls, &found.full_name, &c)))
}

fn file_status(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => "added",
        FileStatus::Deleted => "removed",
        FileStatus::Modified => "modified",
        FileStatus::TypeChanged => "changed",
        FileStatus::Renamed => "renamed",
        FileStatus::Copied => "copied",
    }
}

fn changed_file(urls: &Urls, repo: &Repository, head: &str, file: &DiffFile) -> Value {
    let additions = file.insertions.unwrap_or(0);
    let deletions = file.deletions.unwrap_or(0);
    let path = &repo.full_name;
    json!({
        "filename": file.path,
        "previous_filename": file.old_path.clone().unwrap_or_default(),
        "status": file_status(file.status),
        "additions": additions,
        "deletions": deletions,
        "changes": additions + deletions,
        "html_url": urls.html(&format!("/{path}/src/commit/{head}/{}", file.path)),
        "contents_url": urls.api(&format!("/repos/{path}/contents/{}?ref={head}", file.path)),
        "raw_url": urls.html(&format!("/{path}/raw/commit/{head}/{}", file.path)),
    })
}

/// `GET /repos/{owner}/{repo}/pulls/{index}/files`: the files of the diff against the merge base, paged by
/// files; `skip-to` and `whitespace` are ignored.
async fn files(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let (found, pull) = load(&api, &actor, owner.clone(), repo.clone(), &index).await?;
    let reference = target(owner, repo, &index)?;
    let urls = Urls::new(&api);
    let limit = cx.limit;
    let listed = cx
        .collect(|page: PageRequest| {
            let reference = reference.clone();
            let api = &api;
            let actor = &actor;
            async move {
                let mut view = cove_core::code::DiffView::default();
                view.totals = false;
                view.files = Some(limit);
                view.cursor = page.cursor;
                let result = pulls::get_pull_diff(
                    &api.ctx,
                    actor,
                    PullDiffRequest {
                        pull: reference,
                        scope: DiffScope::Whole,
                        view,
                    },
                )
                .await?;
                Ok::<_, Error>(result.diff.files)
            }
        })
        .await?;
    cx.respond(listed.map(|f| changed_file(&urls, &found, &pull.head_commit, &f)))
}

// ---------------------------------------------------------------------------------------------------
// Merge
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/pulls/{index}/merge`: `204` when merged, else `404`.
async fn is_merged(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    let (_, pull) = load(&api, &actor, owner, repo, &index).await?;
    if pull.pull_state == PullState::Merged {
        Ok(no_content())
    } else {
        Err(ApiError::not_found())
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MergePullRequestOption {
    #[serde(rename = "Do")]
    do_: String,
    #[serde(rename = "MergeTitleField")]
    title: Option<String>,
    #[serde(rename = "MergeMessageField")]
    message: Option<String>,
    delete_branch_after_merge: Option<bool>,
    force_merge: Option<bool>,
    head_commit_id: Option<String>,
    merge_when_checks_succeed: Option<bool>,
}

fn merge_style(text: &str) -> ApiResult<MergeStyle> {
    match text {
        "merge" => Ok(MergeStyle::Merge),
        "squash" => Ok(MergeStyle::Squash),
        "rebase" | "rebase-merge" => Ok(MergeStyle::Rebase),
        "fast-forward-only" => Ok(MergeStyle::FastForwardOnly),
        _ => Err(ApiError::invalid("Do", "invalid")),
    }
}

/// `POST /repos/{owner}/{repo}/pulls/{index}/merge`: `200` without a body. A merge that is not allowed
/// (state, protection rule, style) answers `405` as Gitea does; conflicts and a changed head answer `409`.
/// `rebase-merge` is a plain rebase; `merge_when_checks_succeed` and `manually-merged` are not supported.
async fn merge(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: MergePullRequestOption = json_body(&body)?;
    if input.merge_when_checks_succeed == Some(true) {
        return Err(ApiError::invalid("merge_when_checks_succeed", "unsupported"));
    }
    let style = merge_style(&input.do_)?;
    let outcome = pulls::merge_pull_request(
        &api.ctx,
        &actor,
        MergePullRequest {
            pull: target(owner, repo, &index)?,
            style: Some(style),
            title: input.title.filter(|t| !t.is_empty()),
            message: input.message.filter(|m| !m.is_empty()),
            delete_branch: input.delete_branch_after_merge.unwrap_or(false),
            expected_head: input.head_commit_id.filter(|h| !h.is_empty()),
            expected_base: None,
            override_protection: input.force_merge.unwrap_or(false),
        },
    )
    .await
    .map_err(merge_error)?;
    match outcome {
        MergeOutcome::Merged(_) => Ok(StatusCode::OK.into_response()),
        _ => Err(ApiError::new(StatusCode::CONFLICT, "merge conflicts")),
    }
}

/// Gitea answers `405` for a pull request that cannot be merged now, `409` for a conflict or a changed head.
fn merge_error(error: Error) -> ApiError {
    if let Error::Conflict { code } = &error {
        let not_allowed = [
            "not_open",
            "draft",
            "style_not_allowed",
            "head_deleted",
            "base_missing",
            "head_in_base",
            "merge_restricted",
            "approvals_required",
            "changes_requested",
            "status_missing",
            "status_failed",
            "status_pending",
            "not_up_to_date",
            "override_not_allowed",
        ];
        if not_allowed.contains(code) {
            return ApiError::new(StatusCode::METHOD_NOT_ALLOWED, *code);
        }
    }
    error.into()
}

/// `POST /repos/{owner}/{repo}/pulls/{index}/update`: merges the base into the head branch (`style=merge`,
/// the default) or rebases it (`style=rebase`).
async fn update_branch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    params: Params,
) -> ApiResult {
    let method = match params.get("style") {
        None | Some("merge") => UpdateMethod::Merge,
        Some("rebase") => UpdateMethod::Rebase,
        Some(_) => return Err(ApiError::invalid("style", "invalid")),
    };
    pulls::update_branch(
        &api.ctx,
        &actor,
        UpdateBranch {
            pull: target(owner, repo, &index)?,
            method,
            expected_head: None,
        },
    )
    .await?;
    Ok(json_status(StatusCode::OK, &Value::Null))
}

// ---------------------------------------------------------------------------------------------------
// Review requests
// ---------------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct PullReviewRequestOptions {
    reviewers: Vec<String>,
    team_reviewers: Vec<String>,
}

fn request_change(reference: IssueRef, input: PullReviewRequestOptions) -> ReviewRequestChange {
    ReviewRequestChange {
        pull: reference,
        users: input.reviewers.into_iter().map(UserRef::Name).collect(),
        teams: input.team_reviewers,
    }
}

/// `POST /repos/{owner}/{repo}/pulls/{index}/requested_reviewers`: `201` with the pending reviews of the
/// requested reviewers.
async fn request_reviewers(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: PullReviewRequestOptions = json_body(&body)?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let views = pulls::request_reviews(&api.ctx, &actor, request_change(reference.clone(), input)).await?;
    let urls = Urls::new(&api);
    let out: Vec<Value> = views
        .iter()
        .filter_map(|view| {
            let user = view.user.as_ref()?;
            Some(json!({
                "id": 0,
                "user": issue_user(&urls, user),
                "team": null,
                "state": "REQUEST_REVIEW",
                "body": "",
                "commit_id": "",
                "stale": false,
                "official": false,
                "dismissed": false,
                "comments_count": 0,
                "submitted_at": null,
                "updated_at": time(view.requested_at),
                "html_url": urls.html(&format!("/{}/pulls/{}", found.full_name, reference.number)),
                "pull_request_url": urls.html(&format!("/{}/pulls/{}", found.full_name, reference.number)),
            }))
        })
        .collect();
    Ok(created(&out))
}

/// `DELETE /repos/{owner}/{repo}/pulls/{index}/requested_reviewers`.
async fn remove_requested_reviewers(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: PullReviewRequestOptions = json_body(&body)?;
    pulls::remove_review_requests(
        &api.ctx,
        &actor,
        request_change(target(owner, repo, &index)?, input),
    )
    .await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Reviews
// ---------------------------------------------------------------------------------------------------

fn review_state(state: ReviewState) -> &'static str {
    match state {
        ReviewState::Pending => "PENDING",
        ReviewState::Approved => "APPROVED",
        ReviewState::ChangesRequested => "REQUEST_CHANGES",
        ReviewState::Commented => "COMMENT",
    }
}

fn review_json(urls: &Urls, repo: &Repository, number: i64, review: &Review) -> Value {
    let page = format!("/{}/pulls/{number}", repo.full_name);
    json!({
        "id": review.id.get(),
        "user": review.reviewer.as_ref().map(|u| issue_user(urls, u)),
        "team": null,
        "state": review_state(review.state),
        "body": review.body,
        "commit_id": review.commit_id,
        "stale": false,
        "official": review.state != ReviewState::Pending && review.dismissal.is_none(),
        "dismissed": review.dismissal.is_some(),
        "comments_count": review.comment_count,
        "submitted_at": time_opt(review.submitted_at),
        "updated_at": time(review.submitted_at.unwrap_or(review.created_at)),
        "html_url": urls.html(&format!("{page}#pullrequestreview-{}", review.id.get())),
        "pull_request_url": urls.html(&page),
    })
}

/// `GET /repos/{owner}/{repo}/pulls/{index}/reviews`.
async fn list_reviews(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| pulls::list_reviews(&api.ctx, &actor, reference.clone(), page))
        .await?;
    cx.respond(listed.map(|r| review_json(&urls, &found, reference.number, &r)))
}

async fn find_review(api: &Api, actor: &Actor, reference: &IssueRef, id: &str) -> ApiResult<Review> {
    let id = ReviewId::new(
        id.parse::<i64>()
            .map_err(|_| ApiError::bad_request("id: not a number"))?,
    );
    let mut cursor = None;
    for _ in 0..50 {
        let page = pulls::list_reviews(
            &api.ctx,
            actor,
            reference.clone(),
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        if let Some(found) = page.items.into_iter().find(|r| r.id == id) {
            return Ok(found);
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Err(ApiError::not_found())
}

/// `GET /repos/{owner}/{repo}/pulls/{index}/reviews/{id}`.
async fn get_review(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let review = find_review(&api, &actor, &reference, &id).await?;
    Ok(json(&review_json(
        &Urls::new(&api),
        &found,
        reference.number,
        &review,
    )))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReviewCommentOption {
    path: String,
    body: String,
    old_position: i64,
    new_position: i64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreatePullReviewOptions {
    event: String,
    body: String,
    commit_id: Option<String>,
    comments: Vec<ReviewCommentOption>,
}

fn verdict_of(event: &str) -> ApiResult<Option<ReviewVerdict>> {
    match event.to_ascii_uppercase().as_str() {
        "APPROVED" | "APPROVE" => Ok(Some(ReviewVerdict::Approve)),
        "REQUEST_CHANGES" => Ok(Some(ReviewVerdict::RequestChanges)),
        "COMMENT" => Ok(Some(ReviewVerdict::Comment)),
        "" | "PENDING" => Ok(None),
        _ => Err(ApiError::invalid("event", "invalid")),
    }
}

/// `POST /repos/{owner}/{repo}/pulls/{index}/reviews`: starts a review with its line comments and, unless the
/// event is `PENDING` or absent, submits it. A comment names the line by `new_position` (the new side) or
/// `old_position` (the old side).
async fn create_review(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreatePullReviewOptions = json_body(&body)?;
    let verdict = verdict_of(&input.event)?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let review = pulls::start_review(
        &api.ctx,
        &actor,
        ReviewTarget {
            pull: reference.clone(),
        },
    )
    .await?;
    let result = async {
        for comment in &input.comments {
            let (side, line) = if comment.new_position > 0 {
                (pulls::DiffSide::New, comment.new_position)
            } else {
                (pulls::DiffSide::Old, comment.old_position)
            };
            pulls::create_review_comment(
                &api.ctx,
                &actor,
                pulls::CreateReviewComment {
                    pull: reference.clone(),
                    review: Some(review.id),
                    path: comment.path.clone(),
                    side,
                    line: u32::try_from(line).map_err(|_| Error::invalid("comments", "invalid"))?,
                    start_line: None,
                    commit: input.commit_id.clone().filter(|c| !c.is_empty()),
                    body: comment.body.clone(),
                },
            )
            .await?;
        }
        match verdict {
            Some(verdict) => {
                pulls::submit_review(
                    &api.ctx,
                    &actor,
                    SubmitReview {
                        pull: reference.clone(),
                        review: Some(review.id),
                        verdict,
                        body: input.body.clone(),
                    },
                )
                .await
            }
            None => Ok(review.clone()),
        }
    }
    .await;
    match result {
        Ok(done) => Ok(json(&review_json(
            &Urls::new(&api),
            &found,
            reference.number,
            &done,
        ))),
        Err(error) => {
            // A review that could not be built is not left pending.
            let _ = pulls::discard_review(
                &api.ctx,
                &actor,
                ReviewTarget {
                    pull: reference.clone(),
                },
            )
            .await;
            Err(error.into())
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SubmitPullReviewOptions {
    event: String,
    body: String,
}

/// `POST /repos/{owner}/{repo}/pulls/{index}/reviews/{id}`: submits the pending review.
async fn submit_review(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: SubmitPullReviewOptions = json_body(&body)?;
    let verdict = verdict_of(&input.event)?.ok_or_else(|| ApiError::invalid("event", "required"))?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let review = find_review(&api, &actor, &reference, &id).await?;
    let done = pulls::submit_review(
        &api.ctx,
        &actor,
        SubmitReview {
            pull: reference.clone(),
            review: Some(review.id),
            verdict,
            body: input.body,
        },
    )
    .await?;
    Ok(json(&review_json(
        &Urls::new(&api),
        &found,
        reference.number,
        &done,
    )))
}

/// `DELETE /repos/{owner}/{repo}/pulls/{index}/reviews/{id}`: discards the actor's pending review.
async fn delete_review(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
) -> ApiResult {
    let reference = target(owner, repo, &index)?;
    let review = find_review(&api, &actor, &reference, &id).await?;
    if review.state != ReviewState::Pending {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only a pending review can be deleted",
        ));
    }
    pulls::discard_review(&api.ctx, &actor, ReviewTarget { pull: reference }).await?;
    Ok(no_content())
}

/// `GET /repos/{owner}/{repo}/pulls/{index}/reviews/{id}/comments`.
async fn review_comments(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let review = find_review(&api, &actor, &reference, &id).await?;
    let urls = Urls::new(&api);
    let mut out = Vec::new();
    let mut cursor = None;
    for _ in 0..20 {
        let page = pulls::list_review_threads(
            &api.ctx,
            &actor,
            ListReviewThreads {
                pull: reference.clone(),
                filter: ThreadFilter::All,
                path: None,
            },
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        for thread in &page.items {
            for comment in thread.comments.iter().filter(|c| c.review == Some(review.id)) {
                let diff_hunk = thread.code.lines.join("\n");
                let url = urls.html(&format!(
                    "/{}/pulls/{}#discussion_r{}",
                    found.full_name,
                    reference.number,
                    comment.id.get()
                ));
                out.push(json!({
                    "id": comment.id.get(),
                    "body": comment.body,
                    "path": thread.path,
                    "position": thread.line,
                    "original_position": thread.original.line,
                    "commit_id": comment.commit_id,
                    "original_commit_id": thread.original.commit,
                    "diff_hunk": diff_hunk,
                    "user": comment.author.as_ref().map(|u| issue_user(&urls, u)),
                    "pull_request_review_id": review.id.get(),
                    "pull_request_url": urls.html(&format!("/{}/pulls/{}", found.full_name, reference.number)),
                    "html_url": url,
                    "resolver": thread.resolved.as_ref().and_then(|r| r.by.as_ref()).map(|u| issue_user(&urls, u)),
                    "created_at": time(comment.created_at),
                    "updated_at": time(comment.edited_at.unwrap_or(comment.created_at)),
                }));
            }
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(json(&out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DismissPullReviewOptions {
    message: String,
}

/// `POST /repos/{owner}/{repo}/pulls/{index}/reviews/{id}/dismissals`.
async fn dismiss_review(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: DismissPullReviewOptions = json_body(&body)?;
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let review = find_review(&api, &actor, &reference, &id).await?;
    let done = pulls::dismiss_review(
        &api.ctx,
        &actor,
        DismissReview {
            pull: reference.clone(),
            review: review.id,
            message: input.message,
        },
    )
    .await?;
    Ok(json(&review_json(
        &Urls::new(&api),
        &found,
        reference.number,
        &done,
    )))
}

/// `POST /repos/{owner}/{repo}/pulls/{index}/reviews/{id}/undismissals`: the review counts again.
async fn undismiss_review(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): Path<(String, String, String, String)>,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = target(owner, repo, &index)?;
    let review = find_review(&api, &actor, &reference, &id).await?;
    let done = pulls::undismiss_review(
        &api.ctx,
        &actor,
        pulls::UndismissReview {
            pull: reference.clone(),
            review: review.id,
        },
    )
    .await?;
    Ok(json(&review_json(
        &Urls::new(&api),
        &found,
        reference.number,
        &done,
    )))
}

/// `DELETE /repos/{owner}/{repo}/pulls/{index}/merge`: cancels the scheduled auto merge; `404` when none
/// is scheduled.
async fn cancel_auto_merge(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    let reference = target(owner, repo, &index)?;
    if pulls::cancel_auto_merge(&api.ctx, &actor, reference).await? {
        Ok(no_content())
    } else {
        Err(ApiError::not_found())
    }
}

/// `GET /repos/{owner}/{repo}/commits/{sha}/pull`: the pull request whose merge made the commit.
async fn commit_pull(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, sha)): Path<(String, String, String)>,
) -> ApiResult {
    let found = repository_of(&api, &actor, owner.clone(), repo.clone()).await?;
    let reference = cove_core::code::merged_pull_of_commit(&api.ctx, &actor, repo_ref(owner, repo), &sha)
        .await
        .map_err(|error| match error {
            Error::Invalid { .. } => ApiError::not_found(),
            other => other.into(),
        })?;
    let pull = pulls::get_pull_request(&api.ctx, &actor, reference).await?;
    Ok(json(&pull_json(&api, &actor, &found, &pull).await?))
}
