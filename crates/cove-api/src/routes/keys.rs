//! SSH keys: `/user/keys`, `/user/keys/{id}` and `/users/{username}/keys`.

use axum::extract::{Path, State};
use cove_core::SshKeyId;
use cove_core::ssh_keys::{self, AddSshKey, SshKeyInfo, SshKeyQuery};
use cove_core::users::UserRef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, time, time_opt};
use crate::paging::{Listed, PageCx};
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/user/keys", list_own);
    routes.post("/user/keys", create);
    routes.get("/user/keys/{id}", get_own);
    routes.delete("/user/keys/{id}", delete_own);
    routes.get("/users/{username}/keys", list_of);
}

/// Gitea's `PublicKey`.
pub(crate) fn public_key(urls: &Urls, key: &SshKeyInfo, owner: &GUser) -> Value {
    json!({
        "id": key.id.get(),
        "key": key.public_key,
        "url": urls.api(&format!("/user/keys/{}", key.id.get())),
        "title": key.title,
        "fingerprint": key.fingerprint,
        "created_at": time(key.created_at),
        "last_used_at": time_opt(key.last_used_at),
        "read_only": false,
        "key_type": "user",
        "user": owner,
    })
}

pub(crate) fn key_id(text: &str) -> Result<SshKeyId, ApiError> {
    text.parse::<i64>()
        .map(SshKeyId::new)
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

async fn owner_of(api: &Api, actor: &cove_core::Actor, who: UserRef) -> ApiResult<GUser> {
    let account = cove_core::users::get_user(&api.ctx, actor, who).await?;
    Ok(GUser::basic(&Urls::new(api), account.id, &account.name))
}

async fn list_keys(
    api: &Api,
    caller: &cove_core::Actor,
    cx: &PageCx,
    params: &Params,
    user: Option<UserRef>,
    owner: GUser,
) -> ApiResult {
    let query = SshKeyQuery { user };
    let urls = Urls::new(api);
    let listed: Listed<SshKeyInfo> = match params.get("fingerprint") {
        // The keys of one user are few (at most 100): filter them all, then there is one page.
        Some(fingerprint) => {
            let all = ssh_keys::list_keys(
                &api.ctx,
                caller,
                query,
                cove_core::PageRequest::first().with_limit(cove_core::PageRequest::MAX_LIMIT),
            )
            .await?;
            let items: Vec<SshKeyInfo> = all
                .items
                .into_iter()
                .filter(|key| key.fingerprint == fingerprint)
                .collect();
            let total = items.len() as u64;
            Listed {
                items,
                total: Some(total),
                has_more: false,
            }
        }
        None => {
            cx.collect(|page| ssh_keys::list_keys(&api.ctx, caller, query.clone(), page))
                .await?
        }
    };
    cx.respond(listed.map(|key| public_key(&urls, &key, &owner)))
}

/// `GET /user/keys`.
async fn list_own(State(api): State<Api>, Caller(actor): Caller, cx: PageCx, params: Params) -> ApiResult {
    let me = signed_in(&actor)?;
    let owner = owner_of(&api, &actor, UserRef::Id(me)).await?;
    list_keys(&api, &actor, &cx, &params, None, owner).await
}

/// `GET /users/{username}/keys`: the keys of a user (the service lets the user themself and administrators
/// see them).
async fn list_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let owner = owner_of(&api, &actor, UserRef::Name(username.clone())).await?;
    list_keys(&api, &actor, &cx, &params, Some(UserRef::Name(username)), owner).await
}

#[derive(Deserialize)]
struct CreateKeyOption {
    #[serde(default)]
    title: String,
    #[serde(default)]
    key: String,
}

/// `POST /user/keys`. `read_only` has no meaning for a user's key and is ignored.
async fn create(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let me = signed_in(&actor)?;
    let input: CreateKeyOption = json_body(&body)?;
    let key = ssh_keys::add_key(
        &api.ctx,
        &actor,
        AddSshKey {
            user: None,
            title: Some(input.title).filter(|t| !t.trim().is_empty()),
            key: input.key,
        },
    )
    .await?;
    let owner = owner_of(&api, &actor, UserRef::Id(me)).await?;
    Ok(created(&public_key(&Urls::new(&api), &key, &owner)))
}

/// `GET /user/keys/{id}`.
async fn get_own(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    let me = signed_in(&actor)?;
    let key = ssh_keys::get_key(&api.ctx, &actor, key_id(&id)?).await?;
    let owner = owner_of(&api, &actor, UserRef::Id(me)).await?;
    Ok(json(&public_key(&Urls::new(&api), &key, &owner)))
}

/// `DELETE /user/keys/{id}`.
async fn delete_own(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    signed_in(&actor)?;
    ssh_keys::delete_key(&api.ctx, &actor, key_id(&id)?).await?;
    Ok(no_content())
}
