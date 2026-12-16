//! `/user/applications/oauth2`: the OAuth2 applications of the signed-in user (what a CI server or another
//! client is registered as). The services own the rules (names, redirect addresses, who may do what).

use axum::extract::{Path, State};
use cove_core::ApplicationId;
use cove_core::oauth::{self, ApplicationInfo, ApplicationQuery, CreateApplication, UpdateApplication};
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
    routes.get("/user/applications/oauth2", list);
    routes.post("/user/applications/oauth2", create);
    routes.get("/user/applications/oauth2/{id}", get_one);
    routes.patch("/user/applications/oauth2/{id}", edit);
    routes.delete("/user/applications/oauth2/{id}", delete);
}

/// Gitea's `OAuth2Application`; the secret is shown once, when the application is made.
fn application(info: &ApplicationInfo, secret: Option<&str>) -> Value {
    json!({
        "id": info.id.get(),
        "name": info.name,
        "client_id": info.client_id,
        "client_secret": secret.unwrap_or(""),
        "confidential_client": info.confidential,
        "redirect_uris": info.redirect_uris,
        "skip_secondary_authorization": false,
        "created": time(info.created_at),
    })
}

fn id_of(text: &str) -> Result<ApplicationId, ApiError> {
    text.parse::<i64>()
        .map(ApplicationId::new)
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

/// `GET /user/applications/oauth2`.
async fn list(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    signed_in(&actor)?;
    let listed = cx
        .collect(|page| oauth::list_applications(&api.ctx, &actor, ApplicationQuery::default(), page))
        .await?;
    cx.respond(listed.map(|info| application(&info, None)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateOptions {
    name: String,
    redirect_uris: Vec<String>,
    confidential_client: Option<bool>,
}

/// `POST /user/applications/oauth2`: public unless `confidential_client` is true, as in Gitea (only a
/// confidential application has a secret).
async fn create(State(api): State<Api>, Caller(actor): Caller, body: axum::body::Bytes) -> ApiResult {
    signed_in(&actor)?;
    let input: CreateOptions = json_body(&body)?;
    let made = oauth::create_application(
        &api.ctx,
        &actor,
        CreateApplication {
            owner: None,
            name: input.name,
            redirect_uris: input.redirect_uris,
            confidential: input.confidential_client.unwrap_or(false),
        },
    )
    .await?;
    Ok(created(&application(
        &made.application,
        made.secret.as_ref().map(|secret| secret.expose()),
    )))
}

/// `GET /user/applications/oauth2/{id}`.
async fn get_one(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    signed_in(&actor)?;
    let info = oauth::get_application(&api.ctx, &actor, id_of(&id)?).await?;
    Ok(json(&application(&info, None)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditOptions {
    name: Option<String>,
    redirect_uris: Option<Vec<String>>,
}

/// `PATCH /user/applications/oauth2/{id}`.
async fn edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult {
    signed_in(&actor)?;
    let input: EditOptions = json_body(&body)?;
    let info = oauth::update_application(
        &api.ctx,
        &actor,
        UpdateApplication {
            application: id_of(&id)?,
            name: input.name,
            redirect_uris: input.redirect_uris,
        },
    )
    .await?;
    Ok(json(&application(&info, None)))
}

/// `DELETE /user/applications/oauth2/{id}`.
async fn delete(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    signed_in(&actor)?;
    oauth::delete_application(&api.ctx, &actor, id_of(&id)?).await?;
    Ok(no_content())
}
