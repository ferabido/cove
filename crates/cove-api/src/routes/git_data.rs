//! Git data of a repository: branches, tags, commits, references and trees.

use axum::extract::{Path, State};
use cove_core::code::{
    self, Branch, Commit, GetCommit, ListBranches, ListCommits, ListDirectory, ListTags, Tag,
};
use cove_core::code_write::{self, CreateBranch, CreateTag, DeleteBranch, DeleteTag};
use cove_core::repos::{self, RepoAccess, RepoRef};
use cove_core::{Actor, Error, PageRequest};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, commit_time};
use crate::paging::PageCx;
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/branches", list_branches);
    routes.post("/repos/{owner}/{repo}/branches", create_branch);
    routes.get("/repos/{owner}/{repo}/branches/{branch}", get_branch);
    routes.delete("/repos/{owner}/{repo}/branches/{branch}", delete_branch);
    routes.get("/repos/{owner}/{repo}/tags", list_tags);
    routes.post("/repos/{owner}/{repo}/tags", create_tag);
    routes.get("/repos/{owner}/{repo}/tags/{tag}", get_tag);
    routes.delete("/repos/{owner}/{repo}/tags/{tag}", delete_tag);
    routes.get("/repos/{owner}/{repo}/commits", list_commits);
    routes.get("/repos/{owner}/{repo}/git/commits/{sha}", get_git_commit);
    routes.alias("get", "/repos/{owner}/{repo}/git/commits/{sha}.{diffType}");
    routes.get("/repos/{owner}/{repo}/git/refs", list_all_refs);
    routes.get("/repos/{owner}/{repo}/git/refs/{ref}", list_refs);
    routes.get("/repos/{owner}/{repo}/git/trees/{sha}", get_tree);
}

/// Gitea's `CommitMeta`.
pub(crate) fn commit_meta(urls: &Urls, path: &str, sha: &str) -> Value {
    json!({"url": urls.api(&format!("/repos/{path}/git/commits/{sha}")), "sha": sha})
}

fn commit_user(person: &code::Person) -> Value {
    json!({
        "name": person.name,
        "email": person.email,
        "date": commit_time(person.time, person.offset_minutes),
    })
}

/// Gitea's `RepoCommit` (the git part of a commit).
pub(crate) fn repo_commit(urls: &Urls, path: &str, commit: &Commit) -> Value {
    json!({
        "url": urls.api(&format!("/repos/{path}/git/commits/{}", commit.id)),
        "author": commit_user(&commit.author),
        "committer": commit_user(&commit.committer),
        "message": commit.message.clone().unwrap_or_else(|| commit.summary.clone()),
        "verification": verification(commit),
        "tree": {
            "url": urls.api(&format!("/repos/{path}/git/trees/{}", commit.tree)),
            "sha": commit.tree,
        },
    })
}

/// Gitea's `PayloadCommitVerification`; `reason` is cove's code (`valid`, `unsigned`, `unknown_key`, ...).
/// Only `get_commit` verifies; lists leave `verified` false with the reason `not_checked`.
fn verification(commit: &Commit) -> Value {
    match &commit.signature {
        Some(s) => json!({
            "verified": s.state.as_str() == "verified",
            "reason": s.reason,
            "signature": null,
            "signer": s.signer.as_ref().map(|u| json!({"name": u.login, "email": ""})),
            "payload": "",
        }),
        None => {
            json!({"verified": false, "reason": "not_checked", "signature": null, "signer": null, "payload": ""})
        }
    }
}

/// Gitea's `Commit`. `author` and `committer` (the accounts) are `null`: commits are matched to accounts by
/// e-mail address only in the web UI.
pub(crate) fn commit_json(urls: &Urls, path: &str, commit: &Commit) -> Value {
    json!({
        "url": urls.api(&format!("/repos/{path}/git/commits/{}", commit.id)),
        "sha": commit.id,
        "created": commit_time(commit.committer.time, commit.committer.offset_minutes),
        "html_url": urls.html(&format!("/{path}/commit/{}", commit.id)),
        "commit": repo_commit(urls, path, commit),
        "author": null,
        "committer": null,
        "parents": commit.parents.iter().map(|p| commit_meta(urls, path, p)).collect::<Vec<_>>(),
    })
}

fn payload_user(name: &str) -> Value {
    json!({"name": name, "email": "", "username": ""})
}

/// What Gitea's `Branch` shows of a branch.
struct BranchView {
    name: String,
    commit: String,
    commit_time: Option<i64>,
    summary: String,
    author: String,
}

impl From<&Branch> for BranchView {
    fn from(branch: &Branch) -> Self {
        Self {
            name: branch.name.clone(),
            commit: branch.commit.clone(),
            commit_time: branch.commit_time,
            summary: branch.summary.clone(),
            author: branch.author.clone(),
        }
    }
}

/// Gitea's `Branch`.
fn branch_json(urls: &Urls, path: &str, branch: &BranchView, push: bool) -> Value {
    json!({
        "name": branch.name,
        "commit": {
            "id": branch.commit,
            "message": branch.summary,
            "url": urls.html(&format!("/{path}/commit/{}", branch.commit)),
            "author": payload_user(&branch.author),
            "committer": payload_user(&branch.author),
            "timestamp": commit_time(branch.commit_time, 0),
        },
        "protected": false,
        "required_approvals": 0,
        "enable_status_check": false,
        "status_check_contexts": [],
        "user_can_push": push,
        "user_can_merge": push,
        "effective_branch_protection_name": "",
    })
}

/// Gitea's `Tag`.
fn tag_json(urls: &Urls, path: &str, tag: &Tag) -> Value {
    json!({
        "name": tag.name,
        "message": tag.annotation.as_ref().map(|a| a.message.clone()).unwrap_or_default(),
        "id": tag.tag_object.clone().unwrap_or_else(|| tag.commit.clone()),
        "commit": commit_meta(urls, path, &tag.commit),
        "zipball_url": urls.html(&format!("/{path}/archive/{}.zip", tag.name)),
        "tarball_url": urls.html(&format!("/{path}/archive/{}.tar.gz", tag.name)),
    })
}

fn full_name(owner: &str, repo: &str) -> String {
    format!("{owner}/{repo}")
}

async fn can_push(api: &Api, actor: &Actor, repo: &RepoRef) -> bool {
    repos::get_repository(&api.ctx, actor, repo.clone())
        .await
        .is_ok_and(|found| found.permission >= RepoAccess::Write)
}

/// `GET /repos/{owner}/{repo}/branches`.
async fn list_branches(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let urls = Urls::new(&api);
    let path = full_name(&owner, &repo);
    let listed = cx
        .collect(|page| {
            let input = ListBranches {
                repo: target.clone(),
                query: None,
                divergence: false,
                page,
            };
            code::list_branches(&api.ctx, &actor, input)
        })
        .await?;
    let push = can_push(&api, &actor, &target).await;
    cx.respond(listed.map(|b| branch_json(&urls, &path, &BranchView::from(&b), push)))
}

/// The branch `name`: its tip commit.
async fn branch_of(api: &Api, actor: &Actor, target: &RepoRef, name: &str) -> Result<BranchView, ApiError> {
    let details = code::get_commit(
        &api.ctx,
        actor,
        GetCommit {
            repo: target.clone(),
            rev: Some(format!("refs/heads/{name}")),
            containing: false,
        },
    )
    .await
    .map_err(|error| match error {
        // A branch that is not there is a missing thing, not an invalid input.
        Error::Invalid { .. } => ApiError::not_found(),
        other => other.into(),
    })?;
    let commit = details.commit;
    Ok(BranchView {
        name: name.to_owned(),
        commit: commit.id.clone(),
        commit_time: commit.committer.time,
        summary: commit.summary.clone(),
        author: commit.author.name.clone(),
    })
}

/// `GET /repos/{owner}/{repo}/branches/{branch}`.
async fn get_branch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, branch)): Path<(String, String, String)>,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let found = branch_of(&api, &actor, &target, &branch).await?;
    let push = can_push(&api, &actor, &target).await;
    Ok(json(&branch_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        &found,
        push,
    )))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateBranchRepoOption {
    new_branch_name: String,
    old_branch_name: String,
    old_ref_name: String,
}

/// `POST /repos/{owner}/{repo}/branches`.
async fn create_branch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreateBranchRepoOption = json_body(&body)?;
    let target = repo_ref(owner.clone(), repo.clone());
    let start = [input.old_ref_name, input.old_branch_name]
        .into_iter()
        .find(|name| !name.is_empty());
    let made = code_write::create_branch(
        &api.ctx,
        &actor,
        CreateBranch {
            repo: target.clone(),
            name: input.new_branch_name,
            start,
        },
    )
    .await?;
    let found = branch_of(&api, &actor, &target, &made.name).await?;
    let push = can_push(&api, &actor, &target).await;
    Ok(created(&branch_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        &found,
        push,
    )))
}

/// `DELETE /repos/{owner}/{repo}/branches/{branch}`.
async fn delete_branch(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, branch)): Path<(String, String, String)>,
) -> ApiResult {
    code_write::delete_branch(
        &api.ctx,
        &actor,
        DeleteBranch {
            repo: repo_ref(owner, repo),
            name: branch,
            expected_tip: None,
        },
    )
    .await?;
    Ok(no_content())
}

/// `GET /repos/{owner}/{repo}/tags`.
async fn list_tags(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let urls = Urls::new(&api);
    let path = full_name(&owner, &repo);
    let listed = cx
        .collect(|page| {
            let input = ListTags {
                repo: target.clone(),
                query: None,
                divergence: false,
                page,
            };
            code::list_tags(&api.ctx, &actor, input)
        })
        .await?;
    cx.respond(listed.map(|t| tag_json(&urls, &path, &t)))
}

/// The tag `name`: the tags that contain the name are listed until the exact one is found (a bounded walk).
async fn find_tag(api: &Api, actor: &Actor, target: &RepoRef, name: &str) -> Result<Tag, ApiError> {
    let mut cursor = None;
    for _ in 0..10 {
        let page = code::list_tags(
            &api.ctx,
            actor,
            ListTags {
                repo: target.clone(),
                query: Some(name.to_owned()),
                divergence: false,
                page: PageRequest {
                    cursor: cursor.take(),
                    limit: Some(PageRequest::MAX_LIMIT),
                },
            },
        )
        .await?;
        if let Some(found) = page.items.into_iter().find(|tag| tag.name == name) {
            return Ok(found);
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Err(ApiError::not_found())
}

/// `GET /repos/{owner}/{repo}/tags/{tag}`.
async fn get_tag(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, tag)): Path<(String, String, String)>,
) -> ApiResult {
    let found = find_tag(&api, &actor, &repo_ref(owner.clone(), repo.clone()), &tag).await?;
    Ok(json(&tag_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        &found,
    )))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateTagOption {
    tag_name: String,
    message: String,
    target: String,
}

/// `POST /repos/{owner}/{repo}/tags`.
async fn create_tag(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreateTagOption = json_body(&body)?;
    let target = repo_ref(owner.clone(), repo.clone());
    let made = code_write::create_tag(
        &api.ctx,
        &actor,
        CreateTag {
            repo: target.clone(),
            name: input.tag_name,
            target: Some(input.target).filter(|t| !t.is_empty()),
            message: Some(input.message).filter(|m| !m.is_empty()),
        },
    )
    .await?;
    let found = find_tag(&api, &actor, &target, &made.name).await?;
    Ok(created(&tag_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        &found,
    )))
}

/// `DELETE /repos/{owner}/{repo}/tags/{tag}`.
async fn delete_tag(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, tag)): Path<(String, String, String)>,
) -> ApiResult {
    code_write::delete_tag(
        &api.ctx,
        &actor,
        DeleteTag {
            repo: repo_ref(owner, repo),
            name: tag,
            expected: None,
        },
    )
    .await?;
    Ok(no_content())
}

/// `GET /repos/{owner}/{repo}/commits`: `sha` (a branch, tag or commit), `path` and `not` (a commit whose
/// history is left out) select; `stat`, `verification` and `files` are not supported and ignored.
async fn list_commits(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let urls = Urls::new(&api);
    let path = full_name(&owner, &repo);
    let rev = params.get("sha").map(str::to_owned);
    let file = params.get("path").map(str::to_owned);
    let exclude: Vec<String> = params.get("not").map(|n| vec![n.to_owned()]).unwrap_or_default();
    let listed = cx
        .collect(|page| {
            let mut input = ListCommits::new(target.clone(), rev.clone());
            input.path = file.clone();
            input.exclude = exclude.clone();
            input.page = page;
            let ctx = &api.ctx;
            let actor = &actor;
            async move {
                code::list_commits(ctx, actor, input)
                    .await
                    .map(|list| list.commits)
            }
        })
        .await;
    let listed = match listed {
        Ok(listed) => listed,
        // A repository without commits has no history (Gitea: 409).
        Err(Error::Invalid { .. })
            if repos::get_repository(&api.ctx, &actor, target.clone())
                .await
                .is_ok_and(|found| found.empty) =>
        {
            return Err(ApiError::new(
                http::StatusCode::CONFLICT,
                "Git Repository is empty.",
            ));
        }
        Err(other) => return Err(other.into()),
    };
    cx.respond(listed.map(|c| commit_json(&urls, &path, &c)))
}

/// `GET /repos/{owner}/{repo}/git/commits/{sha}`.
async fn get_git_commit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, sha)): Path<(String, String, String)>,
) -> ApiResult {
    if let Some(name) = sha.strip_suffix(".diff").or_else(|| sha.strip_suffix(".patch")) {
        return commit_diff_text(&api, &actor, owner, repo, name.to_owned()).await;
    }
    let details = code::get_commit(
        &api.ctx,
        &actor,
        GetCommit {
            repo: repo_ref(owner.clone(), repo.clone()),
            rev: Some(sha),
            containing: false,
        },
    )
    .await
    .map_err(|error| match error {
        Error::Invalid { .. } => ApiError::not_found(),
        other => other.into(),
    })?;
    Ok(json(&commit_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        &details.commit,
    )))
}

/// `GET /repos/{owner}/{repo}/git/commits/{sha}.diff|.patch`: what the commit changed against its first
/// parent, as unified diff text (`.patch` has the same text; git's mail headers are not written).
async fn commit_diff_text(api: &Api, actor: &Actor, owner: String, repo: String, rev: String) -> ApiResult {
    /// Pages of 300 files read at most.
    const PAGES: usize = 20;
    let target = repo_ref(owner, repo);
    let mut text = String::new();
    let mut cursor = None;
    for _ in 0..PAGES {
        let view = code::DiffView {
            detail: code::DiffDetail::Hunks,
            totals: false,
            files: Some(300),
            cursor: cursor.take(),
            ..code::DiffView::default()
        };
        let diff = code::get_diff(
            &api.ctx,
            actor,
            code::GetDiff {
                repo: target.clone(),
                rev: Some(rev.clone()),
                parent: None,
                view,
            },
        )
        .await
        .map_err(|error| match error {
            Error::Invalid { .. } => ApiError::not_found(),
            other => other.into(),
        })?;
        for file in &diff.files.items {
            file.write_patch(&mut text);
        }
        match diff.files.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let mut response = axum::response::IntoResponse::into_response((http::StatusCode::OK, text));
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok(response)
}

/// The references (branches, then tags) of a repository as Gitea's `Reference`s, at most
/// [`MAX_REFS`] of them.
const MAX_REFS: usize = 1000;

async fn all_refs(
    api: &Api,
    actor: &Actor,
    target: &RepoRef,
    urls: &Urls,
    path: &str,
) -> Result<Vec<Value>, Error> {
    let mut refs = Vec::new();
    let mut cursor = None;
    while refs.len() < MAX_REFS {
        let page = code::list_branches(
            &api.ctx,
            actor,
            ListBranches {
                repo: target.clone(),
                query: None,
                divergence: false,
                page: PageRequest {
                    cursor: cursor.take(),
                    limit: Some(PageRequest::MAX_LIMIT),
                },
            },
        )
        .await?;
        for branch in page.items {
            refs.push(reference(
                urls,
                path,
                &format!("refs/heads/{}", branch.name),
                "commit",
                &branch.commit,
            ));
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let mut cursor = None;
    while refs.len() < MAX_REFS {
        let page = code::list_tags(
            &api.ctx,
            actor,
            ListTags {
                repo: target.clone(),
                query: None,
                divergence: false,
                page: PageRequest {
                    cursor: cursor.take(),
                    limit: Some(PageRequest::MAX_LIMIT),
                },
            },
        )
        .await?;
        for tag in page.items {
            let reference_name = format!("refs/tags/{}", tag.name);
            match &tag.tag_object {
                Some(object) => refs.push(reference(urls, path, &reference_name, "tag", object)),
                None => refs.push(reference(urls, path, &reference_name, "commit", &tag.commit)),
            }
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(refs)
}

fn reference(urls: &Urls, path: &str, name: &str, kind: &str, sha: &str) -> Value {
    let object_url = match kind {
        "tag" => urls.api(&format!("/repos/{path}/git/tags/{sha}")),
        _ => urls.api(&format!("/repos/{path}/git/commits/{sha}")),
    };
    json!({
        "ref": name,
        "url": urls.api(&format!("/repos/{path}/git/{name}")),
        "object": {"type": kind, "sha": sha, "url": object_url},
    })
}

/// `GET /repos/{owner}/{repo}/git/refs`.
async fn list_all_refs(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let refs = all_refs(
        &api,
        &actor,
        &repo_ref(owner.clone(), repo.clone()),
        &Urls::new(&api),
        &full_name(&owner, &repo),
    )
    .await?;
    Ok(json(&refs))
}

/// `GET /repos/{owner}/{repo}/git/refs/{ref}`: the references whose name starts with `refs/{ref}`.
async fn list_refs(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, reference_name)): Path<(String, String, String)>,
) -> ApiResult {
    let prefix = format!("refs/{}", reference_name.trim_start_matches('/'));
    let refs = all_refs(
        &api,
        &actor,
        &repo_ref(owner.clone(), repo.clone()),
        &Urls::new(&api),
        &full_name(&owner, &repo),
    )
    .await?;
    let matching: Vec<Value> = refs
        .into_iter()
        .filter(|r| r["ref"].as_str().is_some_and(|name| name.starts_with(&prefix)))
        .collect();
    if matching.is_empty() {
        return Err(ApiError::not_found());
    }
    Ok(json(&matching))
}

fn entry_mode(kind: code::EntryKind) -> (&'static str, &'static str) {
    match kind {
        code::EntryKind::File => ("100644", "blob"),
        code::EntryKind::Executable => ("100755", "blob"),
        code::EntryKind::Directory => ("040000", "tree"),
        code::EntryKind::Symlink => ("120000", "blob"),
        code::EntryKind::Submodule => ("160000", "commit"),
    }
}

/// `GET /repos/{owner}/{repo}/git/trees/{sha}`: the tree of a commit, a branch or a tag (a bare tree id is
/// not accepted: the services read trees through revisions). `recursive` lists the whole tree up to
/// Gitea's page size of 1000 entries and sets `truncated` beyond; the pages of a larger tree are not
/// supported (`page` other than 1 is empty).
async fn get_tree(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, sha)): Path<(String, String, String)>,
    params: Params,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let urls = Urls::new(&api);
    let path = full_name(&owner, &repo);
    let recursive = params.flag("recursive")?.unwrap_or(false);
    let limit = super::misc::GIT_TREES_PER_PAGE as usize;
    let mut entries: Vec<Value> = Vec::new();
    let mut truncated = false;
    let mut root_tree = String::new();
    let mut pending = vec![String::new()];
    while let Some(dir) = pending.pop() {
        let mut cursor = None;
        loop {
            let listed = code::list_directory(
                &api.ctx,
                &actor,
                ListDirectory {
                    repo: target.clone(),
                    rev: Some(sha.clone()),
                    path: dir.clone(),
                    last_commits: false,
                    page: PageRequest {
                        cursor: cursor.take(),
                        limit: Some(PageRequest::MAX_LIMIT),
                    },
                },
            )
            .await
            .map_err(|error| match error {
                Error::Invalid { .. } => ApiError::not_found(),
                other => other.into(),
            })?;
            if dir.is_empty() && root_tree.is_empty() {
                root_tree = listed.tree.clone();
            }
            for entry in listed.entries.items {
                if entries.len() >= limit {
                    truncated = true;
                    break;
                }
                let (mode, kind) = entry_mode(entry.kind);
                let url = match kind {
                    "tree" => urls.api(&format!("/repos/{path}/git/trees/{}", entry.id)),
                    "blob" => urls.api(&format!("/repos/{path}/git/blobs/{}", entry.id)),
                    _ => String::new(),
                };
                if recursive && kind == "tree" {
                    pending.push(entry.path.clone());
                }
                let mut item = json!({
                    "path": entry.path,
                    "mode": mode,
                    "type": kind,
                    "sha": entry.id,
                    "url": url,
                });
                if let Some(size) = entry.size {
                    item["size"] = json!(size);
                }
                entries.push(item);
            }
            if truncated {
                break;
            }
            match listed.entries.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        if truncated {
            break;
        }
    }
    let page = params.number("page")?.unwrap_or(1);
    if page > 1 {
        entries.clear();
    }
    let total = entries.len();
    Ok(json(&json!({
        "sha": root_tree,
        "url": urls.api(&format!("/repos/{path}/git/trees/{root_tree}")),
        "tree": entries,
        "truncated": truncated,
        "page": page,
        "total_count": total,
    })))
}
