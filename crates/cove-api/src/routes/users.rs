//! Users: `/user`, `/users/{username}` and `/users/search`.

use axum::extract::{Path, State};
use cove_core::users::{self, UserQuery, UserRef};
use cove_core::{Actor, Error};
use serde_json::json;

use super::json;
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls};
use crate::paging::PageCx;
use crate::params::Params;
use crate::registry::Routes;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/user", current);
    routes.get("/users/search", search);
    routes.get("/users/{username}", get_user);
}

/// The id of the signed-in user.
pub(crate) fn signed_in(actor: &Actor) -> Result<cove_core::UserId, ApiError> {
    actor.user_id().ok_or_else(|| Error::Unauthenticated.into())
}

pub(crate) async fn user_json(api: &Api, actor: &Actor, user: UserRef) -> ApiResult<GUser> {
    let account = users::get_user(&api.ctx, actor, user.clone()).await?;
    // The profile (website, biography) is public; a profile that cannot be read leaves them empty.
    let profile = users::get_profile(&api.ctx, actor, UserRef::Id(account.id))
        .await
        .ok();
    Ok(GUser::of(&Urls::new(api), &account, profile.as_ref()))
}

/// `GET /user`: the authenticated user.
async fn current(State(api): State<Api>, Caller(actor): Caller) -> ApiResult {
    let id = signed_in(&actor)?;
    Ok(json(&user_json(&api, &actor, UserRef::Id(id)).await?))
}

/// `GET /users/{username}`.
async fn get_user(State(api): State<Api>, Caller(actor): Caller, Path(username): Path<String>) -> ApiResult {
    Ok(json(&user_json(&api, &actor, UserRef::Name(username)).await?))
}

/// `GET /users/search`: `q` matches the start of the name (Gitea matches anywhere in the name); `uid`
/// selects one user.
async fn search(State(api): State<Api>, Caller(actor): Caller, cx: PageCx, params: Params) -> ApiResult {
    let urls = Urls::new(&api);
    let data: Vec<GUser> = if let Some(uid) = params.number("uid")? {
        match users::get_user(&api.ctx, &actor, UserRef::Id(cove_core::UserId::new(uid))).await {
            Ok(found) => vec![GUser::of(&urls, &found, None)],
            Err(Error::NotFound) => Vec::new(),
            Err(other) => return Err(other.into()),
        }
    } else {
        let query = UserQuery {
            name_prefix: params.get("q").map(str::to_owned),
        };
        let listed = cx
            .collect(|page| users::list_users(&api.ctx, &actor, query.clone(), page))
            .await?;
        listed
            .items
            .iter()
            .map(|summary| {
                let mut user = GUser::basic(&urls, summary.id, &summary.name);
                user.full_name = summary.display_name.clone();
                if let Some(private) = &summary.private {
                    user.email = private.email.clone();
                    user.is_admin = private.is_admin;
                }
                user
            })
            .collect()
    };
    Ok(json(&json!({"ok": true, "data": data})))
}
