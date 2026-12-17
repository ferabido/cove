//! Organizations, their members and teams: `/orgs`, `/user/orgs`, `/orgs/{org}/members`,
//! `/orgs/{org}/public_members`, `/orgs/{org}/teams` and `/teams/{id}`.

use axum::extract::{Path, State};
use cove_core::orgs::{self, CreateOrganization, OrgRef, OrgVisibility, Organization, OrganizationQuery};
use cove_core::teams::{
    self, CreateTeam, OrganizationMemberInput, SetMembershipVisibility, Team, TeamMemberInput, TeamQuery,
    TeamRef, TeamRepositoryInput, TeamUnits, UnitAccess, UpdateTeam,
};
use cove_core::users::UserRef;
use cove_core::{Actor, Error, PageRequest, TeamId};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, repository};
use crate::paging::PageCx;
use crate::params::json_body;
use crate::registry::Routes;
use crate::routes::collaborators::role_of;
use crate::routes::repos::repo_ref;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/orgs", list_all);
    routes.post("/orgs", create);
    routes.get("/orgs/{org}", get_one);
    routes.patch("/orgs/{org}", edit);
    routes.delete("/orgs/{org}", delete_one);
    routes.post("/orgs/{org}/rename", rename);
    routes.get("/user/orgs", list_mine);
    routes.get("/orgs/{org}/members", members);
    routes.get("/orgs/{org}/members/{username}", is_member);
    routes.get("/users/{username}/orgs/{org}/permissions", permissions);
    routes.delete("/orgs/{org}/members/{username}", remove_member);
    routes.get("/orgs/{org}/public_members", public_members);
    routes.get("/orgs/{org}/public_members/{username}", is_public_member);
    routes.put("/orgs/{org}/public_members/{username}", publicize);
    routes.delete("/orgs/{org}/public_members/{username}", conceal);
    routes.get("/orgs/{org}/teams", list_teams);
    routes.post("/orgs/{org}/teams", create_team);
    routes.get("/teams/{id}", get_team);
    routes.patch("/teams/{id}", edit_team);
    routes.delete("/teams/{id}", delete_team);
    routes.get("/teams/{id}/members", team_members);
    routes.get("/teams/{id}/members/{username}", team_member);
    routes.put("/teams/{id}/members/{username}", add_team_member);
    routes.delete("/teams/{id}/members/{username}", remove_team_member);
    routes.get("/teams/{id}/repos", team_repos);
    routes.get("/teams/{id}/repos/{org}/{repo}", team_repo);
    routes.put("/teams/{id}/repos/{org}/{repo}", add_team_repo);
    routes.delete("/teams/{id}/repos/{org}/{repo}", remove_team_repo);
}

fn visibility_name(visibility: OrgVisibility) -> &'static str {
    match visibility {
        OrgVisibility::Public => "public",
        OrgVisibility::Limited => "limited",
        OrgVisibility::Private => "private",
    }
}

pub(crate) fn parse_visibility(text: &str) -> ApiResult<OrgVisibility> {
    match text {
        "public" => Ok(OrgVisibility::Public),
        "limited" => Ok(OrgVisibility::Limited),
        "private" => Ok(OrgVisibility::Private),
        _ => Err(ApiError::invalid("visibility", "invalid")),
    }
}

/// Gitea's `Organization`. Fields the server has no data for (e-mail, location) are empty.
pub(crate) fn organization(urls: &Urls, org: &Organization) -> Value {
    json!({
        "id": org.id.get(),
        "name": org.name,
        "username": org.name,
        "full_name": org.display_name,
        "description": org.description,
        "website": org.website,
        "location": "",
        "email": "",
        "avatar_url": urls.avatar(&org.name),
        "visibility": visibility_name(org.visibility),
        "repo_admin_change_team_access": false,
    })
}

fn org_ref(name: String) -> OrgRef {
    OrgRef::Name(name)
}

/// `GET /orgs`: the organizations the actor sees.
async fn list_all(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| orgs::list_organizations(&api.ctx, &actor, OrganizationQuery::default(), page))
        .await?;
    cx.respond(listed.map(|org| organization(&urls, &org)))
}

/// `GET /user/orgs`: the organizations the user belongs to.
async fn list_mine(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    signed_in(&actor)?;
    let urls = Urls::new(&api);
    let query = OrganizationQuery {
        mine: true,
        ..OrganizationQuery::default()
    };
    let listed = cx
        .collect(|page| orgs::list_organizations(&api.ctx, &actor, query.clone(), page))
        .await?;
    cx.respond(listed.map(|org| organization(&urls, &org)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateOrgOption {
    username: String,
    full_name: String,
    description: String,
    website: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateOrgVisibility {
    visibility: Option<String>,
}

/// `POST /orgs`.
async fn create(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    signed_in(&actor)?;
    let input: CreateOrgOption = json_body(&body)?;
    let visibility = match json_body::<CreateOrgVisibility>(&body)?.visibility.as_deref() {
        None | Some("") => OrgVisibility::Public,
        Some(text) => parse_visibility(text)?,
    };
    let made = orgs::create_organization(
        &api.ctx,
        &actor,
        CreateOrganization {
            owner: None,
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

/// `GET /orgs/{org}`.
async fn get_one(State(api): State<Api>, Caller(actor): Caller, Path(org): Path<String>) -> ApiResult {
    let found = orgs::get_organization(&api.ctx, &actor, org_ref(org)).await?;
    Ok(json(&organization(&Urls::new(&api), &found)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditOrgOption {
    full_name: Option<String>,
    description: Option<String>,
    website: Option<String>,
    visibility: Option<String>,
}

/// `PATCH /orgs/{org}`. E-mail, location and `repo_admin_change_team_access` have no counterpart here and
/// are ignored.
async fn edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditOrgOption = json_body(&body)?;
    let mut change = orgs::UpdateOrganization::of(org_ref(org));
    change.display_name = input.full_name;
    change.description = input.description;
    change.website = input.website;
    change.visibility = input.visibility.as_deref().map(parse_visibility).transpose()?;
    let updated = orgs::update_organization(&api.ctx, &actor, change).await?;
    Ok(json(&organization(&Urls::new(&api), &updated)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenameOrgOption {
    new_name: String,
}

/// `POST /orgs/{org}/rename`.
async fn rename(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: RenameOrgOption = json_body(&body)?;
    let mut change = orgs::UpdateOrganization::of(org_ref(org));
    change.name = Some(input.new_name);
    orgs::update_organization(&api.ctx, &actor, change).await?;
    Ok(no_content())
}

/// `DELETE /orgs/{org}`.
async fn delete_one(State(api): State<Api>, Caller(actor): Caller, Path(org): Path<String>) -> ApiResult {
    orgs::delete_organization(&api.ctx, &actor, org_ref(org)).await?;
    Ok(no_content())
}

fn member_user(urls: &Urls, id: cove_core::UserId, name: &str, display_name: &str) -> GUser {
    GUser::named(urls, id, name, display_name)
}

/// `GET /orgs/{org}/members`: every member for those who may see them all, the public ones for the rest.
async fn members(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| teams::list_organization_members(&api.ctx, &actor, org_ref(org.clone()), page))
        .await?;
    cx.respond(listed.map(|m| member_user(&urls, m.id, &m.name, &m.display_name)))
}

/// `GET /orgs/{org}/public_members`.
async fn public_members(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| teams::list_organization_members(&api.ctx, &actor, org_ref(org.clone()), page))
        .await?;
    let mut shown = listed.map(|m| m);
    shown.items.retain(|m| m.is_public);
    cx.respond(shown.map(|m| member_user(&urls, m.id, &m.name, &m.display_name)))
}

/// Looks `username` up among the members of the organization the actor may see.
async fn find_member(
    api: &Api,
    actor: &Actor,
    org: &str,
    username: &str,
) -> ApiResult<Option<teams::OrganizationMember>> {
    let mut cursor = None;
    // Members are paged by name; a few pages cover any realistic organization, the walk is bounded.
    for _ in 0..50 {
        let page = teams::list_organization_members(
            &api.ctx,
            actor,
            org_ref(org.to_owned()),
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        if let Some(found) = page
            .items
            .into_iter()
            .find(|m| m.name.eq_ignore_ascii_case(username))
        {
            return Ok(Some(found));
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// `GET /orgs/{org}/members/{username}`: `204` when the user is a member the actor may see, else `404`.
async fn is_member(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
) -> ApiResult {
    find_member(&api, &actor, &org, &username)
        .await?
        .map(|_| no_content())
        .ok_or_else(ApiError::not_found)
}

/// `GET /users/{username}/orgs/{org}/permissions`: what a member may do in the organization. Owners may do
/// everything; other members read (their team rights are per repository).
async fn permissions(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((username, org)): Path<(String, String)>,
) -> ApiResult {
    let member = find_member(&api, &actor, &org, &username)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(json(&json!({
        "can_create_repository": member.is_owner,
        "can_read": true,
        "can_write": member.is_owner,
        "is_admin": member.is_owner,
        "is_owner": member.is_owner,
    })))
}

/// `GET /orgs/{org}/public_members/{username}`.
async fn is_public_member(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
) -> ApiResult {
    find_member(&api, &actor, &org, &username)
        .await?
        .filter(|m| m.is_public)
        .map(|_| no_content())
        .ok_or_else(ApiError::not_found)
}

/// `DELETE /orgs/{org}/members/{username}`.
async fn remove_member(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
) -> ApiResult {
    teams::remove_organization_member(
        &api.ctx,
        &actor,
        OrganizationMemberInput {
            org: org_ref(org),
            user: UserRef::Name(username),
        },
    )
    .await?;
    Ok(no_content())
}

async fn set_public(api: &Api, actor: &Actor, org: String, username: String, public: bool) -> ApiResult {
    teams::set_membership_visibility(
        &api.ctx,
        actor,
        SetMembershipVisibility {
            org: org_ref(org),
            user: Some(UserRef::Name(username)),
            public,
        },
    )
    .await?;
    Ok(no_content())
}

/// `PUT /orgs/{org}/public_members/{username}`.
async fn publicize(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
) -> ApiResult {
    set_public(&api, &actor, org, username, true).await
}

/// `DELETE /orgs/{org}/public_members/{username}`.
async fn conceal(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((org, username)): Path<(String, String)>,
) -> ApiResult {
    set_public(&api, &actor, org, username, false).await
}

// ---------------------------------------------------------------------------------------------------
// Teams
// ---------------------------------------------------------------------------------------------------

const UNIT_NAMES: [&str; 5] = [
    "repo.code",
    "repo.issues",
    "repo.pulls",
    "repo.releases",
    "repo.wiki",
];

fn unit_values(units: TeamUnits) -> [UnitAccess; 5] {
    [
        units.code,
        units.issues,
        units.pull_requests,
        units.releases,
        units.wiki,
    ]
}

fn access_name(access: UnitAccess) -> &'static str {
    match access {
        UnitAccess::None => "none",
        UnitAccess::Read => "read",
        UnitAccess::Write => "write",
    }
}

pub(crate) fn team_json(urls: &Urls, team: &Team) -> Value {
    let permission = if team.is_owners_team {
        "owner"
    } else {
        match team.role {
            teams::Role::Read => "read",
            teams::Role::Write => "write",
            teams::Role::Admin => "admin",
        }
    };
    let values = unit_values(team.units);
    let mut map = Map::new();
    let mut names = Vec::new();
    for (name, access) in UNIT_NAMES.iter().zip(values) {
        map.insert((*name).to_owned(), json!(access_name(access)));
        if access != UnitAccess::None {
            names.push(*name);
        }
    }
    json!({
        "id": team.id.get(),
        "name": team.name,
        "description": team.description,
        "organization": {
            "id": team.organization.id.get(),
            "name": team.organization.name,
            "username": team.organization.name,
            "full_name": "",
            "description": "",
            "website": "",
            "location": "",
            "email": "",
            "avatar_url": urls.avatar(&team.organization.name),
            "visibility": "public",
            "repo_admin_change_team_access": false,
        },
        "includes_all_repositories": team.includes_all_repositories,
        "permission": permission,
        "units": names,
        "units_map": map,
        "can_create_org_repo": team.can_create_repositories,
    })
}

/// The unit access of a team option: `units_map` (name to `none`/`read`/`write`) wins over `units` (names,
/// at the access the permission gives).
fn units_of(option: &TeamOption, role: teams::Role) -> ApiResult<Option<TeamUnits>> {
    if option.units_map.is_none() && option.units.is_none() {
        return Ok(None);
    }
    let level = if role == teams::Role::Read {
        UnitAccess::Read
    } else {
        UnitAccess::Write
    };
    let mut values = [UnitAccess::None; 5];
    if let Some(map) = &option.units_map {
        for (name, access) in map {
            let index = UNIT_NAMES
                .iter()
                .position(|unit| unit == name)
                .ok_or_else(|| ApiError::invalid("units_map", "invalid"))?;
            values[index] = match access.as_str() {
                "none" => UnitAccess::None,
                "read" => UnitAccess::Read,
                "write" | "admin" => UnitAccess::Write,
                _ => return Err(ApiError::invalid("units_map", "invalid")),
            };
        }
    } else if let Some(names) = &option.units {
        for name in names {
            let index = UNIT_NAMES
                .iter()
                .position(|unit| unit == name)
                .ok_or_else(|| ApiError::invalid("units", "invalid"))?;
            values[index] = level;
        }
    }
    Ok(Some(TeamUnits {
        code: values[0],
        issues: values[1],
        pull_requests: values[2],
        releases: values[3],
        wiki: values[4],
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TeamOption {
    name: Option<String>,
    description: Option<String>,
    permission: Option<String>,
    includes_all_repositories: Option<bool>,
    can_create_org_repo: Option<bool>,
    units: Option<Vec<String>>,
    units_map: Option<std::collections::BTreeMap<String, String>>,
}

fn team_id(text: &str) -> ApiResult<TeamId> {
    text.parse::<i64>()
        .map(TeamId::new)
        .map_err(|_| ApiError::bad_request("id: not a number"))
}

pub(crate) fn team_ref(text: &str) -> ApiResult<TeamRef> {
    Ok(TeamRef::Id(team_id(text)?))
}

/// `GET /orgs/{org}/teams`.
async fn list_teams(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let query = TeamQuery {
        org: org_ref(org),
        mine: false,
    };
    let listed = cx
        .collect(|page| teams::list_teams(&api.ctx, &actor, query.clone(), page))
        .await?;
    cx.respond(listed.map(|team| team_json(&urls, &team)))
}

/// `POST /orgs/{org}/teams`. The permission `owner` cannot be given: there is one owners team.
async fn create_team(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let option: TeamOption = json_body(&body)?;
    let role = role_of(option.permission.as_deref().unwrap_or("read"))?;
    let units = units_of(&option, role)?;
    let made = teams::create_team(
        &api.ctx,
        &actor,
        CreateTeam {
            org: org_ref(org),
            name: option.name.unwrap_or_default(),
            description: option.description.filter(|d| !d.is_empty()),
            role,
            units,
            includes_all_repositories: option.includes_all_repositories.unwrap_or(false),
            can_create_repositories: option.can_create_org_repo.unwrap_or(false),
        },
    )
    .await?;
    Ok(created(&team_json(&Urls::new(&api), &made)))
}

/// `GET /teams/{id}`.
async fn get_team(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    let found = teams::get_team(&api.ctx, &actor, team_ref(&id)?).await?;
    Ok(json(&team_json(&Urls::new(&api), &found)))
}

/// `PATCH /teams/{id}`.
async fn edit_team(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(id): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    let option: TeamOption = json_body(&body)?;
    let role = option.permission.as_deref().map(role_of).transpose()?;
    let current = teams::get_team(&api.ctx, &actor, team_ref(&id)?).await?;
    let units = units_of(&option, role.unwrap_or(current.role))?;
    let mut change = UpdateTeam::of(team_id(&id)?);
    change.name = option.name;
    change.description = option.description;
    change.role = role;
    change.units = units;
    change.includes_all_repositories = option.includes_all_repositories;
    change.can_create_repositories = option.can_create_org_repo;
    let updated = teams::update_team(&api.ctx, &actor, change).await?;
    Ok(json(&team_json(&Urls::new(&api), &updated)))
}

/// `DELETE /teams/{id}`.
async fn delete_team(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<String>) -> ApiResult {
    teams::delete_team(&api.ctx, &actor, team_ref(&id)?).await?;
    Ok(no_content())
}

/// `GET /teams/{id}/members`.
async fn team_members(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(id): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let team = team_ref(&id)?;
    let listed = cx
        .collect(|page| teams::list_team_members(&api.ctx, &actor, team.clone(), page))
        .await?;
    cx.respond(listed.map(|m| member_user(&urls, m.id, &m.name, &m.display_name)))
}

/// `GET /teams/{id}/members/{username}`: the member as a user, or `404`.
async fn team_member(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((id, username)): Path<(String, String)>,
) -> ApiResult {
    let urls = Urls::new(&api);
    let team = team_ref(&id)?;
    let mut cursor = None;
    for _ in 0..50 {
        let page = teams::list_team_members(
            &api.ctx,
            &actor,
            team.clone(),
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        if let Some(m) = page
            .items
            .into_iter()
            .find(|m| m.name.eq_ignore_ascii_case(&username))
        {
            return Ok(json(&member_user(&urls, m.id, &m.name, &m.display_name)));
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Err(Error::NotFound.into())
}

/// `PUT /teams/{id}/members/{username}`.
async fn add_team_member(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((id, username)): Path<(String, String)>,
) -> ApiResult {
    teams::add_team_member(
        &api.ctx,
        &actor,
        TeamMemberInput {
            team: team_ref(&id)?,
            user: UserRef::Name(username),
        },
    )
    .await?;
    Ok(no_content())
}

/// `DELETE /teams/{id}/members/{username}`.
async fn remove_team_member(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((id, username)): Path<(String, String)>,
) -> ApiResult {
    teams::remove_team_member(
        &api.ctx,
        &actor,
        TeamMemberInput {
            team: team_ref(&id)?,
            user: UserRef::Name(username),
        },
    )
    .await?;
    Ok(no_content())
}

/// `GET /teams/{id}/repos`.
async fn team_repos(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(id): Path<String>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let team = team_ref(&id)?;
    let listed = cx
        .collect(|page| teams::list_team_repositories(&api.ctx, &actor, team.clone(), page))
        .await?;
    cx.respond(listed.map(|repo| repository(&urls, &repo)))
}

/// `GET /teams/{id}/repos/{org}/{repo}`: the repository when the team has it, else `404`.
async fn team_repo(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((id, org, repo)): Path<(String, String, String)>,
) -> ApiResult {
    let urls = Urls::new(&api);
    let team = team_ref(&id)?;
    let wanted = format!("{org}/{repo}").to_lowercase();
    let mut cursor = None;
    for _ in 0..50 {
        let page = teams::list_team_repositories(
            &api.ctx,
            &actor,
            team.clone(),
            PageRequest {
                cursor: cursor.take(),
                limit: Some(PageRequest::MAX_LIMIT),
            },
        )
        .await?;
        if let Some(found) = page
            .items
            .into_iter()
            .find(|r| r.full_name.to_lowercase() == wanted)
        {
            return Ok(json(&repository(&urls, &found)));
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Err(Error::NotFound.into())
}

/// `PUT /teams/{id}/repos/{org}/{repo}`.
async fn add_team_repo(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((id, org, repo)): Path<(String, String, String)>,
) -> ApiResult {
    teams::add_team_repository(
        &api.ctx,
        &actor,
        TeamRepositoryInput {
            team: team_ref(&id)?,
            repo: repo_ref(org, repo),
        },
    )
    .await?;
    Ok(no_content())
}

/// `DELETE /teams/{id}/repos/{org}/{repo}`.
async fn remove_team_repo(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((id, org, repo)): Path<(String, String, String)>,
) -> ApiResult {
    teams::remove_team_repository(
        &api.ctx,
        &actor,
        TeamRepositoryInput {
            team: team_ref(&id)?,
            repo: repo_ref(org, repo),
        },
    )
    .await?;
    Ok(no_content())
}
