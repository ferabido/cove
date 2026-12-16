//! Collaborators and deploy keys of a repository: `/repos/{owner}/{repo}/collaborators` and
//! `/repos/{owner}/{repo}/keys`.

use axum::extract::{Path, State};
use cove_core::collaborators::{
    self, AddCollaborator, Collaborator, RemoveCollaborator, Role, SetCollaboratorRole,
};
use cove_core::repos::{self, RepoAccess};
use cove_core::ssh_keys::{self, AddDeployKey};
use cove_core::users::{self, UserRef};
use cove_core::{Actor, Error, PageRequest, SshKeyId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, repository, time};
use crate::paging::PageCx;
use crate::params::json_body;
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/collaborators", list);
    routes.get("/repos/{owner}/{repo}/collaborators/{collaborator}", check);
    routes.put("/repos/{owner}/{repo}/collaborators/{collaborator}", add);
    routes.delete("/repos/{owner}/{repo}/collaborators/{collaborator}", remove);
    routes.get(
        "/repos/{owner}/{repo}/collaborators/{collaborator}/permission",
        permission,
    );
    routes.get("/repos/{owner}/{repo}/keys", list_keys);
    routes.post("/repos/{owner}/{repo}/keys", create_key);
    routes.get("/repos/{owner}/{repo}/keys/{id}", get_key);
    routes.delete("/repos/{owner}/{repo}/keys/{id}", delete_key);
}

/// A repository role from Gitea's `permission` text.
pub(crate) fn role_of(text: &str) -> ApiResult<Role> {
    match text {
        "read" => Ok(Role::Read),
        "write" => Ok(Role::Write),
        "admin" => Ok(Role::Admin),
        _ => Err(ApiError::invalid("permission", "invalid")),
    }
}

fn collaborator_user(urls: &Urls, c: &Collaborator) -> GUser {
    GUser::named(urls, c.user.id, &c.user.name, &c.user.display_name)
}

/// `GET /repos/{owner}/{repo}/collaborators` (administrators of the repository).
async fn list(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| {
            collaborators::list_collaborators(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone()), page)
        })
        .await?;
    cx.respond(listed.map(|c| collaborator_user(&urls, &c)))
}

/// Every collaborator of the repository (a repository has few; the walk is bounded).
async fn all_collaborators(
    api: &Api,
    actor: &Actor,
    owner: &str,
    repo: &str,
) -> Result<Vec<Collaborator>, Error> {
    let mut found = Vec::new();
    let mut cursor = None;
    for _ in 0..50 {
        let page = collaborators::list_collaborators(
            &api.ctx,
            actor,
            repo_ref(owner.to_owned(), repo.to_owned()),
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        found.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(found)
}

/// `GET /repos/{owner}/{repo}/collaborators/{collaborator}`: `204` when the user is a collaborator.
async fn check(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    let all = all_collaborators(&api, &actor, &owner, &repo).await?;
    if all.iter().any(|c| c.user.name.eq_ignore_ascii_case(&name)) {
        Ok(no_content())
    } else {
        Err(ApiError::not_found())
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AddCollaboratorOption {
    permission: Option<String>,
}

/// `PUT /repos/{owner}/{repo}/collaborators/{collaborator}`: adds the user, or changes the role of one who
/// is a collaborator already. Without `permission` the role is `write`, as in Gitea.
async fn add(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let option: AddCollaboratorOption = json_body(&body)?;
    let role = role_of(option.permission.as_deref().unwrap_or("write"))?;
    let result = collaborators::add_collaborator(
        &api.ctx,
        &actor,
        AddCollaborator {
            repo: repo_ref(owner.clone(), repo.clone()),
            user: UserRef::Name(name.clone()),
            role,
        },
    )
    .await;
    match result {
        Ok(_) => {}
        Err(Error::Conflict {
            code: cove_core::codes::COLLABORATOR_EXISTS,
        }) => {
            collaborators::set_collaborator_role(
                &api.ctx,
                &actor,
                SetCollaboratorRole {
                    repo: repo_ref(owner, repo),
                    user: UserRef::Name(name),
                    role,
                },
            )
            .await?;
        }
        Err(other) => return Err(other.into()),
    }
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/collaborators/{collaborator}`.
async fn remove(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    collaborators::remove_collaborator(
        &api.ctx,
        &actor,
        RemoveCollaborator {
            repo: repo_ref(owner, repo),
            user: UserRef::Name(name),
        },
    )
    .await?;
    Ok(no_content())
}

fn access_name(access: RepoAccess) -> &'static str {
    match access {
        RepoAccess::Read => "read",
        RepoAccess::Write => "write",
        RepoAccess::Admin => "admin",
    }
}

/// `GET /repos/{owner}/{repo}/collaborators/{collaborator}/permission`: the permission of the user on the
/// repository. A user asks about themself (what the repository JSON says); an administrator of the
/// repository asks about anyone. Only the owner and the direct collaborators are known here: access through
/// an organization's teams shows as `none` for a user other than the actor.
async fn permission(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    let urls = Urls::new(&api);
    let found = repos::get_repository(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone())).await?;
    let target = users::get_user(&api.ctx, &actor, UserRef::Name(name.clone())).await?;
    let (level, role_name): (Option<RepoAccess>, &str) = if target.id == found.owner.id {
        (Some(RepoAccess::Admin), "owner")
    } else if actor.user_id() == Some(target.id) {
        let level = found.permission;
        (Some(level), access_name(level))
    } else if found.permission == RepoAccess::Admin {
        let all = all_collaborators(&api, &actor, &owner, &repo).await?;
        match all.iter().find(|c| c.user.id == target.id) {
            Some(c) => (Some(c.role.level()), access_name(c.role.level())),
            None => (None, "none"),
        }
    } else {
        (None, "none")
    };
    let permission = level.map_or("none", access_name);
    Ok(json(&json!({
        "permission": permission,
        "role_name": role_name,
        "user": GUser::named(&urls, target.id, &target.name, &target.display_name),
    })))
}

// ---------------------------------------------------------------------------------------------------
// Deploy keys
// ---------------------------------------------------------------------------------------------------

fn deploy_key(urls: &Urls, repo: &cove_core::repos::Repository, key: &ssh_keys::DeployKeyInfo) -> Value {
    json!({
        "id": key.id.get(),
        "key_id": key.id.get(),
        "key": key.public_key,
        "url": urls.api(&format!("/repos/{}/keys/{}", repo.full_name, key.id.get())),
        "title": key.title,
        "fingerprint": key.fingerprint,
        "created_at": time(key.created_at),
        "read_only": key.read_only,
        "repository": repository(urls, repo),
    })
}

fn key_id(text: &str) -> ApiResult<SshKeyId> {
    text.parse::<i64>()
        .map(SshKeyId::new)
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

/// `GET /repos/{owner}/{repo}/keys`: `fingerprint` and `key_id` filter the list.
async fn list_keys(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: crate::params::Params,
) -> ApiResult {
    let urls = Urls::new(&api);
    let found = repos::get_repository(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone())).await?;
    let mut listed = cx
        .collect(|page| {
            ssh_keys::list_deploy_keys(&api.ctx, &actor, repo_ref(owner.clone(), repo.clone()), page)
        })
        .await?;
    if let Some(fingerprint) = params.get("fingerprint") {
        listed.items.retain(|k| k.fingerprint == fingerprint);
    }
    if let Some(id) = params.number("key_id")? {
        listed.items.retain(|k| k.id.get() == id);
    }
    cx.respond(listed.map(|key| deploy_key(&urls, &found, &key)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateKeyOption {
    title: String,
    key: String,
    read_only: Option<bool>,
}

/// `POST /repos/{owner}/{repo}/keys`. Without `read_only` the key reads only (a key that pushes must say
/// `"read_only": false`).
async fn create_key(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let option: CreateKeyOption = json_body(&body)?;
    let made = ssh_keys::add_deploy_key(
        &api.ctx,
        &actor,
        AddDeployKey {
            repo: repo_ref(owner.clone(), repo.clone()),
            title: Some(option.title).filter(|t| !t.trim().is_empty()),
            key: option.key,
            write: option.read_only == Some(false),
        },
    )
    .await?;
    let found = repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(created(&deploy_key(&Urls::new(&api), &found, &made)))
}

/// `GET /repos/{owner}/{repo}/keys/{id}`.
async fn get_key(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    let key = ssh_keys::get_deploy_key(
        &api.ctx,
        &actor,
        repo_ref(owner.clone(), repo.clone()),
        key_id(&id)?,
    )
    .await?;
    let found = repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(json(&deploy_key(&Urls::new(&api), &found, &key)))
}

/// `DELETE /repos/{owner}/{repo}/keys/{id}`.
async fn delete_key(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
) -> ApiResult {
    ssh_keys::delete_deploy_key(&api.ctx, &actor, repo_ref(owner, repo), key_id(&id)?).await?;
    Ok(no_content())
}
