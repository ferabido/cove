//! Signing keys (E20.4 to E20.7): Gitea's GPG key endpoints `/user/gpg_keys`, `/users/{username}/gpg_keys`,
//! and the public key of the instance (`/signing-key.gpg`). SSH signing keys are listed with `type=ssh`
//! (cove extension) and are marked from the SSH key store in the web UI and the MCP tools.

use axum::extract::{Path, State};
use cove_core::signing::{self, AddSigningKey, SigningKeyInfo};
use cove_core::users::UserRef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::time;
use crate::paging::PageCx;
use crate::params::json_body;
use crate::registry::Routes;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/user/gpg_keys", list_own);
    routes.post("/user/gpg_keys", create);
    routes.get("/user/gpg_keys/{id}", get_own);
    routes.delete("/user/gpg_keys/{id}", delete_own);
    routes.get("/users/{username}/gpg_keys", list_of);
}

/// Gitea's `GPGKey`.
fn gpg_key(key: &SigningKeyInfo) -> Value {
    json!({
        "id": key.id,
        "primary_key_id": "",
        "key_id": key.fingerprint,
        "public_key": key.public_key,
        "emails": key.addresses.iter().map(|a| json!({"email": a.email, "verified": a.verified})).collect::<Vec<_>>(),
        "subkeys": [],
        "can_sign": true,
        "can_encrypt_comms": false,
        "can_encrypt_storage": false,
        "can_certify": false,
        "created_at": time(key.created_at),
        "expires_at": null,
    })
}

fn key_id(text: &str) -> Result<i64, ApiError> {
    text.parse::<i64>()
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

async fn list(api: &Api, actor: &cove_core::Actor, cx: &PageCx, user: Option<UserRef>) -> ApiResult {
    let listed = cx
        .collect(|page| signing::list_signing_keys(&api.ctx, actor, user.clone(), page))
        .await?;
    cx.respond(listed.map(|key| gpg_key(&key)))
}

/// `GET /user/gpg_keys`.
async fn list_own(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    signed_in(&actor)?;
    list(&api, &actor, &cx, None).await
}

/// `GET /users/{username}/gpg_keys`.
async fn list_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    list(&api, &actor, &cx, Some(UserRef::Name(username))).await
}

#[derive(Deserialize)]
struct CreateOption {
    #[serde(default)]
    armored_public_key: String,
}

/// `POST /user/gpg_keys`: an armored OpenPGP public key (or an SSH public key line, cove extension).
async fn create(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    signed_in(&actor)?;
    let input: CreateOption = json_body(&body)?;
    let key = signing::add_signing_key(
        &api.ctx,
        &actor,
        AddSigningKey {
            user: None,
            title: None,
            key: Some(input.armored_public_key),
            ssh_key: None,
        },
    )
    .await?;
    Ok(created(&gpg_key(&key)))
}

/// `GET /user/gpg_keys/{id}`.
async fn get_own(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    signed_in(&actor)?;
    let key = signing::get_signing_key(&api.ctx, &actor, key_id(&id)?).await?;
    Ok(json(&gpg_key(&key)))
}

/// `DELETE /user/gpg_keys/{id}`.
async fn delete_own(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    signed_in(&actor)?;
    signing::delete_signing_key(&api.ctx, &actor, key_id(&id)?).await?;
    Ok(no_content())
}
