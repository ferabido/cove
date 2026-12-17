//! The repository half of the remaining Gitea surface (E09.16): people around a repository (assignees,
//! reviewers, subscribers, teams), comments by id, deleting an issue, tag protections, the git objects by
//! name, comparisons, the avatar, transfers, templates and the rest. Each handler translates a service of
//! `cove-core`; the rules are there.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::Response;
use base64ct::{Base64, Encoding};
use cove_core::code::{self, Compare, CompareMode, DiffView};
use cove_core::code_write::{self, ApplyPatch, PatchOutcome};
use cove_core::issues::{self, IssueRef, IssueUser, ListRepositoryTime};
use cove_core::protection::{
    self, AllowList, CreateProtectionRule, ListProtectionRules, ProtectionRule, RuleKind, UpdateProtectionRule,
};
use cove_core::repos::{self, Candidacy, OwnerKind, RepoRef, SyncFork, SyncState};
use cove_core::orgs::OrgRef;
use cove_core::teams::{self, TeamRef, TeamRepositoryInput};
use cove_core::users::UserRef;
use cove_core::{Actor, CommentId, Error, PageRequest, Timestamp};
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::git_data::commit_json;
use super::issue_extras::tracked_json;
use super::issues::{author_json, issue_ref, issue_user};
use super::orgs::team_json;
use super::{created, json, json_status, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, commit_time, repository, time};
use crate::paging::{Listed, PageCx};
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/assignees", assignees);
    routes.get("/repos/{owner}/{repo}/reviewers", reviewers);
    routes.get("/repos/{owner}/{repo}/subscribers", subscribers);
    routes.get("/repos/{owner}/{repo}/issues/{index}/subscriptions", issue_subscriptions);
    routes.post("/repos/{owner}/{repo}/avatar", set_avatar);
    routes.delete("/repos/{owner}/{repo}/avatar", delete_avatar);
    routes.patch("/repos/{owner}/{repo}/branches/{branch}", update_branch);
    routes.get("/repos/{owner}/{repo}/compare/{basehead}", compare);
    routes.post("/repos/{owner}/{repo}/diffpatch", diff_patch);
    routes.get("/repos/{owner}/{repo}/editorconfig/{filepath}", editorconfig);
    routes.get("/repos/{owner}/{repo}/git/blobs/{sha}", get_blob);
    routes.get("/repos/{owner}/{repo}/git/notes/{sha}", get_note);
    routes.get("/repos/{owner}/{repo}/git/tags/{sha}", get_annotated_tag);
    routes.get("/repos/{owner}/{repo}/issue_config/validate", validate_issue_config);
    routes.get("/repos/{owner}/{repo}/issues/comments", repository_comments);
    routes.get("/repos/{owner}/{repo}/issues/comments/{id}", get_comment);
    routes.patch("/repos/{owner}/{repo}/issues/comments/{id}", edit_comment);
    routes.delete("/repos/{owner}/{repo}/issues/comments/{id}", delete_comment);
    routes.delete("/repos/{owner}/{repo}/issues/{index}", delete_issue);
    routes.get("/repos/{owner}/{repo}/licenses", licenses);
    routes.post("/repos/{owner}/{repo}/merge-upstream", merge_upstream);
    routes.get("/repos/{owner}/{repo}/signing-key.gpg", signing_key);
    routes.get("/repos/{owner}/{repo}/tag_protections", list_tag_protections);
    routes.post("/repos/{owner}/{repo}/tag_protections", create_tag_protection);
    routes.get("/repos/{owner}/{repo}/tag_protections/{id}", get_tag_protection);
    routes.patch("/repos/{owner}/{repo}/tag_protections/{id}", edit_tag_protection);
    routes.delete("/repos/{owner}/{repo}/tag_protections/{id}", delete_tag_protection);
    routes.get("/repos/{owner}/{repo}/teams", list_teams);
    routes.get("/repos/{owner}/{repo}/teams/{team}", check_team);
    routes.put("/repos/{owner}/{repo}/teams/{team}", add_team);
    routes.delete("/repos/{owner}/{repo}/teams/{team}", remove_team);
    routes.get("/repos/{owner}/{repo}/times", repository_times);
    routes.get("/repos/{owner}/{repo}/times/{user}", user_times);
    routes.post("/repos/{owner}/{repo}/transfer", start_transfer);
    routes.post("/repos/{owner}/{repo}/transfer/accept", accept_transfer);
    routes.post("/repos/{owner}/{repo}/transfer/reject", reject_transfer);
    routes.post("/repos/{template_owner}/{template_repo}/generate", generate);
}

/// A `404` for what the caller named wrongly (a revision, a path, an id that is no object).
fn not_found_on_invalid(error: Error) -> ApiError {
    match error {
        Error::Invalid { .. } => ApiError::not_found(),
        other => other.into(),
    }
}

// ---------------------------------------------------------------------------------------------------
// People
// ---------------------------------------------------------------------------------------------------

async fn people_response(cx: PageCx, urls: &Urls, listed: Listed<IssueUser>) -> ApiResult {
    cx.respond(listed.map(|user| issue_user(urls, &user)))
}

/// `GET /repos/{owner}/{repo}/assignees`: who writes the issues and can be assigned.
async fn assignees(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    let listed = cx
        .collect(|page| repos::list_candidates(&api.ctx, &actor, target.clone(), Candidacy::Assignee, page))
        .await?;
    people_response(cx, &Urls::new(&api), listed).await
}

/// `GET /repos/{owner}/{repo}/reviewers`: who can be asked to review.
async fn reviewers(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    let listed = cx
        .collect(|page| repos::list_candidates(&api.ctx, &actor, target.clone(), Candidacy::Reviewer, page))
        .await?;
    people_response(cx, &Urls::new(&api), listed).await
}

/// `GET /repos/{owner}/{repo}/subscribers`: the users who watch the repository.
async fn subscribers(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    let listed = cx
        .collect(|page| repos::list_repository_subscribers(&api.ctx, &actor, target.clone(), page))
        .await?;
    people_response(cx, &Urls::new(&api), listed).await
}

/// `GET /repos/{owner}/{repo}/issues/{index}/subscriptions`: the users who follow the issue.
async fn issue_subscriptions(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = issue_ref(owner, repo, &index)?;
    let listed = cx
        .collect(|page| issues::list_issue_subscribers(&api.ctx, &actor, target.clone(), page))
        .await?;
    people_response(cx, &Urls::new(&api), listed).await
}

// ---------------------------------------------------------------------------------------------------
// Avatar
// ---------------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct AvatarOption {
    image: String,
}

/// `POST /repos/{owner}/{repo}/avatar`: the picture as base64.
async fn set_avatar(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: AvatarOption = json_body(&body)?;
    let bytes = Base64::decode_vec(input.image.trim())
        .map_err(|_| ApiError::bad_request("image: not valid base64"))?;
    repos::set_repository_avatar(&api.ctx, &actor, repo_ref(owner, repo), bytes).await?;
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/avatar`.
async fn delete_avatar(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    repos::remove_repository_avatar(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Branches, comparisons and patches
// ---------------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateBranchOption {
    name: String,
}

/// `PATCH /repos/{owner}/{repo}/branches/{branch}`: renames the branch.
async fn update_branch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, branch)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: UpdateBranchOption = json_body(&body)?;
    if input.name.is_empty() {
        return Err(ApiError::invalid("name", "required"));
    }
    code_write::rename_branch(
        &api.ctx,
        &actor,
        code_write::RenameBranch {
            repo: repo_ref(owner, repo),
            name: branch,
            new_name: input.name,
            expected_tip: None,
        },
    )
    .await
    .map_err(|error| match &error {
        // The branch to rename does not exist.
        Error::Invalid { fields } if fields.iter().any(|f| f.field == "name" && f.code == "unknown") => {
            ApiError::not_found()
        }
        _ => error.into(),
    })?;
    Ok(no_content())
}

/// The most commits a comparison lists (Gitea's page).
const COMPARE_COMMITS: u32 = 100;

/// `GET /repos/{owner}/{repo}/compare/{basehead}`: `base...head` (what head changed since the merge base)
/// or `base..head`; the commits of head that base lacks.
async fn compare(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, basehead)): Path<(String, String, String)>,
) -> ApiResult {
    let (base, head, mode) = if let Some((base, head)) = basehead.split_once("...") {
        (base, head, CompareMode::ThreeDot)
    } else if let Some((base, head)) = basehead.split_once("..") {
        (base, head, CompareMode::TwoDot)
    } else {
        return Err(ApiError::not_found());
    };
    if base.is_empty() || head.is_empty() {
        return Err(ApiError::not_found());
    }
    let mut view = DiffView::default();
    view.files = Some(1);
    view.totals = false;
    let found = code::compare(
        &api.ctx,
        &actor,
        Compare {
            repo: repo_ref(owner.clone(), repo.clone()),
            base: base.to_owned(),
            head: Some(head.to_owned()),
            mode,
            view,
            commits: Some(COMPARE_COMMITS),
            with_counts: true,
        },
    )
    .await
    .map_err(not_found_on_invalid)?;
    let urls = Urls::new(&api);
    let path = format!("{owner}/{repo}");
    let commits: Vec<Value> = found
        .commits
        .items
        .iter()
        .map(|commit| commit_json(&urls, &path, commit))
        .collect();
    let total = found.ahead.unwrap_or(commits.len() as u64);
    Ok(json(&json!({"total_commits": total, "commits": commits})))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DiffPatchOption {
    content: String,
    message: String,
    branch: String,
    new_branch: String,
    signoff: bool,
}

/// `POST /repos/{owner}/{repo}/diffpatch`: applies a unified diff and commits it.
async fn diff_patch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: DiffPatchOption = json_body(&body)?;
    if input.content.is_empty() {
        return Err(ApiError::invalid("content", "required"));
    }
    let target = repo_ref(owner.clone(), repo.clone());
    let repository = repos::get_repository(&api.ctx, &actor, target.clone()).await?;
    let base = if input.branch.is_empty() {
        repository.default_branch.clone()
    } else {
        input.branch.clone()
    };
    let (branch, create_branch, start) = if input.new_branch.is_empty() {
        (base, false, None)
    } else {
        (input.new_branch.clone(), true, Some(base))
    };
    let message = if input.message.trim().is_empty() {
        "Apply patch".to_owned()
    } else {
        input.message
    };
    let outcome = code_write::apply_patch(
        &api.ctx,
        &actor,
        ApplyPatch {
            repo: RepoRef::Id(repository.id),
            patch: input.content,
            branch,
            create_branch,
            start,
            expected_tip: None,
            message,
            signoff: input.signoff,
            strip: None,
            three_way: false,
            allow_partial: false,
            allow_empty: false,
        },
    )
    .await?;
    match outcome {
        PatchOutcome::Applied { commit, .. } => {
            let made = super::contents::commit_response(&api, &actor, &format!("{owner}/{repo}"), &commit).await?;
            Ok(json(&json!({"content": null, "commit": made})))
        }
        PatchOutcome::Rejected { .. } => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the patch does not apply",
        )),
        #[allow(unreachable_patterns)]
        _ => Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")),
    }
}

/// `GET /repos/{owner}/{repo}/editorconfig/{filepath}`: the EditorConfig properties of a file.
async fn editorconfig(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, filepath)): Path<(String, String, String)>,
    params: Params,
) -> ApiResult {
    let found = code::get_editorconfig(&api.ctx, &actor, repo_ref(owner, repo), params.get("ref"), &filepath)
        .await
        .map_err(not_found_on_invalid)?;
    if found.is_empty() {
        return Err(ApiError::not_found());
    }
    let map: Map<String, Value> = found.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
    Ok(json(&Value::Object(map)))
}

// ---------------------------------------------------------------------------------------------------
// Git objects
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/git/blobs/{sha}`.
async fn get_blob(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, sha)): Path<(String, String, String)>,
) -> ApiResult {
    let blob = code::get_blob(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone()), &sha)
        .await
        .map_err(not_found_on_invalid)?;
    Ok(json(&json!({
        "content": Base64::encode_string(&blob.content),
        "encoding": "base64",
        "url": Urls::new(&api).api(&format!("/repos/{owner}/{repo}/git/blobs/{}", blob.id)),
        "sha": blob.id,
        "size": blob.size,
    })))
}

/// `GET /repos/{owner}/{repo}/git/notes/{sha}`.
async fn get_note(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, sha)): Path<(String, String, String)>,
) -> ApiResult {
    let found = code::get_commit_note(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone()), &sha)
        .await
        .map_err(not_found_on_invalid)?;
    Ok(json(&json!({
        "message": found.note,
        "commit": commit_json(&Urls::new(&api), &format!("{owner}/{repo}"), &found.commit),
    })))
}

/// `GET /repos/{owner}/{repo}/git/tags/{sha}`: the tag object of an annotated tag.
async fn get_annotated_tag(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, sha)): Path<(String, String, String)>,
) -> ApiResult {
    let tag = code::get_annotated_tag(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone()), &sha)
        .await
        .map_err(not_found_on_invalid)?;
    let urls = Urls::new(&api);
    let path = format!("{owner}/{repo}");
    let object_path = match tag.target_kind.as_str() {
        "commit" => "git/commits",
        "tree" => "git/trees",
        "tag" => "git/tags",
        _ => "git/blobs",
    };
    let tagger = tag.tagger.as_ref().map_or_else(
        || json!({"name": "", "email": "", "date": ""}),
        |t| {
            json!({
                "name": t.name,
                "email": t.email,
                "date": commit_time(t.time, t.offset_minutes),
            })
        },
    );
    Ok(json(&json!({
        "tag": tag.name,
        "sha": tag.id,
        "url": urls.api(&format!("/repos/{path}/git/tags/{}", tag.id)),
        "message": tag.message,
        "tagger": tagger,
        "object": {
            "type": tag.target_kind,
            "url": urls.api(&format!("/repos/{path}/{object_path}/{}", tag.target)),
            "sha": tag.target,
        },
        "verification": {"verified": false, "reason": "not_checked", "signature": null, "signer": null, "payload": ""},
    })))
}

// ---------------------------------------------------------------------------------------------------
// Issue configuration, comments, deleting an issue
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/issue_config/validate`: whether the configuration file of the templates
/// (`config.yaml`) is valid; a repository without one is valid.
async fn validate_issue_config(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let found = issues::list_issue_templates(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let broken = found.problems.iter().find(|problem| {
        let name = problem.file.rsplit('/').next().unwrap_or(&problem.file).to_lowercase();
        name == "config.yaml" || name == "config.yml"
    });
    Ok(json(&match broken {
        Some(problem) => json!({"valid": false, "message": format!("{}: {}", problem.file, problem.code)}),
        None => json!({"valid": true, "message": ""}),
    }))
}

fn comment_json(urls: &Urls, path: &str, number: i64, comment: &issues::Comment) -> Value {
    let id = comment.id.get();
    json!({
        "id": id,
        "html_url": urls.html(&format!("/{path}/issues/{number}#issuecomment-{id}")),
        "pull_request_url": "",
        "issue_url": urls.html(&format!("/{path}/issues/{number}")),
        "user": author_json(urls, comment.author.as_ref()),
        "original_author": "",
        "original_author_id": 0,
        "body": comment.body,
        "assets": [],
        "created_at": time(comment.created_at),
        "updated_at": time(comment.updated_at),
    })
}

fn timestamp(params: &Params, name: &str) -> ApiResult<Option<Timestamp>> {
    params
        .get(name)
        .map(|text| text.parse().map_err(|_| ApiError::invalid(name, "invalid")))
        .transpose()
}

/// `GET /repos/{owner}/{repo}/issues/comments`: the comments of the repository's issues and pull requests;
/// `since` and `before` narrow them by time of the last change.
async fn repository_comments(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let since = timestamp(&params, "since")?;
    let before = timestamp(&params, "before")?;
    let target = repo_ref(owner.clone(), repo.clone());
    let listed = cx
        .collect(|page| issues::list_repository_comments(&api.ctx, &actor, target.clone(), since, before, page))
        .await?;
    let urls = Urls::new(&api);
    let path = format!("{owner}/{repo}");
    cx.respond(listed.map(|c| comment_json(&urls, &path, c.number, &c.comment)))
}

fn comment_id(text: &str) -> ApiResult<CommentId> {
    text.parse::<i64>()
        .map(CommentId::new)
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

/// `GET /repos/{owner}/{repo}/issues/comments/{id}`.
async fn get_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    let found =
        issues::get_repository_comment(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone()), comment_id(&id)?)
            .await?;
    Ok(json(&comment_json(
        &Urls::new(&api),
        &format!("{owner}/{repo}"),
        found.number,
        &found.comment,
    )))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditCommentOption {
    body: String,
}

/// `PATCH /repos/{owner}/{repo}/issues/comments/{id}`.
async fn edit_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditCommentOption = json_body(&body)?;
    let target = repo_ref(owner.clone(), repo.clone());
    let comment = comment_id(&id)?;
    let found = issues::get_repository_comment(&api.ctx, &actor, target.clone(), comment).await?;
    let reference = IssueRef::new(target, found.number);
    let changed = issues::edit_comment(
        &api.ctx,
        &actor,
        issues::EditComment {
            issue: reference,
            comment,
            body: input.body,
        },
    )
    .await?;
    Ok(json(&comment_json(
        &Urls::new(&api),
        &format!("{owner}/{repo}"),
        found.number,
        &changed,
    )))
}

/// `DELETE /repos/{owner}/{repo}/issues/comments/{id}`.
async fn delete_comment(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    let comment = comment_id(&id)?;
    let found = issues::get_repository_comment(&api.ctx, &actor, target.clone(), comment).await?;
    issues::delete_comment(&api.ctx, &actor, IssueRef::new(target, found.number), comment).await?;
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/issues/{index}`: administrators of the repository.
async fn delete_issue(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): Path<(String, String, String)>,
) -> ApiResult {
    issues::delete_issue(&api.ctx, &actor, issue_ref(owner, repo, &index)?).await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Licenses, upstream, signing key
// ---------------------------------------------------------------------------------------------------

/// `GET /repos/{owner}/{repo}/licenses`: the SPDX ids recognised in the license file.
async fn licenses(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    Ok(json(
        &code::detect_licenses(&api.ctx, &actor, repo_ref(owner, repo)).await?,
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MergeUpstreamOption {
    branch: String,
}

/// `POST /repos/{owner}/{repo}/merge-upstream`: brings a branch of a fork up to date with its parent (a
/// fast-forward; a branch with commits of its own is `409`).
async fn merge_upstream(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: MergeUpstreamOption = json_body(&body)?;
    let done = repos::sync_fork(
        &api.ctx,
        &actor,
        SyncFork {
            repo: repo_ref(owner, repo),
            branch: Some(input.branch).filter(|b| !b.is_empty()),
        },
    )
    .await
    .map_err(|error| match error {
        Error::Conflict { code } if code == "not_a_fork" => ApiError::bad_request("the repository is not a fork"),
        other => other.into(),
    })?;
    match done.state {
        SyncState::UpToDate => Ok(json(&json!({"merge_type": "none"}))),
        SyncState::FastForwarded => Ok(json(&json!({"merge_type": "fast-forward"}))),
        SyncState::Diverged => Err(ApiError::new(
            StatusCode::CONFLICT,
            "the branch has commits of its own that the parent lacks",
        )),
        #[allow(unreachable_patterns)]
        _ => Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")),
    }
}

/// `GET /repos/{owner}/{repo}/signing-key.gpg`: the public key the server signs with (an SSH key: the
/// server signs with SSH keys, so the text is the key's line, not an OpenPGP armor).
async fn signing_key(State(api): State<Api>, Caller(actor): Caller, Path((owner, repo)): Path<(String, String)>) -> ApiResult {
    repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let key = cove_core::signing::instance_signing_key(&api.ctx).await?;
    let mut response = Response::new(Body::from(format!("{}\n", key.public_key)));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok(response)
}

// ---------------------------------------------------------------------------------------------------
// Tag protections
// ---------------------------------------------------------------------------------------------------

fn tag_protection_json(rule: &ProtectionRule) -> Value {
    json!({
        "id": rule.id.get(),
        "name_pattern": rule.pattern,
        "whitelist_usernames": rule.push_allow.users.iter().map(|u| u.name.clone()).collect::<Vec<_>>(),
        "whitelist_teams": rule.push_allow.teams.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        "created_at": time(rule.created_at),
        "updated_at": time(rule.updated_at),
    })
}

async fn tag_rules(api: &Api, actor: &Actor, target: &RepoRef) -> ApiResult<Vec<ProtectionRule>> {
    let page = protection::list_protection_rules(
        &api.ctx,
        actor,
        ListProtectionRules {
            repo: target.clone(),
            kind: Some(RuleKind::Tag),
            page: PageRequest::first().with_limit(PageRequest::MAX_LIMIT),
        },
    )
    .await?;
    Ok(page.items)
}

async fn tag_rule(api: &Api, actor: &Actor, target: &RepoRef, id: &str) -> ApiResult<ProtectionRule> {
    let id: i64 = id.parse().map_err(|_| ApiError::bad_request("id: not a number"))?;
    tag_rules(api, actor, target)
        .await?
        .into_iter()
        .find(|rule| rule.id.get() == id)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TagProtectionOption {
    name_pattern: Option<String>,
    whitelist_usernames: Option<Vec<String>>,
    whitelist_teams: Option<Vec<String>>,
}

impl TagProtectionOption {
    fn allow(&self) -> Option<AllowList> {
        (self.whitelist_usernames.is_some() || self.whitelist_teams.is_some()).then(|| AllowList {
            users: self.whitelist_usernames.clone().unwrap_or_default(),
            teams: self.whitelist_teams.clone().unwrap_or_default(),
            roles: Vec::new(),
        })
    }
}

/// `GET /repos/{owner}/{repo}/tag_protections`.
async fn list_tag_protections(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let rules = tag_rules(&api, &actor, &repo_ref(owner, repo)).await?;
    Ok(json(&rules.iter().map(tag_protection_json).collect::<Vec<_>>()))
}

/// `POST /repos/{owner}/{repo}/tag_protections`.
async fn create_tag_protection(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: TagProtectionOption = json_body(&body)?;
    let pattern = input
        .name_pattern
        .clone()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| ApiError::invalid("name_pattern", "required"))?;
    let mut rule = CreateProtectionRule::new(repo_ref(owner, repo), RuleKind::Tag, pattern);
    rule.push_allow = input.allow().unwrap_or_default();
    let made = protection::create_protection_rule(&api.ctx, &actor, rule).await?;
    Ok(created(&tag_protection_json(&made)))
}

/// `GET /repos/{owner}/{repo}/tag_protections/{id}`.
async fn get_tag_protection(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    Ok(json(&tag_protection_json(
        &tag_rule(&api, &actor, &repo_ref(owner, repo), &id).await?,
    )))
}

/// `PATCH /repos/{owner}/{repo}/tag_protections/{id}`: what is absent stays.
async fn edit_tag_protection(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: TagProtectionOption = json_body(&body)?;
    let target = repo_ref(owner, repo);
    let current = tag_rule(&api, &actor, &target, &id).await?;
    let changed = protection::update_protection_rule(
        &api.ctx,
        &actor,
        UpdateProtectionRule {
            repo: Some(target),
            rule: Some(current.id),
            pattern: input.name_pattern.clone().filter(|p| !p.is_empty() && *p != current.pattern),
            push_allow: input.allow(),
            ..UpdateProtectionRule::default()
        },
    )
    .await?;
    Ok(json(&tag_protection_json(&changed)))
}

/// `DELETE /repos/{owner}/{repo}/tag_protections/{id}`.
async fn delete_tag_protection(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    let current = tag_rule(&api, &actor, &target, &id).await?;
    protection::delete_protection_rule(&api.ctx, &actor, target, current.id).await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Teams
// ---------------------------------------------------------------------------------------------------

/// `405` for a repository of a user: only organizations have teams.
async fn require_organization(api: &Api, actor: &Actor, target: &RepoRef) -> ApiResult<()> {
    let found = repos::get_repository(&api.ctx, actor, target.clone()).await?;
    if found.owner.kind == OwnerKind::Organization {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "the repository is not owned by an organization",
        ))
    }
}

/// `GET /repos/{owner}/{repo}/teams`.
async fn list_teams(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    require_organization(&api, &actor, &target).await?;
    let listed = cx
        .collect(|page| teams::list_repository_teams(&api.ctx, &actor, target.clone(), page))
        .await?;
    let urls = Urls::new(&api);
    cx.respond(listed.map(|team| team_json(&urls, &team)))
}

/// `GET /repos/{owner}/{repo}/teams/{team}`: the team when it covers the repository.
async fn check_team(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, team)): Path<(String, String, String)>,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    require_organization(&api, &actor, &target).await?;
    let found = teams::get_repository_team(&api.ctx, &actor, target, &team).await?;
    Ok(json(&team_json(&Urls::new(&api), &found)))
}

fn team_input(owner: &str, repo: String, team: String) -> TeamRepositoryInput {
    TeamRepositoryInput {
        team: TeamRef::Name {
            org: OrgRef::Name(owner.to_owned()),
            name: team,
        },
        repo: repo_ref(owner.to_owned(), repo),
    }
}

fn team_conflict(error: Error) -> ApiError {
    match error {
        Error::Conflict { code } if code == cove_core::codes::INCLUDES_ALL_REPOSITORIES => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "the team covers every repository")
        }
        Error::Invalid { .. } => ApiError::not_found(),
        other => other.into(),
    }
}

/// `PUT /repos/{owner}/{repo}/teams/{team}`: adds the team to the repository (again is fine).
async fn add_team(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, team)): Path<(String, String, String)>,
) -> ApiResult {
    require_organization(&api, &actor, &repo_ref(owner.clone(), repo.clone())).await?;
    match teams::add_team_repository(&api.ctx, &actor, team_input(&owner, repo, team)).await {
        Ok(()) => Ok(no_content()),
        Err(Error::Conflict { code }) if code == cove_core::codes::TEAM_REPOSITORY_EXISTS => Ok(no_content()),
        Err(error) => Err(team_conflict(error)),
    }
}

/// `DELETE /repos/{owner}/{repo}/teams/{team}`.
async fn remove_team(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, team)): Path<(String, String, String)>,
) -> ApiResult {
    require_organization(&api, &actor, &repo_ref(owner.clone(), repo.clone())).await?;
    match teams::remove_team_repository(&api.ctx, &actor, team_input(&owner, repo, team)).await {
        Ok(()) => Ok(no_content()),
        Err(Error::Conflict { code }) if code == cove_core::codes::NOT_TEAM_REPOSITORY => {
            Err(ApiError::not_found())
        }
        Err(error) => Err(team_conflict(error)),
    }
}

// ---------------------------------------------------------------------------------------------------
// Tracked time
// ---------------------------------------------------------------------------------------------------

fn time_error(error: Error) -> ApiError {
    match error {
        Error::Conflict { code } if code == cove_core::codes::TIME_TRACKING_DISABLED => {
            ApiError::bad_request("time tracking is disabled")
        }
        other => other.into(),
    }
}

async fn times_response(
    api: &Api,
    actor: &Actor,
    cx: PageCx,
    owner: String,
    repo: String,
    input: ListRepositoryTime,
) -> ApiResult {
    let found = repos::get_repository(&api.ctx, actor, repo_ref(owner, repo)).await?;
    let listed = cx
        .collect(|page| issues::list_repository_time(&api.ctx, actor, input.clone(), page))
        .await
        .map_err(time_error)?;
    let mut items = Vec::new();
    for entry in &listed.items {
        let reference = IssueRef::new(RepoRef::Id(found.id), entry.number);
        items.push(tracked_json(api, actor, &found, &reference, &entry.entry).await?);
    }
    cx.respond(Listed {
        items,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /repos/{owner}/{repo}/times`: administrators see everyone's time (`user` narrows), others their own.
async fn repository_times(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let input = ListRepositoryTime {
        repo: repo_ref(owner.clone(), repo.clone()),
        user: params.get("user").map(|name| UserRef::Name(name.to_owned())),
        strict: false,
        since: timestamp(&params, "since")?,
        before: timestamp(&params, "before")?,
    };
    times_response(&api, &actor, cx, owner, repo, input).await
}

/// `GET /repos/{owner}/{repo}/times/{user}`: a user's time; others' only for administrators (`403`).
async fn user_times(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, user)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let input = ListRepositoryTime {
        repo: repo_ref(owner.clone(), repo.clone()),
        user: Some(UserRef::Name(user)),
        strict: true,
        since: None,
        before: None,
    };
    times_response(&api, &actor, cx, owner, repo, input).await
}

// ---------------------------------------------------------------------------------------------------
// Transfers and templates
// ---------------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct TransferOption {
    new_owner: String,
    team_ids: Option<Vec<i64>>,
}

/// `POST /repos/{owner}/{repo}/transfer`: `202` with the repository; the new owner has to accept unless the
/// caller may create repositories for them.
async fn start_transfer(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: TransferOption = json_body(&body)?;
    let _ = input.team_ids;
    if input.new_owner.is_empty() {
        return Err(ApiError::invalid("new_owner", "required"));
    }
    let target = repo_ref(owner, repo);
    let started = repos::start_transfer(
        &api.ctx,
        &actor,
        repos::StartTransfer {
            repo: target.clone(),
            new_owner: UserRef::Name(input.new_owner),
        },
    )
    .await?;
    let found = match started {
        repos::TransferStarted::Completed { repository } => *repository,
        _ => repos::get_repository(&api.ctx, &actor, target).await?,
    };
    Ok(json_status(StatusCode::ACCEPTED, &repository(&Urls::new(&api), &found)))
}

/// `POST /repos/{owner}/{repo}/transfer/accept`.
async fn accept_transfer(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let made = repos::accept_transfer(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(json_status(StatusCode::ACCEPTED, &repository(&Urls::new(&api), &made)))
}

/// `POST /repos/{owner}/{repo}/transfer/reject`: answers the repository, which stays where it was.
async fn reject_transfer(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    repos::decline_transfer(&api.ctx, &actor, target.clone()).await?;
    let found = repos::get_repository(&api.ctx, &actor, target).await?;
    Ok(json(&repository(&Urls::new(&api), &found)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GenerateOption {
    owner: String,
    name: String,
    description: Option<String>,
    private: Option<bool>,
    git_content: bool,
    topics: bool,
}

/// `POST /repos/{template_owner}/{template_repo}/generate`: a new repository from a template. Git hooks,
/// webhooks, avatar, labels and protected branches are not copied (`git_hooks` and `webhooks` are
/// refused: the server runs no hook scripts).
async fn generate(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((template_owner, template_repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: GenerateOption = json_body(&body)?;
    let made = cove_core::templates::generate_from_template(
        &api.ctx,
        &actor,
        cove_core::templates::GenerateFromTemplate {
            template: repo_ref(template_owner, template_repo),
            owner: Some(input.owner).filter(|o| !o.is_empty()).map(UserRef::Name),
            name: input.name,
            description: input.description,
            visibility: input.private.map(|private| {
                if private {
                    repos::Visibility::Private
                } else {
                    repos::Visibility::Public
                }
            }),
            git_content: input.git_content,
            topics: input.topics,
        },
    )
    .await?;
    Ok(created(&repository(&Urls::new(&api), &made)))
}
