//! The remaining admin, organization and user operations of E09.16: cron, e-mail lists, user management,
//! badges, the template catalogs, markup rendering, NodeInfo, blocks, organization labels, avatars, the
//! settings of the signed-in user and a few lists of theirs.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use base64ct::{Base64, Encoding};
use cove_core::LabelId;
use cove_core::issues::{self, CreateOrgLabel, LabelRef, UpdateOrgLabel};
use cove_core::notifications::{self, WatchLevel};
use cove_core::orgs::{self, CreateOrganization, OrgRef, OrganizationQuery};
use cove_core::repos::{self, RepoRef};
use cove_core::teams::{self, TeamRef};
use cove_core::users::{
    self, BlockOwner, CreateUser, Password, SetPassword, Theme, UpdatePreferences, UpdateProfile, UpdateUser,
    UserQuery, UserRef,
};
use cove_core::{Actor, Error, UserId, activity, catalog, mail, markup, ssh_keys, system};
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, time};
use crate::paging::{Listed, PageCx};
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::issues::issue_json;
use crate::routes::keys::{key_id, public_key};
use crate::routes::orgs::{organization, parse_visibility, team_json, team_ref};
use crate::routes::social::{feed_filter, feed_json};
use crate::routes::users::{signed_in, user_json};

pub(crate) fn register(routes: &mut Routes) {
    // Administration.
    routes.get("/admin/cron", cron_list);
    routes.post("/admin/cron/{task}", cron_run);
    routes.get("/admin/emails", emails);
    routes.get("/admin/emails/search", emails);
    routes.get("/admin/orgs", admin_orgs);
    routes.get(
        "/admin/runners/registration-token",
        crate::routes::actions::registration_token,
    );
    routes.get("/admin/users", admin_users);
    routes.post("/admin/users", admin_create_user);
    routes.patch("/admin/users/{username}", admin_edit_user);
    routes.delete("/admin/users/{username}", admin_delete_user);
    routes.get("/admin/users/{username}/badges", badges_list);
    routes.post("/admin/users/{username}/badges", badges_add);
    routes.delete("/admin/users/{username}/badges", badges_remove);
    routes.post("/admin/users/{username}/keys", admin_add_key);
    routes.delete("/admin/users/{username}/keys/{id}", admin_delete_key);
    routes.post("/admin/users/{username}/orgs", admin_create_org);
    routes.post("/admin/users/{username}/rename", admin_rename);
    routes.post("/admin/users/{username}/repos", admin_create_repo);
    // Catalogs, markup, NodeInfo.
    routes.get("/gitignore/templates", gitignore_names);
    routes.get("/gitignore/templates/{name}", gitignore_one);
    routes.get("/label/templates", label_names);
    routes.get("/label/templates/{name}", label_one);
    routes.get("/licenses", license_list);
    routes.get("/licenses/{name}", license_one);
    routes.post("/markdown", render_markdown);
    routes.post("/markdown/raw", render_raw);
    routes.post("/markup", render_markup);
    routes.get("/nodeinfo", nodeinfo);
    // Organizations.
    routes.post("/org/{org}/repos", crate::routes::repos::create_in_org);
    routes.post("/orgs/{org}/avatar", org_avatar_set);
    routes.delete("/orgs/{org}/avatar", org_avatar_delete);
    routes.get("/orgs/{org}/blocks", org_blocks);
    routes.get("/orgs/{org}/blocks/{username}", org_block_get);
    routes.put("/orgs/{org}/blocks/{username}", org_block_put);
    routes.delete("/orgs/{org}/blocks/{username}", org_block_delete);
    routes.get("/orgs/{org}/labels", org_labels);
    routes.post("/orgs/{org}/labels", org_label_create);
    routes.get("/orgs/{org}/labels/{id}", org_label_get);
    routes.patch("/orgs/{org}/labels/{id}", org_label_edit);
    routes.delete("/orgs/{org}/labels/{id}", org_label_delete);
    routes.get("/orgs/{org}/teams/search", teams_search);
    routes.get("/teams/{id}/activities/feeds", team_feed);
    // The signed-in user.
    routes.post("/user/avatar", avatar_set);
    routes.delete("/user/avatar", avatar_delete);
    routes.get("/user/blocks", user_blocks);
    routes.get("/user/blocks/{username}", user_block_get);
    routes.put("/user/blocks/{username}", user_block_put);
    routes.delete("/user/blocks/{username}", user_block_delete);
    routes.get("/user/settings", settings_get);
    routes.patch("/user/settings", settings_edit);
    routes.get("/user/teams", my_teams);
    routes.get("/user/times", my_times);
    routes.get("/users/{username}/orgs", orgs_of);
    routes.get("/users/{username}/subscriptions", subscriptions_of);
}

fn html(text: String) -> Response {
    let mut response = (StatusCode::OK, text).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html;charset=utf-8"),
    );
    response
}

// ---------------------------------------------------------------------------------------------------
// Cron
// ---------------------------------------------------------------------------------------------------

/// `GET /admin/cron`. The schedule is not stored as an expression and the executions are not counted.
async fn cron_list(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    let tasks = system::list_scheduled_tasks(&api.ctx, &actor).await?;
    let total = tasks.len() as u64;
    let start = ((cx.page.saturating_sub(1)) as usize).saturating_mul(cx.limit as usize);
    let items: Vec<Value> = tasks
        .iter()
        .skip(start)
        .take(cx.limit as usize)
        .map(|task| {
            json!({
                "name": task.name,
                "schedule": "",
                "next": time(task.next_run_at),
                "prev": task.last_run_at.map_or_else(|| "0001-01-01T00:00:00Z".to_owned(), time),
                "exec_times": 0,
            })
        })
        .collect();
    cx.respond(Listed {
        has_more: (start + items.len()) < total as usize,
        items,
        total: Some(total),
    })
}

/// `POST /admin/cron/{task}`: queues the task now.
async fn cron_run(State(api): State<Api>, Caller(actor): Caller, Path(task): Path<String>) -> ApiResult {
    system::run_scheduled_task(&api.ctx, &actor, &task).await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// E-mail addresses, organizations and users
// ---------------------------------------------------------------------------------------------------

/// `GET /admin/emails` and `GET /admin/emails/search` (`q`).
async fn emails(State(api): State<Api>, Caller(actor): Caller, cx: PageCx, params: Params) -> ApiResult {
    let query = params.get("q").map(str::to_owned);
    let listed = cx
        .collect(|page| mail::accounts::list_all_email_addresses(&api.ctx, &actor, query.as_deref(), page))
        .await?;
    cx.respond(listed.map(|e| {
        json!({
            "email": e.email,
            "primary": e.primary,
            "user_id": e.user.get(),
            "username": e.user_name,
            "verified": e.verified,
        })
    }))
}

/// `GET /admin/orgs`.
async fn admin_orgs(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    users::require_admin(&actor)?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| orgs::list_organizations(&api.ctx, &actor, OrganizationQuery::default(), page))
        .await?;
    cx.respond(listed.map(|org| organization(&urls, &org)))
}

/// `GET /admin/users`: `login_name` and `source_id` select nothing (every account is local).
async fn admin_users(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    users::require_admin(&actor)?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| users::list_users(&api.ctx, &actor, UserQuery::default(), page))
        .await?;
    cx.respond(listed.map(|summary| {
        let mut user = GUser::basic(&urls, summary.id, &summary.name);
        user.full_name = summary.display_name.clone();
        if let Some(private) = &summary.private {
            user.email = private.email.clone();
            user.is_admin = private.is_admin;
        }
        user
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateUserOption {
    username: String,
    email: String,
    full_name: String,
    password: String,
}

/// `POST /admin/users`. `login_name`, `source_id`, `must_change_password`, `restricted`, `send_notify` and
/// `visibility` are ignored.
async fn admin_create_user(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    signed_in(&actor)?;
    let input: CreateUserOption = json_body(&body)?;
    let made = users::create_user(
        &api.ctx,
        &actor,
        CreateUser {
            name: input.username,
            email: input.email,
            display_name: Some(input.full_name).filter(|t| !t.is_empty()),
            is_admin: false,
            password: Some(input.password).filter(|p| !p.is_empty()).map(Password::new),
        },
    )
    .await?;
    Ok(created(&user_json(&api, &actor, UserRef::Id(made.id)).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditUserOption {
    email: Option<String>,
    full_name: Option<String>,
    password: Option<String>,
    active: Option<bool>,
    admin: Option<bool>,
    website: Option<String>,
    description: Option<String>,
}

/// `PATCH /admin/users/{username}`: `login_name`, `source_id` and the other fields of Gitea's option are
/// ignored. The changes are applied one after the other, not in one transaction.
async fn admin_edit_user(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditUserOption = json_body(&body)?;
    let user = UserRef::Name(username);
    // Fail with 403 or 404 before anything is changed.
    let account = users::get_user(&api.ctx, &actor, user.clone()).await?;
    if account.private.is_none() {
        return Err(Error::Forbidden.into());
    }
    let user = UserRef::Id(account.id);
    if input.email.is_some() || input.full_name.is_some() || input.admin.is_some() {
        let mut change = UpdateUser::of(user.clone());
        change.email = input.email;
        change.display_name = input.full_name;
        change.is_admin = input.admin;
        users::update_user(&api.ctx, &actor, change).await?;
    }
    if input.website.is_some() || input.description.is_some() {
        users::update_profile(
            &api.ctx,
            &actor,
            UpdateProfile {
                user: user.clone(),
                biography: input.description,
                website: input.website,
            },
        )
        .await?;
    }
    if let Some(password) = input.password.filter(|p| !p.is_empty()) {
        users::set_password(
            &api.ctx,
            &actor,
            SetPassword {
                user: user.clone(),
                current: None,
                new: Password::new(password),
            },
        )
        .await?;
    }
    match input.active {
        Some(true) => {
            users::enable_user(&api.ctx, &actor, user.clone()).await?;
        }
        Some(false) => {
            users::disable_user(&api.ctx, &actor, user.clone()).await?;
        }
        None => {}
    }
    Ok(json(&user_json(&api, &actor, user).await?))
}

/// `DELETE /admin/users/{username}`: 422 for a user who owns repositories (or is the last owner or
/// administrator) unless `purge` is set.
async fn admin_delete_user(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    params: Params,
) -> ApiResult {
    let purge = params.flag("purge")?.unwrap_or(false);
    match users::delete_user(&api.ctx, &actor, UserRef::Name(username), purge).await {
        Ok(()) => Ok(no_content()),
        Err(Error::Conflict { code }) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the user cannot be deleted: {code}"),
        )),
        Err(other) => Err(other.into()),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BadgeOption {
    badge_slugs: Vec<String>,
}

/// `GET /admin/users/{username}/badges`.
async fn badges_list(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
) -> ApiResult {
    users::require_admin(&actor)?;
    let all = users::list_badges(&api.ctx, &actor, UserRef::Name(username)).await?;
    let out: Vec<Value> = all
        .iter()
        .map(|b| json!({"id": b.id, "slug": b.slug, "description": b.description, "image_url": b.image_url}))
        .collect();
    Ok(json(&out))
}

/// `POST /admin/users/{username}/badges`.
async fn badges_add(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: BadgeOption = json_body(&body)?;
    users::add_badges(&api.ctx, &actor, UserRef::Name(username), &input.badge_slugs).await?;
    Ok(no_content())
}

/// `DELETE /admin/users/{username}/badges`.
async fn badges_remove(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: BadgeOption = json_body(&body)?;
    users::remove_badges(&api.ctx, &actor, UserRef::Name(username), &input.badge_slugs).await?;
    Ok(no_content())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct KeyOption {
    title: String,
    key: String,
}

/// `POST /admin/users/{username}/keys`.
async fn admin_add_key(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: KeyOption = json_body(&body)?;
    let account = users::get_user(&api.ctx, &actor, UserRef::Name(username.clone())).await?;
    let key = ssh_keys::add_key(
        &api.ctx,
        &actor,
        ssh_keys::AddSshKey {
            user: Some(UserRef::Name(username)),
            title: Some(input.title).filter(|t| !t.trim().is_empty()),
            key: input.key,
        },
    )
    .await?;
    let owner = GUser::basic(&Urls::new(&api), account.id, &account.name);
    Ok(created(&public_key(&Urls::new(&api), &key, &owner)))
}

/// `DELETE /admin/users/{username}/keys/{id}`.
async fn admin_delete_key(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((username, id)): Path<(String, String)>,
) -> ApiResult {
    users::get_user(&api.ctx, &actor, UserRef::Name(username)).await?;
    ssh_keys::delete_key(&api.ctx, &actor, key_id(&id)?).await?;
    Ok(no_content())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OrgOption {
    username: String,
    full_name: String,
    description: String,
    website: String,
    visibility: Option<String>,
}

/// `POST /admin/users/{username}/orgs`.
async fn admin_create_org(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: OrgOption = json_body(&body)?;
    let visibility = match input.visibility.as_deref() {
        None | Some("") => cove_core::orgs::OrgVisibility::Public,
        Some(text) => parse_visibility(text)?,
    };
    let made = orgs::create_organization(
        &api.ctx,
        &actor,
        CreateOrganization {
            owner: Some(UserRef::Name(username)),
            name: input.username,
            display_name: Some(input.full_name).filter(|t| !t.is_empty()),
            description: Some(input.description).filter(|t| !t.is_empty()),
            website: Some(input.website).filter(|t| !t.is_empty()),
            visibility,
        },
    )
    .await?;
    Ok(created(&organization(&Urls::new(&api), &made)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenameOption {
    new_username: String,
}

/// `POST /admin/users/{username}/rename`.
async fn admin_rename(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: RenameOption = json_body(&body)?;
    users::rename_user(&api.ctx, &actor, UserRef::Name(username), &input.new_username).await?;
    Ok(no_content())
}

/// `POST /admin/users/{username}/repos`.
async fn admin_create_repo(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    signed_in(&actor)?;
    // The service refuses an owner other than oneself unless the actor administers the instance.
    crate::routes::repos::create(&api, &actor, Some(UserRef::Name(username)), &body).await
}

// ---------------------------------------------------------------------------------------------------
// Catalogs, markup and NodeInfo
// ---------------------------------------------------------------------------------------------------

/// `GET /gitignore/templates`.
async fn gitignore_names() -> ApiResult {
    Ok(json(&catalog::gitignore_template_names()))
}

/// `GET /gitignore/templates/{name}`.
async fn gitignore_one(Path(name): Path<String>) -> ApiResult {
    let (found, source) = catalog::gitignore_template(&name).ok_or_else(ApiError::not_found)?;
    Ok(json(&json!({"name": found, "source": source})))
}

/// `GET /label/templates`.
async fn label_names() -> ApiResult {
    Ok(json(&catalog::label_template_names()))
}

/// `GET /label/templates/{name}`.
async fn label_one(Path(name): Path<String>) -> ApiResult {
    let set = catalog::label_template(&name).ok_or_else(ApiError::not_found)?;
    let out: Vec<Value> = set
        .iter()
        .map(|l| {
            json!({"name": l.name, "color": l.color, "description": l.description, "exclusive": l.exclusive})
        })
        .collect();
    Ok(json(&out))
}

fn license_url(key: &str) -> String {
    format!("https://spdx.org/licenses/{key}.html")
}

/// `GET /licenses`.
async fn license_list() -> ApiResult {
    let out: Vec<Value> = catalog::license_templates()
        .iter()
        .map(|l| json!({"key": l.key, "name": l.name, "url": license_url(l.key)}))
        .collect();
    Ok(json(&out))
}

/// `GET /licenses/{name}`: `implementation` (how to apply the license) is empty.
async fn license_one(Path(name): Path<String>) -> ApiResult {
    let (entry, body) = catalog::license_template(&name).ok_or_else(ApiError::not_found)?;
    Ok(json(&json!({
        "key": entry.key,
        "name": entry.name,
        "url": license_url(entry.key),
        "body": body,
        "implementation": "",
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MarkupOption {
    #[serde(rename = "Context")]
    context: String,
    #[serde(rename = "Mode")]
    mode: String,
    #[serde(rename = "Text")]
    text: String,
    #[serde(rename = "Wiki")]
    wiki: bool,
    #[serde(rename = "FilePath")]
    file_path: String,
}

async fn render(api: &Api, actor: &Actor, input: MarkupOption) -> ApiResult {
    let mode = markup::MarkupMode::parse(&input.mode).ok_or_else(|| ApiError::invalid("Mode", "invalid"))?;
    let rendered = markup::render_markup(
        &api.ctx,
        actor,
        markup::RenderMarkup {
            text: input.text,
            mode,
            context: input.context.trim_matches('/').to_owned(),
            file_path: input.file_path,
            wiki: input.wiki,
        },
    )
    .await?;
    Ok(html(rendered))
}

/// `POST /markdown`.
async fn render_markdown(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let mut input: MarkupOption = json_body(&body)?;
    input.file_path.clear();
    render(&api, &actor, input).await
}

/// `POST /markdown/raw`: the body is the text.
async fn render_raw(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let text = String::from_utf8(body.to_vec()).map_err(|_| ApiError::bad_request("the body is not text"))?;
    render(
        &api,
        &actor,
        MarkupOption {
            text,
            ..MarkupOption::default()
        },
    )
    .await
}

/// `POST /markup`.
async fn render_markup(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let input: MarkupOption = json_body(&body)?;
    render(&api, &actor, input).await
}

/// `GET /nodeinfo`.
async fn nodeinfo(State(api): State<Api>) -> ApiResult {
    let info = catalog::node_info(&api.ctx).await?;
    Ok(json(&json!({
        "version": "2.1",
        "software": {
            "name": "rgit-cove",
            "version": info.version,
            "repository": "https://github.com/FloMaetschke/rgit-cove",
            "homepage": "",
        },
        "protocols": [],
        "services": {"inbound": [], "outbound": []},
        "openRegistrations": info.open_registrations,
        "usage": {
            "users": {"total": info.users, "activeHalfyear": 0, "activeMonth": 0},
            "localPosts": info.issues,
            "localComments": 0,
        },
        "metadata": {},
    })))
}

// ---------------------------------------------------------------------------------------------------
// Blocks
// ---------------------------------------------------------------------------------------------------

async fn blocks_of(api: &Api, actor: &Actor, cx: &PageCx, owner: BlockOwner) -> ApiResult {
    let urls = Urls::new(api);
    let listed = cx
        .collect(|page| users::list_blocked_users(&api.ctx, actor, owner.clone(), page))
        .await?;
    cx.respond(listed.map(|b| GUser::named(&urls, b.id, &b.name, &b.display_name)))
}

async fn block_state(api: &Api, actor: &Actor, owner: BlockOwner, username: String) -> ApiResult {
    if users::is_blocking(&api.ctx, actor, owner, UserRef::Name(username)).await? {
        Ok(no_content())
    } else {
        Err(ApiError::not_found())
    }
}

async fn block_put(
    api: &Api,
    actor: &Actor,
    owner: BlockOwner,
    username: String,
    params: &Params,
) -> ApiResult {
    users::block_user(
        &api.ctx,
        actor,
        owner,
        UserRef::Name(username),
        params.get("note"),
    )
    .await?;
    Ok(no_content())
}

async fn block_delete(api: &Api, actor: &Actor, owner: BlockOwner, username: String) -> ApiResult {
    users::unblock_user(&api.ctx, actor, owner, UserRef::Name(username)).await?;
    Ok(no_content())
}

/// `GET /user/blocks`.
async fn user_blocks(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    signed_in(&actor)?;
    blocks_of(&api, &actor, &cx, BlockOwner::Me).await
}

/// `GET /user/blocks/{username}`.
async fn user_block_get(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
) -> ApiResult {
    signed_in(&actor)?;
    block_state(&api, &actor, BlockOwner::Me, username).await
}

/// `PUT /user/blocks/{username}`.
async fn user_block_put(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    params: Params,
) -> ApiResult {
    signed_in(&actor)?;
    block_put(&api, &actor, BlockOwner::Me, username, &params).await
}

/// `DELETE /user/blocks/{username}`.
async fn user_block_delete(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
) -> ApiResult {
    signed_in(&actor)?;
    block_delete(&api, &actor, BlockOwner::Me, username).await
}

fn org_owner(org: String) -> BlockOwner {
    BlockOwner::Organization(OrgRef::Name(org))
}

/// `GET /orgs/{org}/blocks`.
async fn org_blocks(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
) -> ApiResult {
    blocks_of(&api, &actor, &cx, org_owner(org)).await
}

/// `GET /orgs/{org}/blocks/{username}`.
async fn org_block_get(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
) -> ApiResult {
    block_state(&api, &actor, org_owner(org), username).await
}

/// `PUT /orgs/{org}/blocks/{username}`.
async fn org_block_put(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
    params: Params,
) -> ApiResult {
    block_put(&api, &actor, org_owner(org), username, &params).await
}

/// `DELETE /orgs/{org}/blocks/{username}`.
async fn org_block_delete(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
) -> ApiResult {
    block_delete(&api, &actor, org_owner(org), username).await
}

// ---------------------------------------------------------------------------------------------------
// Organization labels, teams
// ---------------------------------------------------------------------------------------------------

fn org_label_json(urls: &Urls, org: &str, label: &issues::Label) -> Value {
    json!({
        "id": label.id.get(),
        "name": label.name,
        "exclusive": label.exclusive,
        "is_archived": false,
        "color": label.color.trim_start_matches('#'),
        "description": label.description,
        "url": urls.api(&format!("/orgs/{org}/labels/{}", label.id.get())),
    })
}

fn label_ref(text: &str) -> LabelRef {
    match text.parse::<i64>() {
        Ok(id) => LabelRef::Id(LabelId::new(id)),
        Err(_) => LabelRef::Name(text.to_owned()),
    }
}

fn color_of(text: &str) -> String {
    format!("#{}", text.trim_start_matches('#'))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LabelOption {
    name: Option<String>,
    color: Option<String>,
    description: Option<String>,
    exclusive: Option<bool>,
}

/// `GET /orgs/{org}/labels`.
async fn org_labels(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| issues::list_org_labels(&api.ctx, &actor, OrgRef::Name(org.clone()), page))
        .await?;
    cx.respond(listed.map(|l| org_label_json(&urls, &org, &l)))
}

/// `POST /orgs/{org}/labels`.
async fn org_label_create(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: LabelOption = json_body(&body)?;
    let made = issues::create_org_label(
        &api.ctx,
        &actor,
        CreateOrgLabel {
            org: OrgRef::Name(org.clone()),
            name: input.name.unwrap_or_default(),
            color: color_of(&input.color.unwrap_or_default()),
            description: input.description.unwrap_or_default(),
            exclusive: input.exclusive.unwrap_or(false),
        },
    )
    .await?;
    Ok(created(&org_label_json(&Urls::new(&api), &org, &made)))
}

/// `GET /orgs/{org}/labels/{id}`.
async fn org_label_get(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, id)): Path<(String, String)>,
) -> ApiResult {
    let found = issues::get_org_label(&api.ctx, &actor, OrgRef::Name(org.clone()), label_ref(&id)).await?;
    Ok(json(&org_label_json(&Urls::new(&api), &org, &found)))
}

/// `PATCH /orgs/{org}/labels/{id}`.
async fn org_label_edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, id)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: LabelOption = json_body(&body)?;
    let changed = issues::update_org_label(
        &api.ctx,
        &actor,
        UpdateOrgLabel {
            org: OrgRef::Name(org.clone()),
            label: label_ref(&id),
            name: input.name,
            color: input.color.as_deref().map(color_of),
            description: input.description,
            exclusive: input.exclusive,
        },
    )
    .await?;
    Ok(json(&org_label_json(&Urls::new(&api), &org, &changed)))
}

/// `DELETE /orgs/{org}/labels/{id}`.
async fn org_label_delete(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, id)): Path<(String, String)>,
) -> ApiResult {
    issues::delete_org_label(&api.ctx, &actor, OrgRef::Name(org), label_ref(&id)).await?;
    Ok(no_content())
}

/// `GET /orgs/{org}/teams/search`: `q` and `include_desc` (default true).
async fn teams_search(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let query = params.get("q").unwrap_or("").to_owned();
    let include = params.flag("include_desc")?.unwrap_or(true);
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| {
            teams::search_teams(&api.ctx, &actor, OrgRef::Name(org.clone()), &query, include, page)
        })
        .await?;
    cx.respond_with(
        listed.map(|t| team_json(&urls, &t)),
        |data| json!({"ok": true, "data": data}),
    )
}

/// `GET /teams/{id}/activities/feeds`.
async fn team_feed(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(id): Path<String>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let filter = feed_filter(&params)?;
    let team: TeamRef = team_ref(&id)?;
    let listed = cx
        .collect(|page| activity::list_team_activity(&api.ctx, &actor, team.clone(), filter.clone(), page))
        .await?;
    let urls = Urls::new(&api);
    let items = feed_json(&api, &actor, &urls, &listed.items, 0).await;
    cx.respond(Listed {
        items,
        total: listed.total,
        has_more: listed.has_more,
    })
}

// ---------------------------------------------------------------------------------------------------
// Avatars
// ---------------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct AvatarOption {
    image: String,
}

fn image_of(body: &[u8]) -> ApiResult<Vec<u8>> {
    let input: AvatarOption = json_body(body)?;
    Base64::decode_vec(input.image.trim()).map_err(|_| ApiError::invalid("image", "invalid"))
}

/// `POST /user/avatar`.
async fn avatar_set(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let me = signed_in(&actor)?;
    users::set_avatar(&api.ctx, &actor, UserRef::Id(me), image_of(&body)?).await?;
    Ok(no_content())
}

/// `DELETE /user/avatar`.
async fn avatar_delete(State(api): State<Api>, Caller(actor): Caller) -> ApiResult {
    let me = signed_in(&actor)?;
    users::remove_avatar(&api.ctx, &actor, UserRef::Id(me)).await?;
    Ok(no_content())
}

/// `POST /orgs/{org}/avatar`.
async fn org_avatar_set(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    users::set_organization_avatar(&api.ctx, &actor, OrgRef::Name(org), image_of(&body)?).await?;
    Ok(no_content())
}

/// `DELETE /orgs/{org}/avatar`.
async fn org_avatar_delete(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
) -> ApiResult {
    users::remove_organization_avatar(&api.ctx, &actor, OrgRef::Name(org)).await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Settings and lists of the signed-in user
// ---------------------------------------------------------------------------------------------------

async fn settings_json(api: &Api, actor: &Actor, me: UserId) -> ApiResult {
    let user = UserRef::Id(me);
    let account = users::get_user(&api.ctx, actor, user.clone()).await?;
    let profile = users::get_profile(&api.ctx, actor, user.clone()).await?;
    let preferences = users::get_preferences(&api.ctx, actor, user.clone()).await?;
    let hidden = activity::get_activity_private(&api.ctx, actor, user).await?;
    Ok(json(&json!({
        "description": profile.biography,
        "diff_view_style": "",
        "full_name": account.display_name,
        "hide_activity": hidden,
        "hide_email": false,
        "language": preferences.language.unwrap_or_default(),
        "location": "",
        "theme": preferences.theme.as_str(),
        "website": profile.website,
    })))
}

/// `GET /user/settings`.
async fn settings_get(State(api): State<Api>, Caller(actor): Caller) -> ApiResult {
    let me = signed_in(&actor)?;
    settings_json(&api, &actor, me).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsOption {
    description: Option<String>,
    full_name: Option<String>,
    hide_activity: Option<bool>,
    language: Option<String>,
    theme: Option<String>,
    website: Option<String>,
}

/// `PATCH /user/settings`: `diff_view_style`, `hide_email` and `location` are not stored.
async fn settings_edit(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    let me = signed_in(&actor)?;
    let input: SettingsOption = json_body(&body)?;
    let user = UserRef::Id(me);
    let theme = match input.theme.as_deref() {
        None | Some("") => None,
        Some(text) => Some(Theme::parse(text).ok_or_else(|| ApiError::invalid("theme", "invalid"))?),
    };
    if let Some(name) = input.full_name {
        let mut change = UpdateUser::of(user.clone());
        change.display_name = Some(name);
        users::update_user(&api.ctx, &actor, change).await?;
    }
    if input.description.is_some() || input.website.is_some() {
        users::update_profile(
            &api.ctx,
            &actor,
            UpdateProfile {
                user: user.clone(),
                biography: input.description,
                website: input.website,
            },
        )
        .await?;
    }
    if input.language.is_some() || theme.is_some() {
        users::update_preferences(
            &api.ctx,
            &actor,
            UpdatePreferences {
                user: user.clone(),
                language: input.language,
                theme,
                german_address: None,
            },
        )
        .await?;
    }
    if let Some(hide) = input.hide_activity {
        activity::set_activity_private(&api.ctx, &actor, user, hide).await?;
    }
    settings_json(&api, &actor, me).await
}

/// `GET /user/teams`.
async fn my_teams(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    signed_in(&actor)?;
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| teams::list_my_teams(&api.ctx, &actor, page))
        .await?;
    cx.respond(listed.map(|t| team_json(&urls, &t)))
}

/// `GET /user/times`: `since` and `before` narrow the list.
async fn my_times(State(api): State<Api>, Caller(actor): Caller, cx: PageCx, params: Params) -> ApiResult {
    signed_in(&actor)?;
    let since = params.get("since").and_then(|t| t.parse().ok());
    let until = params.get("before").and_then(|t| t.parse().ok());
    let me = actor.user_id().ok_or(Error::Unauthenticated)?;
    let account = users::get_user(&api.ctx, &actor, UserRef::Id(me)).await?;
    let listed = cx
        .collect(|page| issues::list_my_time(&api.ctx, &actor, since, until, page))
        .await?;
    let mut out = Vec::new();
    for entry in &listed.items {
        let Ok(repo) = repos::get_repository(&api.ctx, &actor, RepoRef::Id(entry.repository)).await else {
            continue;
        };
        let target = issues::IssueRef::new(RepoRef::Id(repo.id), entry.number);
        let Ok(found) = issues::get_issue(&api.ctx, &actor, target).await else {
            continue;
        };
        out.push(json!({
            "id": entry.id.get(),
            "created": time(entry.created_at),
            "issue_id": entry.issue.get(),
            "issue": issue_json(&api, &actor, &repo, &found, None).await?,
            "time": entry.seconds,
            "user_id": me.get(),
            "user_name": account.name,
        }));
    }
    cx.respond(Listed {
        items: out,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /users/{username}/orgs`.
async fn orgs_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| orgs::list_organizations_of(&api.ctx, &actor, UserRef::Name(username.clone()), page))
        .await?;
    cx.respond(listed.map(|org| organization(&urls, &org)))
}

/// `GET /users/{username}/subscriptions`: the repositories a user watches.
async fn subscriptions_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| {
            notifications::list_watched_repositories_of(
                &api.ctx,
                &actor,
                UserRef::Name(username.clone()),
                Some(WatchLevel::All),
                page,
            )
        })
        .await?;
    let mut out = Vec::new();
    for item in &listed.items {
        if let Ok(found) = repos::get_repository(&api.ctx, &actor, RepoRef::Id(item.repository)).await {
            out.push(crate::model::repository(&urls, &found));
        }
    }
    cx.respond(Listed {
        items: out,
        total: listed.total,
        has_more: listed.has_more,
    })
}
