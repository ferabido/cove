//! The teams of an organization (E05.19): `/org/{name}/teams` lists them and (for owners) creates one,
//! `/org/{name}/teams/{team}` shows a team with its members and repositories and lets owners change it, add
//! and remove members and repositories, or delete it. Services: `cove_core::teams`.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::orgs::OrgRef;
use cove_core::repos::{RepoRef, Role};
use cove_core::teams::{
    self, CreateTeam, Team, TeamMember, TeamMemberInput, TeamQuery, TeamRef, TeamRepositoryInput, TeamUnits,
    UnitAccess, UpdateTeam,
};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error, PageRequest};

use super::form::{Fields, ListQuery, MAX_BODY_BYTES};
use super::orgs::{OrgHeader, load_header};
use super::repo_header::{FormErrors, failure, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/org/{name}/teams", get(list).post(create))
        .route("/org/{name}/teams/{team}", get(show).post(update))
        .route("/org/{name}/teams/{team}/delete", post(delete))
        .route("/org/{name}/teams/{team}/members", post(add_member))
        .route(
            "/org/{name}/teams/{team}/members/{user}/remove",
            post(remove_member),
        )
        .route("/org/{name}/teams/{team}/repos", post(add_repo))
        .route(
            "/org/{name}/teams/{team}/repos/{owner}/{repo}/remove",
            post(remove_repo),
        )
        .route("/org/{name}/teams/{team}/leave", post(leave))
}

/// Entries of the member and repository lists of a team (one page; the service caps the size).
const LIST_LIMIT: u32 = 100;

fn team_ref(org: &str, team: &str) -> TeamRef {
    TeamRef::Name {
        org: OrgRef::from(org),
        name: team.to_owned(),
    }
}

fn role_value(role: Role) -> &'static str {
    match role {
        Role::Read => "read",
        Role::Write => "write",
        Role::Admin => "admin",
    }
}

fn parse_role(text: &str) -> Role {
    match text {
        "write" => Role::Write,
        "admin" => Role::Admin,
        _ => Role::Read,
    }
}

fn access_value(access: UnitAccess) -> &'static str {
    match access {
        UnitAccess::None => "none",
        UnitAccess::Read => "read",
        UnitAccess::Write => "write",
    }
}

fn parse_access(text: &str) -> UnitAccess {
    match text {
        "read" => UnitAccess::Read,
        "write" => UnitAccess::Write,
        _ => UnitAccess::None,
    }
}

fn is_access_error(error: &Error) -> bool {
    matches!(error, Error::NotFound | Error::Forbidden | Error::Unauthenticated)
}

fn parse(body: &Bytes) -> Option<Fields> {
    (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(body))
        .flatten()
}

// ---------------------------------------------------------------------------------------------------
// The form

/// The values of the team form.
#[derive(Clone)]
struct TeamForm {
    name: String,
    description: String,
    role: &'static str,
    includes_all: bool,
    can_create: bool,
    /// The access to code, issues, pull requests, releases and wiki.
    units: [&'static str; 5],
}

const UNIT_KEYS: [&str; 5] = ["code", "issues", "pull_requests", "releases", "wiki"];

impl TeamForm {
    fn new() -> TeamForm {
        TeamForm {
            name: String::new(),
            description: String::new(),
            role: "read",
            includes_all: false,
            can_create: false,
            units: ["read"; 5],
        }
    }

    fn of(team: &Team) -> TeamForm {
        TeamForm {
            name: team.name.clone(),
            description: team.description.clone(),
            role: role_value(team.role),
            includes_all: team.includes_all_repositories,
            can_create: team.can_create_repositories,
            units: [
                access_value(team.units.code),
                access_value(team.units.issues),
                access_value(team.units.pull_requests),
                access_value(team.units.releases),
                access_value(team.units.wiki),
            ],
        }
    }

    fn read(fields: &Fields) -> TeamForm {
        let mut units = ["none"; 5];
        for (slot, key) in units.iter_mut().zip(UNIT_KEYS) {
            *slot = access_value(parse_access(fields.get(&format!("unit_{key}"))));
        }
        TeamForm {
            name: fields.get("name").to_owned(),
            description: fields.get("description").to_owned(),
            role: role_value(parse_role(fields.get("role"))),
            includes_all: fields.on("includes_all_repositories"),
            can_create: fields.on("can_create_repositories"),
            units,
        }
    }

    fn role(&self) -> Role {
        parse_role(self.role)
    }

    /// The units to send; an admin team has every unit on write, the service decides the rest.
    fn units(&self) -> TeamUnits {
        let get = |index: usize| parse_access(self.units[index]);
        TeamUnits {
            code: get(0),
            issues: get(1),
            pull_requests: get(2),
            releases: get(3),
            wiki: get(4),
        }
    }
}

struct UnitRow {
    key: &'static str,
    label: String,
    value: &'static str,
}

fn unit_rows(form: &TeamForm) -> Vec<UnitRow> {
    UNIT_KEYS
        .iter()
        .zip(form.units)
        .map(|(key, value)| UnitRow {
            key,
            label: i18n::t(&format!("team.unit_{key}")).into_owned(),
            value,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------
// The list

struct TeamRow {
    name: String,
    description: String,
    role: String,
    is_owners: bool,
    is_member: bool,
}

fn team_row(team: &Team) -> TeamRow {
    TeamRow {
        name: team.name.clone(),
        description: team.description.clone(),
        role: i18n::t(match team.role {
            Role::Read => "team.role_read",
            Role::Write => "team.role_write",
            Role::Admin => "team.role_admin",
        })
        .into_owned(),
        is_owners: team.is_owners_team,
        is_member: team.is_member,
    }
}

#[derive(Template)]
#[template(path = "pages/orgs/teams.html")]
struct ListPage {
    shell: Shell,
    org: OrgHeader,
    saved: bool,
    errors: FormErrors,
    rows: Vec<TeamRow>,
    form: TeamForm,
    units: Vec<UnitRow>,
}

async fn list_view(
    ctx: &Ctx,
    viewer: &Viewer,
    name: &str,
    saved: bool,
    errors: FormErrors,
    form: TeamForm,
) -> Response {
    let path = format!("/org/{name}/teams");
    let (header, _) = match load_header(ctx, viewer, name, "teams", &path).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let query = TeamQuery {
        org: OrgRef::from(name),
        mine: false,
    };
    let list = match teams::list_teams(
        ctx,
        viewer.actor(),
        query,
        PageRequest::first().with_limit(LIST_LIMIT),
    )
    .await
    {
        Ok(list) => list,
        Err(error) => return failure(&error, &path),
    };
    let refused = errors.any();
    unprocessable(
        render(&ListPage {
            shell: Shell::new(ctx, viewer, &path, "").await,
            org: header,
            saved,
            errors,
            rows: list.items.iter().map(team_row).collect(),
            units: unit_rows(&form),
            form,
        }),
        refused,
    )
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(name): Path<String>,
    Query(query): Query<ListQuery>,
) -> Response {
    list_view(
        &ctx,
        &viewer,
        &name,
        !query.saved.is_empty(),
        FormErrors::default(),
        TeamForm::new(),
    )
    .await
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let form = TeamForm::read(&fields);
    let mut input = CreateTeam::new(OrgRef::from(name.as_str()), form.name.clone(), form.role());
    input.description = Some(form.description.clone()).filter(|d| !d.is_empty());
    input.units = (form.role() != Role::Admin).then(|| form.units());
    input.includes_all_repositories = form.includes_all;
    input.can_create_repositories = form.can_create;
    match teams::create_team(&ctx, user.actor(), input).await {
        Ok(team) => Redirect::to(&format!("/org/{name}/teams/{}?saved=1", team.name)).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/teams")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            list_view(&ctx, user.viewer(), &name, false, errors, form).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// One team

struct MemberRow {
    name: String,
    display_name: String,
}

fn member_row(member: &TeamMember) -> MemberRow {
    MemberRow {
        name: member.name.clone(),
        display_name: member.display_name.clone(),
    }
}

struct RepoLine {
    owner: String,
    name: String,
}

#[derive(Template)]
#[template(path = "pages/orgs/team.html")]
struct TeamPage {
    shell: Shell,
    org: OrgHeader,
    saved: bool,
    errors: FormErrors,
    team_name: String,
    is_owners: bool,
    is_member: bool,
    members: Vec<MemberRow>,
    repos: Vec<RepoLine>,
    form: TeamForm,
    units: Vec<UnitRow>,
    includes_all: bool,
    /// The error of the member or repository form.
    side_error: Option<(&'static str, String)>,
}

#[allow(clippy::too_many_arguments)]
async fn team_view(
    ctx: &Ctx,
    viewer: &Viewer,
    (name, team): (&str, &str),
    saved: bool,
    errors: FormErrors,
    form: Option<TeamForm>,
    side_error: Option<(&'static str, String)>,
) -> Response {
    let path = format!("/org/{name}/teams/{team}");
    let (header, _) = match load_header(ctx, viewer, name, "teams", &path).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let found = match teams::get_team(ctx, viewer.actor(), team_ref(name, team)).await {
        Ok(found) => found,
        Err(error) => return failure(&error, &path),
    };
    let page = PageRequest::first().with_limit(LIST_LIMIT);
    let members = teams::list_team_members(ctx, viewer.actor(), TeamRef::Id(found.id), page.clone())
        .await
        .map(|list| list.items)
        .unwrap_or_default();
    let repos = teams::list_team_repositories(ctx, viewer.actor(), TeamRef::Id(found.id), page)
        .await
        .map(|list| list.items)
        .unwrap_or_default();
    let form = form.unwrap_or_else(|| TeamForm::of(&found));
    let refused = errors.any() || side_error.is_some();
    unprocessable(
        render(&TeamPage {
            shell: Shell::new(ctx, viewer, &path, "").await,
            org: header,
            saved,
            errors,
            team_name: found.name.clone(),
            is_owners: found.is_owners_team,
            is_member: found.is_member,
            members: members.iter().map(member_row).collect(),
            repos: repos
                .iter()
                .map(|repo| RepoLine {
                    owner: repo.owner.name.clone(),
                    name: repo.name.clone(),
                })
                .collect(),
            units: unit_rows(&form),
            includes_all: found.includes_all_repositories,
            form,
            side_error,
        }),
        refused,
    )
}

async fn show(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((name, team)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Response {
    team_view(
        &ctx,
        &viewer,
        (&name, &team),
        !query.saved.is_empty(),
        FormErrors::default(),
        None,
        None,
    )
    .await
}

async fn update(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, team)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let form = TeamForm::read(&fields);
    let mut input = UpdateTeam::of(team_ref(&name, &team));
    input.name = Some(form.name.clone());
    input.description = Some(form.description.clone());
    input.role = Some(form.role());
    input.units = (form.role() != Role::Admin).then(|| form.units());
    input.includes_all_repositories = Some(form.includes_all);
    input.can_create_repositories = Some(form.can_create);
    match teams::update_team(&ctx, user.actor(), input).await {
        Ok(updated) => Redirect::to(&format!("/org/{name}/teams/{}?saved=1", updated.name)).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/teams/{team}")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            team_view(
                &ctx,
                user.viewer(),
                (&name, &team),
                false,
                errors,
                Some(form),
                None,
            )
            .await
        }
    }
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, team)): Path<(String, String)>,
) -> Response {
    match teams::delete_team(&ctx, user.actor(), team_ref(&name, &team)).await {
        Ok(()) => Redirect::to(&format!("/org/{name}/teams?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/teams/{team}")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            team_view(&ctx, user.viewer(), (&name, &team), false, errors, None, None).await
        }
    }
}

/// The way back from a member or repository action.
async fn side_result(
    ctx: &Ctx,
    user: &SignedInUser,
    (name, team): (&str, &str),
    which: &'static str,
    result: Result<(), Error>,
) -> Response {
    match result {
        Ok(()) => Redirect::to(&format!("/org/{name}/teams/{team}?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/teams/{team}")),
        Err(error) => {
            let text = FormErrors::from_error(i18n::current(), &error, "user");
            let text = text
                .get("user")
                .or(text.get("repo"))
                .cloned()
                .or(text.general)
                .unwrap_or_default();
            team_view(
                ctx,
                user.viewer(),
                (name, team),
                false,
                FormErrors::default(),
                None,
                Some((which, text)),
            )
            .await
        }
    }
}

async fn add_member(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, team)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let input = TeamMemberInput {
        team: team_ref(&name, &team),
        user: UserRef::Name(fields.get("user").to_owned()),
    };
    let result = teams::add_team_member(&ctx, user.actor(), input)
        .await
        .map(|_| ());
    side_result(&ctx, &user, (&name, &team), "member", result).await
}

async fn remove_member(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, team, target)): Path<(String, String, String)>,
) -> Response {
    let input = TeamMemberInput {
        team: team_ref(&name, &team),
        user: UserRef::Name(target),
    };
    let result = teams::remove_team_member(&ctx, user.actor(), input).await;
    side_result(&ctx, &user, (&name, &team), "member", result).await
}

async fn add_repo(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, team)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // The repository is given as its name inside the organization (or `org/name`).
    let given = fields.get("repo");
    let repo_name = given.rsplit('/').next().unwrap_or(given);
    let input = TeamRepositoryInput {
        team: team_ref(&name, &team),
        repo: RepoRef::name(&name, repo_name),
    };
    let result = teams::add_team_repository(&ctx, user.actor(), input).await;
    side_result(&ctx, &user, (&name, &team), "repo", result).await
}

async fn remove_repo(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, team, owner, repo)): Path<(String, String, String, String)>,
) -> Response {
    let input = TeamRepositoryInput {
        team: team_ref(&name, &team),
        repo: RepoRef::name(owner, repo),
    };
    let result = teams::remove_team_repository(&ctx, user.actor(), input).await;
    side_result(&ctx, &user, (&name, &team), "repo", result).await
}

async fn leave(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, team)): Path<(String, String)>,
) -> Response {
    let result = teams::leave_team(&ctx, user.actor(), team_ref(&name, &team)).await;
    side_result(&ctx, &user, (&name, &team), "member", result).await
}
