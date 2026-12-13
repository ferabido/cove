//! The `organizations` toolset, teams (E05.11, E05.14): `list_teams`, `get_team`, `create_team`,
//! `update_team` (role, units and flags in one tool), `delete_team`, the members (`list_team_members`,
//! `add_team_member`, `remove_team_member`, `leave_team`) and the repository lists
//! (`list_team_repositories`, `add_team_repository`, `remove_team_repository`). The rules are in
//! `cove_core::teams`; the tools translate.

use cove_core::TeamId;
use cove_core::idempotency;
use cove_core::repos::RepoRef;
use cove_core::teams::{
    self, CreateTeam, Team, TeamMember, TeamMemberInput, TeamQuery, TeamRef, TeamRepositoryInput, TeamUnits,
    UnitAccess, UpdateTeam,
};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::collaborators::RoleArg;
use crate::tools::orgs::OrgArg;
use crate::tools::repositories::RepositoryView;
use crate::tools::shared::{RepositoryArg, check_confirm};
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Organization)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Organization)];

/// `list_teams`.
pub const LIST_TEAMS: ToolSpec = ToolSpec {
    name: "list_teams",
    title: "List teams",
    description: "List the teams of an organization, ordered by name, one page at a time; mine limits it to your teams. Members of the organization and administrators see all teams; others none.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_team`.
pub const GET_TEAM: ToolSpec = ToolSpec {
    name: "get_team",
    title: "Get a team",
    description: "Get one team by id or by organization and name: its role, its access per unit (code, issues, pull_requests, releases, wiki), whether it covers every repository and whether you are in it.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `create_team`.
pub const CREATE_TEAM: ToolSpec = ToolSpec {
    name: "create_team",
    title: "Create a team",
    description: "Create a team in an organization with a role (read, write, admin) and optionally the access per unit; by default every unit at the role. The team sees only the repositories of its list (add_team_repository) unless includes_all_repositories. Owners only. Returns the team.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_team`.
pub const UPDATE_TEAM: ToolSpec = ToolSpec {
    name: "update_team",
    title: "Update a team",
    description: "Change a team's name, description, role, access per unit or flags (includes_all_repositories, can_create_repositories); omitted fields stay. units replaces all five units. The owners team keeps everything but its description. Owners only. Returns the team.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_team`.
pub const DELETE_TEAM: ToolSpec = ToolSpec {
    name: "delete_team",
    title: "Delete a team",
    description: "Delete a team: its members lose the access it gave, and those left without a team leave the organization. Give confirm with the team's name. Owners only; the owners team cannot be deleted. create_team makes a new one.",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_team_members`.
pub const LIST_TEAM_MEMBERS: ToolSpec = ToolSpec {
    name: "list_team_members",
    title: "List team members",
    description: "List the members of a team, ordered by name, one page at a time.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `add_team_member`.
pub const ADD_TEAM_MEMBER: ToolSpec = ToolSpec {
    name: "add_team_member",
    title: "Add a team member",
    description: "Put an active user into a team; they join the organization if they are not a member yet and get the team's access. Owners only. Fails when they are in the team already (conflict team_member_exists).",
    toolset: "organizations",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `remove_team_member`.
pub const REMOVE_TEAM_MEMBER: ToolSpec = ToolSpec {
    name: "remove_team_member",
    title: "Remove a team member",
    description: "Take a user out of a team: they lose the access it gave, and leave the organization when it was their last team. Give confirm with the user's name. Owners only. Fails for the last owner (conflict last_owner). add_team_member undoes it.",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `leave_team`.
pub const LEAVE_TEAM: ToolSpec = ToolSpec {
    name: "leave_team",
    title: "Leave a team",
    description: "Leave a team you are in; you lose the access it gave, and leave the organization when it was your last team. Give confirm with the team's name. The last owner cannot leave the owners team.",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_team_repositories`.
pub const LIST_TEAM_REPOSITORIES: ToolSpec = ToolSpec {
    name: "list_team_repositories",
    title: "List a team's repositories",
    description: "List the repositories a team gives access to that you may see, ordered by name, one page at a time. A team with includes_all_repositories covers every repository of the organization.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: &[
        Scope::Category(Access::Read, ScopeCategory::Organization),
        Scope::Category(Access::Read, ScopeCategory::Repository),
    ],
    budget: Budget::DEFAULT,
};

/// `add_team_repository`.
pub const ADD_TEAM_REPOSITORY: ToolSpec = ToolSpec {
    name: "add_team_repository",
    title: "Add a repository to a team",
    description: "Give a team access to a repository of its organization, at the team's role and units. Owners only. Fails for a team with includes_all_repositories (conflict includes_all_repositories) or a repository in the list already.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `remove_team_repository`.
pub const REMOVE_TEAM_REPOSITORY: ToolSpec = ToolSpec {
    name: "remove_team_repository",
    title: "Remove a repository from a team",
    description: "Take a repository out of a team's list: its members lose the access the team gave to it. Give confirm as owner/name of the repository. Owners only. add_team_repository undoes it.",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_TEAMS, list_teams)
        .add(GET_TEAM, get_team)
        .add(CREATE_TEAM, create_team)
        .add(UPDATE_TEAM, update_team)
        .add(DELETE_TEAM, delete_team)
        .add(LIST_TEAM_MEMBERS, list_team_members)
        .add(ADD_TEAM_MEMBER, add_team_member)
        .add(REMOVE_TEAM_MEMBER, remove_team_member)
        .add(LEAVE_TEAM, leave_team)
        .add(LIST_TEAM_REPOSITORIES, list_team_repositories)
        .add(ADD_TEAM_REPOSITORY, add_team_repository)
        .add(REMOVE_TEAM_REPOSITORY, remove_team_repository);
}

/// A team given by id or by organization and name.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TeamArg {
    /// The numeric id from an earlier result.
    Id(i64),
    /// The organization and the team's name.
    Name(TeamName),
}

/// The name of a team: `organization` and `name`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TeamName {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// The team's name (case does not matter).
    pub name: String,
}

impl From<TeamArg> for TeamRef {
    fn from(team: TeamArg) -> TeamRef {
        match team {
            TeamArg::Id(id) => TeamRef::Id(TeamId::new(id)),
            TeamArg::Name(TeamName { organization, name }) => TeamRef::Name {
                org: organization.into(),
                name,
            },
        }
    }
}

/// What a team may do with a unit.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnitAccessArg {
    None,
    Read,
    Write,
}

impl From<UnitAccessArg> for UnitAccess {
    fn from(access: UnitAccessArg) -> UnitAccess {
        match access {
            UnitAccessArg::None => UnitAccess::None,
            UnitAccessArg::Read => UnitAccess::Read,
            UnitAccessArg::Write => UnitAccess::Write,
        }
    }
}

impl From<UnitAccess> for UnitAccessArg {
    fn from(access: UnitAccess) -> UnitAccessArg {
        match access {
            UnitAccess::None => UnitAccessArg::None,
            UnitAccess::Read => UnitAccessArg::Read,
            UnitAccess::Write => UnitAccessArg::Write,
        }
    }
}

/// The access of a team per unit; a unit left out is `none`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnitsArg {
    /// The git data: `none`, `read` or `write`.
    #[serde(default)]
    pub code: Option<UnitAccessArg>,
    /// The issues.
    #[serde(default)]
    pub issues: Option<UnitAccessArg>,
    /// The pull requests.
    #[serde(default)]
    pub pull_requests: Option<UnitAccessArg>,
    /// The releases.
    #[serde(default)]
    pub releases: Option<UnitAccessArg>,
    /// The wiki.
    #[serde(default)]
    pub wiki: Option<UnitAccessArg>,
}

impl From<UnitsArg> for TeamUnits {
    fn from(units: UnitsArg) -> TeamUnits {
        let access = |value: Option<UnitAccessArg>| value.map(UnitAccess::from).unwrap_or_default();
        TeamUnits {
            code: access(units.code),
            issues: access(units.issues),
            pull_requests: access(units.pull_requests),
            releases: access(units.releases),
            wiki: access(units.wiki),
        }
    }
}

impl From<TeamUnits> for UnitsArg {
    fn from(units: TeamUnits) -> UnitsArg {
        UnitsArg {
            code: Some(units.code.into()),
            issues: Some(units.issues.into()),
            pull_requests: Some(units.pull_requests.into()),
            releases: Some(units.releases.into()),
            wiki: Some(units.wiki.into()),
        }
    }
}

/// A team.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TeamView {
    /// The stable id.
    pub id: i64,
    /// The organization's id.
    pub organization_id: i64,
    /// The organization's name.
    pub organization: String,
    /// The team's name (unique in the organization).
    pub name: String,
    /// The description (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// `read`, `write` or `admin`: the most the team may do.
    pub role: RoleArg,
    /// The access per unit.
    pub units: UnitsArg,
    /// Whether the team covers every repository of the organization, present and future.
    pub includes_all_repositories: bool,
    /// Whether its members may create repositories owned by the organization.
    pub can_create_repositories: bool,
    /// Whether this is the owners team.
    pub is_owners_team: bool,
    /// Whether you are in the team.
    pub is_member: bool,
    /// When it was created (RFC 3339, UTC).
    pub created_at: String,
    /// When it last changed (RFC 3339, UTC).
    pub updated_at: String,
}

impl ToolOutput for TeamView {}

impl From<Team> for TeamView {
    fn from(team: Team) -> TeamView {
        TeamView {
            id: team.id.get(),
            organization_id: team.organization.id.get(),
            organization: team.organization.name,
            description: Untrusted::non_empty(&team.description),
            name: team.name,
            role: team.role.into(),
            units: team.units.into(),
            includes_all_repositories: team.includes_all_repositories,
            can_create_repositories: team.can_create_repositories,
            is_owners_team: team.is_owners_team,
            is_member: team.is_member,
            created_at: team.created_at.to_string(),
            updated_at: team.updated_at.to_string(),
        }
    }
}

/// A member of a team.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TeamMemberView {
    /// The team's id.
    pub team_id: i64,
    /// The user's id.
    pub user_id: i64,
    /// The user's name.
    pub user: String,
    /// The user's display name (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// When the user joined the team (RFC 3339, UTC).
    pub created_at: String,
}

impl ToolOutput for TeamMemberView {}

impl From<TeamMember> for TeamMemberView {
    fn from(member: TeamMember) -> TeamMemberView {
        TeamMemberView {
            team_id: member.team.get(),
            user_id: member.id.get(),
            display_name: Untrusted::non_empty(&member.display_name),
            user: member.name,
            created_at: member.created_at.to_string(),
        }
    }
}

/// The result of the tools that delete a team, take someone out of one or change its list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TeamChanged {
    /// The team's id.
    pub team_id: i64,
    /// The team's name.
    pub team: String,
    /// The user concerned; absent for `leave_team`, `delete_team` and the repository tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// `owner/name` of the repository concerned (repository tools only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// What happened and how to undo it.
    pub message: String,
}

impl ToolOutput for TeamChanged {}

/// Input of `list_teams`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTeamsInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// Only teams you are in; false when omitted.
    #[serde(default)]
    pub mine: Option<bool>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most teams on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_team`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetTeamInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
}

/// Input of `create_team`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTeamInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// The team's name: ASCII letters, digits, `-`, `_` and `.`; unique in the organization.
    pub name: String,
    /// `read`, `write` or `admin`: the most the team may do. An admin team has every unit at `write`.
    pub role: RoleArg,
    /// The description, at most 255 characters.
    #[serde(default)]
    pub description: Option<String>,
    /// The access per unit (units left out are `none`); every unit at the role when omitted. At least one
    /// unit, none above the role.
    #[serde(default)]
    pub units: Option<UnitsArg>,
    /// Cover every repository of the organization, also future ones; false when omitted.
    #[serde(default)]
    pub includes_all_repositories: Option<bool>,
    /// Let its members create repositories owned by the organization; false when omitted.
    #[serde(default)]
    pub can_create_repositories: Option<bool>,
    /// A string you choose (at most 64 characters). A repeat of this call with the same key within 24
    /// hours returns the first team instead of creating another.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Input of `update_team`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateTeamInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// A new description; an empty string removes it.
    #[serde(default)]
    pub description: Option<String>,
    /// A new role. Without units, every unit gets the new role's access.
    #[serde(default)]
    pub role: Option<RoleArg>,
    /// The new access per unit; replaces all five (units left out become `none`).
    #[serde(default)]
    pub units: Option<UnitsArg>,
    /// Cover every repository of the organization.
    #[serde(default)]
    pub includes_all_repositories: Option<bool>,
    /// Let its members create repositories owned by the organization.
    #[serde(default)]
    pub can_create_repositories: Option<bool>,
}

/// Input of `delete_team` and `leave_team`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TeamConfirmInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// The team's name, to confirm which one. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `list_team_members`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTeamMembersInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most members on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `add_team_member`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddTeamMemberInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
}

/// Input of `remove_team_member`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveTeamMemberInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// The user's name (or the id you gave), to confirm whose access is removed. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `list_team_repositories`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTeamRepositoriesInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most repositories on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `add_team_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddTeamRepositoryInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`; it belongs to the team's organization.
    pub repository: RepositoryArg,
}

/// Input of `remove_team_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveTeamRepositoryInput {
    /// The team: its numeric id, or `{"organization": ..., "name": ...}`.
    pub team: TeamArg,
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The repository as `owner/name`, to confirm which one. A wrong name changes nothing.
    pub confirm: String,
}

fn user_label(user: &UserArg) -> String {
    match user {
        UserArg::Name(name) => name.clone(),
        UserArg::Id(id) => id.to_string(),
    }
}

async fn list_teams(call: ToolCall, input: ListTeamsInput) -> Result<Listing<TeamView>, ToolError> {
    let query = TeamQuery {
        org: input.organization.into(),
        mine: input.mine.unwrap_or(false),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| teams::list_teams(call.ctx(), call.actor(), query.clone(), page),
        TeamView::from,
    )
    .await
}

async fn get_team(call: ToolCall, input: GetTeamInput) -> Result<TeamView, ToolError> {
    let team = teams::get_team(call.ctx(), call.actor(), input.team.into()).await?;
    call.set_target(format!("team:{}", team.id.get()));
    Ok(team.into())
}

async fn create_team(call: ToolCall, input: CreateTeamInput) -> Result<TeamView, ToolError> {
    const TOOL: &str = "create_team";
    if let Some(key) = &input.idempotency_key
        && let Some(id) = idempotency::find(call.ctx(), call.actor(), TOOL, key).await?
    {
        match teams::get_team(call.ctx(), call.actor(), TeamRef::Id(TeamId::new(id))).await {
            Ok(team) => return Ok(team.into()),
            // Deleted since: the key no longer stands for a team; create it again.
            Err(cove_core::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut create = CreateTeam::new(input.organization, input.name, input.role.into());
    create.description = input.description;
    create.units = input.units.map(TeamUnits::from);
    create.includes_all_repositories = input.includes_all_repositories.unwrap_or(false);
    create.can_create_repositories = input.can_create_repositories.unwrap_or(false);
    let team = teams::create_team(call.ctx(), call.actor(), create).await?;
    if let Some(key) = &input.idempotency_key {
        idempotency::remember(call.ctx(), call.actor(), TOOL, key, team.id.get()).await?;
    }
    call.set_target(format!("team:{}", team.id.get()));
    Ok(team.into())
}

async fn update_team(call: ToolCall, input: UpdateTeamInput) -> Result<TeamView, ToolError> {
    let mut change = UpdateTeam::of(TeamRef::from(input.team));
    change.name = input.name;
    change.description = input.description;
    change.role = input.role.map(Into::into);
    change.units = input.units.map(TeamUnits::from);
    change.includes_all_repositories = input.includes_all_repositories;
    change.can_create_repositories = input.can_create_repositories;
    let team = teams::update_team(call.ctx(), call.actor(), change).await?;
    call.set_target(format!("team:{}", team.id.get()));
    Ok(team.into())
}

async fn delete_team(call: ToolCall, input: TeamConfirmInput) -> Result<TeamChanged, ToolError> {
    let team = teams::get_team(call.ctx(), call.actor(), input.team.into()).await?;
    check_confirm(&input.confirm, &team.name)?;
    call.set_target(format!("team:{}", team.id.get()));
    teams::delete_team(call.ctx(), call.actor(), TeamRef::Id(team.id)).await?;
    Ok(TeamChanged {
        team_id: team.id.get(),
        message: format!(
            "Team {} of {} is deleted; its members lost the access it gave. create_team makes a new one.",
            team.name, team.organization.name
        ),
        team: team.name,
        user: None,
        repository: None,
    })
}

async fn list_team_members(
    call: ToolCall,
    input: ListTeamMembersInput,
) -> Result<Listing<TeamMemberView>, ToolError> {
    let team = TeamRef::from(input.team);
    call.page(
        input.cursor,
        input.limit,
        |page| teams::list_team_members(call.ctx(), call.actor(), team.clone(), page),
        TeamMemberView::from,
    )
    .await
}

async fn add_team_member(call: ToolCall, input: AddTeamMemberInput) -> Result<TeamMemberView, ToolError> {
    let member = teams::add_team_member(
        call.ctx(),
        call.actor(),
        TeamMemberInput {
            team: input.team.into(),
            user: input.user.into(),
        },
    )
    .await?;
    call.set_target(format!("team:{}", member.team.get()));
    Ok(member.into())
}

async fn remove_team_member(call: ToolCall, input: RemoveTeamMemberInput) -> Result<TeamChanged, ToolError> {
    let team = teams::get_team(call.ctx(), call.actor(), input.team.into()).await?;
    let label = user_label(&input.user);
    check_confirm(&input.confirm, &label)?;
    call.set_target(format!("team:{}", team.id.get()));
    teams::remove_team_member(
        call.ctx(),
        call.actor(),
        TeamMemberInput {
            team: TeamRef::Id(team.id),
            user: input.user.into(),
        },
    )
    .await?;
    Ok(TeamChanged {
        team_id: team.id.get(),
        message: format!(
            "{label} is no longer in team {} of {}. add_team_member puts them back.",
            team.name, team.organization.name
        ),
        team: team.name,
        user: Some(label),
        repository: None,
    })
}

async fn leave_team(call: ToolCall, input: TeamConfirmInput) -> Result<TeamChanged, ToolError> {
    let team = teams::get_team(call.ctx(), call.actor(), input.team.into()).await?;
    check_confirm(&input.confirm, &team.name)?;
    call.set_target(format!("team:{}", team.id.get()));
    teams::leave_team(call.ctx(), call.actor(), TeamRef::Id(team.id)).await?;
    Ok(TeamChanged {
        team_id: team.id.get(),
        message: format!(
            "You left team {} of {}. An owner of the organization has to add you again.",
            team.name, team.organization.name
        ),
        team: team.name,
        user: None,
        repository: None,
    })
}

async fn list_team_repositories(
    call: ToolCall,
    input: ListTeamRepositoriesInput,
) -> Result<Listing<RepositoryView>, ToolError> {
    let team = TeamRef::from(input.team);
    call.page(
        input.cursor,
        input.limit,
        |page| teams::list_team_repositories(call.ctx(), call.actor(), team.clone(), page),
        RepositoryView::from,
    )
    .await
}

async fn add_team_repository(
    call: ToolCall,
    input: AddTeamRepositoryInput,
) -> Result<TeamChanged, ToolError> {
    let team = teams::get_team(call.ctx(), call.actor(), input.team.into()).await?;
    let repo = cove_core::repos::get_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    call.set_target(format!("team:{}", team.id.get()));
    teams::add_team_repository(
        call.ctx(),
        call.actor(),
        TeamRepositoryInput {
            team: TeamRef::Id(team.id),
            repo: RepoRef::Id(repo.id),
        },
    )
    .await?;
    Ok(TeamChanged {
        team_id: team.id.get(),
        message: format!(
            "Team {} has access to {} now, at its role and units.",
            team.name, repo.full_name
        ),
        team: team.name,
        user: None,
        repository: Some(repo.full_name),
    })
}

async fn remove_team_repository(
    call: ToolCall,
    input: RemoveTeamRepositoryInput,
) -> Result<TeamChanged, ToolError> {
    let team = teams::get_team(call.ctx(), call.actor(), input.team.into()).await?;
    let repo = cove_core::repos::get_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    check_confirm(&input.confirm, &repo.full_name)?;
    call.set_target(format!("team:{}", team.id.get()));
    teams::remove_team_repository(
        call.ctx(),
        call.actor(),
        TeamRepositoryInput {
            team: TeamRef::Id(team.id),
            repo: RepoRef::Id(repo.id),
        },
    )
    .await?;
    Ok(TeamChanged {
        team_id: team.id.get(),
        message: format!(
            "Team {} no longer has access to {}. add_team_repository gives it back.",
            team.name, repo.full_name
        ),
        team: team.name,
        user: None,
        repository: Some(repo.full_name),
    })
}
