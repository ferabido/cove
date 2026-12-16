//! Access tokens: `/users/{username}/tokens` and `/users/{username}/tokens/{token}`.
//!
//! The user is named in the path, as in Gitea; the service lets the user themself (and administrators)
//! act. A token cannot give more scopes than it has itself, and the value is shown once, in `sha1`.

use axum::extract::{Path, State};
use cove_core::tokens::{self, CreateToken, TokenInfo, TokenQuery};
use cove_core::users::UserRef;
use cove_core::{PageRequest, Scopes, TokenId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{time, time_opt};
use crate::paging::PageCx;
use crate::params::json_body;
use crate::registry::Routes;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/users/{username}/tokens", list);
    routes.post("/users/{username}/tokens", create);
    routes.delete("/users/{username}/tokens/{token}", delete);
}

/// Gitea's `AccessToken`. `sha1` is the token's value, set only when it is created; `token_last_eight` is
/// then the end of the value (the list has only the start of it, which the services keep, so it is empty).
fn access_token(info: &TokenInfo, secret: Option<&str>) -> Value {
    json!({
        "id": info.id.get(),
        "name": info.name,
        "sha1": secret.unwrap_or(""),
        "token_last_eight": secret.map_or("", |s| &s[s.len().saturating_sub(8)..]),
        "scopes": info.scopes.to_vec().iter().map(ToString::to_string).collect::<Vec<_>>(),
        "created_at": time(info.created_at),
        "last_used_at": time_opt(info.last_used_at),
    })
}

/// `GET /users/{username}/tokens`.
async fn list(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let query = TokenQuery {
        user: Some(UserRef::Name(username)),
    };
    let listed = cx
        .collect(|page| tokens::list_tokens(&api.ctx, &actor, query.clone(), page))
        .await?;
    cx.respond(listed.map(|info| access_token(&info, None)))
}

#[derive(Deserialize)]
struct CreateAccessTokenOption {
    #[serde(default)]
    name: String,
    #[serde(default)]
    scopes: Vec<String>,
}

/// `POST /users/{username}/tokens`.
async fn create(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreateAccessTokenOption = json_body(&body)?;
    let scopes =
        Scopes::parse(&input.scopes.join(",")).map_err(|_| ApiError::invalid("scopes", "invalid"))?;
    let made = tokens::create_token(
        &api.ctx,
        &actor,
        CreateToken {
            user: Some(UserRef::Name(username)),
            name: input.name,
            scopes,
            ..CreateToken::default()
        },
    )
    .await?;
    Ok(created(&access_token(&made.token, Some(made.secret.expose()))))
}

/// `DELETE /users/{username}/tokens/{token}`: the token by id or by name.
async fn delete(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((username, token)): Path<(String, String)>,
) -> ApiResult {
    let id = match token.parse::<i64>() {
        Ok(id) => TokenId::new(id),
        Err(_) => {
            let query = TokenQuery {
                user: Some(UserRef::Name(username)),
            };
            let all = tokens::list_tokens(
                &api.ctx,
                &actor,
                query,
                PageRequest::first().with_limit(PageRequest::MAX_LIMIT),
            )
            .await?;
            all.items
                .iter()
                .find(|info| info.name.eq_ignore_ascii_case(&token))
                .map(|info| info.id)
                .ok_or_else(ApiError::not_found)?
        }
    };
    tokens::revoke_token(&api.ctx, &actor, id).await?;
    Ok(no_content())
}
