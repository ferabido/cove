//! Teams of organizations (E05.11) and membership (E05.12).
//!
//! # Teams
//!
//! A team belongs to one organization and gives its members a level on the organization's repositories
//! (the decision is `repos::access`):
//!
//! - a [`Role`]: `admin` gives everything (settings included); `read` and `write` give, **per unit**
//!   ([`TeamUnits`]: code, issues, pull requests, releases, wiki), the access of that unit, at most the
//!   role's (a `read` team cannot write a unit). Without units a team gets every unit at its role.
//! - its reach: every repository of the organization ([`Team::includes_all_repositories`]), now and
//!   later, or the repositories of its list ([`add_team_repository`]).
//! - [`Team::can_create_repositories`]: its members may create repositories owned by the organization.
//!
//! A user's level on a repository is the highest of owning it, their collaborator role, being an
//! administrator and every team of theirs that covers it, per unit.
//!
//! Every organization has one **owners team** (Gitea's `Owners`, made with the organization; migration
//! `0012_teams.sql` turned the owners of `0011` into its members): its members own the organization
//! (manage it, its teams and members, administer all its repositories, create repositories). It keeps
//! its name, role, units and reach and cannot be deleted (`Conflict` [`codes::OWNERS_TEAM`]); only its
//! description and members change, and its last member cannot leave or be removed
//! ([`codes::LAST_OWNER`]).
//!
//! # Membership
//!
//! A user is a **member** of an organization while they are in at least one of its teams: members see
//! a private organization and its teams, and the public and internal repositories of a private
//! organization. Owners add existing, active users to teams directly ([`add_team_member`]); there are
//! no invitations yet (an invitation that waits for acceptance, like a transfer, can be added in front
//! of the same store call without changing the model). Removing a user from their last team of an
//! organization ends their membership as [`remove_organization_member`] does.
//!
//! A membership is **concealed** by default (Gitea's default): [`list_organization_members`] shows it to
//! members, administrators and `System` only; once the member makes it public
//! ([`set_membership_visibility`]) everyone who sees the organization sees it.
//!
//! The last owner is protected on every path that takes a user out of the owners team: removal from the
//! team, removal from the organization, leaving the team, leaving the organization. Disabling a user
//! (an administrator's action) is not blocked: a disabled owner still counts.
//!
//! # Cleanup when a membership ends
//!
//! Ending a membership runs the cleanup steps of `CleanupStep` inside the same transaction, then
//! publishes [`Event::OrganizationMemberRemoved`]. Today the one step takes the user out of the
//! organization's teams, which removes every grant the membership gave (teams are the organization's
//! collaborator-like grants). Explicit collaborator roles on the organization's repositories stay: they
//! are separate grants made by the repositories' admins (Gitea keeps them as outside collaborators).
//! Later features that keep per-member state register here:
//!
//! - state in the database (issue assignments, subscriptions to private repositories): add a
//!   `CleanupStep` variant and its arm in `run_cleanup`, so it goes in the same transaction;
//! - anything outside it (mail, caches): subscribe to [`Event::OrganizationMemberRemoved`].

pub(crate) mod policy;
mod repo_teams;
pub(crate) mod rules;

pub use repo_teams::{get_repository_team, list_repository_teams};

use cove_store::ids::{RepoId, TeamId, UserId};
use cove_store::orgs::{self as org_store, OrgRow};
use cove_store::teams::{self as store, TeamFields, TeamRow};
use cove_store::users as user_store;
use cove_store::{StoreError, Timestamp};
use serde::{Deserialize, Serialize};

pub use self::rules::TEAM_NAME_MAX_LEN;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{
    Event, OrganizationMemberRemoved, OrganizationMemberVisibility, TeamChange, TeamMemberChange,
    TeamRepositoryChange, TeamUpdated,
};
use crate::orgs::policy as org_policy;
use crate::orgs::{OrgRef, OrgVisibility};
use crate::page::{Cursor, Page, PageRequest};
pub use crate::repos::Role;
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Repository, RepositoryQuery};
use crate::uow::UnitOfWork;
use crate::users::rules as user_rules;
use crate::users::{UserRef, UserState};

/// The list names inside the cursors.
const TEAMS_LIST: &str = "teams";
const TEAM_MEMBERS_LIST: &str = "team_members";
const ORG_MEMBERS_LIST: &str = "organization_members";

/// The access of a team to one unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitAccess {
    /// Nothing.
    #[default]
    None,
    /// Read it.
    Read,
    /// Read and write it.
    Write,
}

impl UnitAccess {
    fn as_db(self) -> i64 {
        match self {
            Self::None => 0,
            Self::Read => 1,
            Self::Write => 2,
        }
    }

    fn from_db(value: i64) -> Result<Self, Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Read),
            2 => Ok(Self::Write),
            other => {
                tracing::error!(access = other, "unknown team unit access in the database");
                Err(Error::Internal)
            }
        }
    }

    /// The most a role allows in a unit.
    fn of_role(role: Role) -> Self {
        match role {
            Role::Read => Self::Read,
            Role::Write | Role::Admin => Self::Write,
        }
    }
}

/// The access of a team per content unit (the settings are for admin teams only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TeamUnits {
    /// The git data.
    #[serde(default)]
    pub code: UnitAccess,
    /// Issues.
    #[serde(default)]
    pub issues: UnitAccess,
    /// Pull requests.
    #[serde(default)]
    pub pull_requests: UnitAccess,
    /// Releases.
    #[serde(default)]
    pub releases: UnitAccess,
    /// The wiki.
    #[serde(default)]
    pub wiki: UnitAccess,
}

impl TeamUnits {
    /// Every unit with `access`.
    pub fn all(access: UnitAccess) -> Self {
        Self {
            code: access,
            issues: access,
            pull_requests: access,
            releases: access,
            wiki: access,
        }
    }

    fn to_array(self) -> [UnitAccess; 5] {
        [
            self.code,
            self.issues,
            self.pull_requests,
            self.releases,
            self.wiki,
        ]
    }

    fn as_db(self) -> [i64; 5] {
        self.to_array().map(UnitAccess::as_db)
    }

    fn of_row(row: &TeamRow) -> Result<Self, Error> {
        Ok(Self {
            code: UnitAccess::from_db(row.unit_code)?,
            issues: UnitAccess::from_db(row.unit_issues)?,
            pull_requests: UnitAccess::from_db(row.unit_pull_requests)?,
            releases: UnitAccess::from_db(row.unit_releases)?,
            wiki: UnitAccess::from_db(row.unit_wiki)?,
        })
    }

    /// Checks units for `role`: admin teams have every unit (write); read and write teams at least one
    /// unit, none above the role. Codes: `invalid`, `required`.
    fn check(self, role: Role) -> Result<(), &'static str> {
        let units = self.to_array();
        if role == Role::Admin {
            return if units.iter().all(|u| *u == UnitAccess::Write) {
                Ok(())
            } else {
                Err(codes::INVALID)
            };
        }
        if units.iter().all(|u| *u == UnitAccess::None) {
            return Err(codes::REQUIRED);
        }
        if units.iter().any(|u| *u > UnitAccess::of_role(role)) {
            return Err(codes::INVALID);
        }
        Ok(())
    }
}

/// A team as the actor may see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Team {
    /// The id.
    pub id: TeamId,
    /// The organization it belongs to.
    pub organization: TeamOrganization,
    /// The name, unique within the organization without regard to case.
    pub name: String,
    /// The description; empty when not given.
    pub description: String,
    /// The role: `admin` for the owners team.
    pub role: Role,
    /// The access per unit (every unit `write` for admin teams, which also have the settings).
    pub units: TeamUnits,
    /// It covers every repository of the organization (else those of its list).
    pub includes_all_repositories: bool,
    /// Its members may create repositories owned by the organization.
    pub can_create_repositories: bool,
    /// It is the owners team: its members own the organization.
    pub is_owners_team: bool,
    /// The acting user is in it.
    pub is_member: bool,
    /// When it was created.
    pub created_at: Timestamp,
    /// When its settings last changed.
    pub updated_at: Timestamp,
}

/// The organization of a [`Team`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TeamOrganization {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
}

/// A member of a team.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TeamMember {
    /// The team.
    pub team: TeamId,
    /// The user.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// When they joined the team.
    pub created_at: Timestamp,
}

/// A member of an organization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OrganizationMember {
    /// The user.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// The membership is public (else only members, administrators and `System` see it).
    pub is_public: bool,
    /// They own the organization (are in its owners team).
    pub is_owner: bool,
    /// When they became a member.
    pub created_at: Timestamp,
}

/// Which team: by id, or by organization and team name (without regard to case). In JSON a number or
/// `{"org": ..., "name": ...}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum TeamRef {
    /// By id.
    Id(TeamId),
    /// By organization and name.
    Name {
        /// The organization.
        org: OrgRef,
        /// The team's name.
        name: String,
    },
}

impl From<TeamId> for TeamRef {
    fn from(id: TeamId) -> Self {
        Self::Id(id)
    }
}

/// Input of [`create_team`]. Build it with `..Default::default()`-like helpers ([`CreateTeam::new`]).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateTeam {
    /// The organization.
    pub org: OrgRef,
    /// The name: ASCII letters, digits, `-`, `_`, `.`, at most [`TEAM_NAME_MAX_LEN`] characters, unique
    /// within the organization.
    pub name: String,
    /// The description, at most 255 characters; spaces around it are removed.
    #[serde(default)]
    pub description: Option<String>,
    /// The role.
    pub role: Role,
    /// The access per unit (default: every unit at the role's access). Admin teams have every unit.
    #[serde(default)]
    pub units: Option<TeamUnits>,
    /// Cover every repository of the organization (default: only those of its list).
    #[serde(default)]
    pub includes_all_repositories: bool,
    /// Let its members create repositories owned by the organization.
    #[serde(default)]
    pub can_create_repositories: bool,
}

impl CreateTeam {
    /// A team `name` of `org` with `role`, every unit at the role, an empty repository list and no right
    /// to create repositories.
    pub fn new(org: impl Into<OrgRef>, name: impl Into<String>, role: Role) -> Self {
        Self {
            org: org.into(),
            name: name.into(),
            description: None,
            role,
            units: None,
            includes_all_repositories: false,
            can_create_repositories: false,
        }
    }
}

/// Input of [`update_team`]: fields left `None` stay as they are. A new role without units sets every
/// unit to the new role's access.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateTeam {
    /// The team.
    pub team: TeamRef,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// A new description (empty removes it).
    #[serde(default)]
    pub description: Option<String>,
    /// A new role.
    #[serde(default)]
    pub role: Option<Role>,
    /// New units.
    #[serde(default)]
    pub units: Option<TeamUnits>,
    /// Cover every repository of the organization or the list (the list is kept either way).
    #[serde(default)]
    pub includes_all_repositories: Option<bool>,
    /// May its members create repositories.
    #[serde(default)]
    pub can_create_repositories: Option<bool>,
}

impl UpdateTeam {
    /// A change of `team` that changes nothing yet.
    pub fn of(team: impl Into<TeamRef>) -> Self {
        Self {
            team: team.into(),
            name: None,
            description: None,
            role: None,
            units: None,
            includes_all_repositories: None,
            can_create_repositories: None,
        }
    }
}

/// Filter of [`list_teams`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TeamQuery {
    /// The organization.
    pub org: OrgRef,
    /// Only the teams the acting user is in.
    #[serde(default)]
    pub mine: bool,
}

/// A user and a team: input of [`add_team_member`] and [`remove_team_member`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TeamMemberInput {
    /// The team.
    pub team: TeamRef,
    /// The user.
    pub user: UserRef,
}

/// A repository and a team: input of [`add_team_repository`] and [`remove_team_repository`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TeamRepositoryInput {
    /// The team.
    pub team: TeamRef,
    /// The repository, owned by the team's organization.
    pub repo: RepoRef,
}

/// A user and an organization: input of [`remove_organization_member`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OrganizationMemberInput {
    /// The organization.
    pub org: OrgRef,
    /// The member.
    pub user: UserRef,
}

/// Input of [`set_membership_visibility`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SetMembershipVisibility {
    /// The organization.
    pub org: OrgRef,
    /// The member: the acting user when `None`.
    #[serde(default)]
    pub user: Option<UserRef>,
    /// Public (else concealed).
    pub public: bool,
}

// ---------------------------------------------------------------------------------------------------
// Teams
// ---------------------------------------------------------------------------------------------------

/// Creates a team of an organization. Its owners, administrators and `System`.
///
/// Errors: `Unauthenticated`, `NotFound` (no organization, or not seen), `Forbidden` (not an owner, a
/// token without `write:organization` or read-only); `Invalid` on `name` (`required`, `too_long`,
/// `invalid`), `description` (`too_long`, `invalid`), `units` (`required`: none, `invalid`: above the
/// role, or not every unit for an admin team); `Conflict` with [`codes::NAME_TAKEN`] (a team of the
/// organization has the name). Publishes [`Event::TeamCreated`].
pub async fn create_team(ctx: &Ctx, actor: &Actor, input: CreateTeam) -> Result<Team, Error> {
    org_policy::write(actor)?;
    let description = input.description.as_deref().unwrap_or("").trim();
    let units = input
        .units
        .unwrap_or_else(|| TeamUnits::all(UnitAccess::of_role(input.role)));
    let mut v = Validation::new();
    v.check("name", rules::check_name(&input.name));
    v.check("description", rules::check_description(description));
    v.check("units", units.check(input.role));

    let mut uow = ctx.write(actor).await?;
    let org = load_managed_org(&mut uow, actor, &input.org).await?;
    v.finish()?;
    let lower_name = rules::lower_name(&input.name);
    let now = uow.now();
    let fields = TeamFields {
        name: &input.name,
        lower_name: &lower_name,
        description,
        role: input.role.as_db(),
        units: units.as_db(),
        includes_all_repositories: input.includes_all_repositories,
        can_create_repositories: input.can_create_repositories,
        now,
    };
    let id = match store::insert(uow.tx(), org.id, &fields).await {
        Ok(id) => id,
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::NAME_TAKEN)),
        Err(error) => return Err(error.into()),
    };
    uow.publish(Event::TeamCreated(TeamChange::new(org.id, id, &input.name)));
    let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    let team = output(&org, row, false)?;
    uow.commit().await?;
    Ok(team)
}

/// A team by id or by organization and name.
///
/// Errors: `NotFound` (no such team, an organization the actor may not see, or one it is no member
/// of), `Unauthenticated`, `Forbidden` (a token without `read:organization`).
pub async fn get_team(ctx: &Ctx, actor: &Actor, team: TeamRef) -> Result<Team, Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let (org, row) = load_seen_team_reader(ctx, actor, &team).await?;
    let is_member = is_in_team(ctx, actor, row.id).await?;
    output(&org, row, is_member)
}

/// Searches the teams of an organization by name, or with `include_description` by description too (a part
/// of the text, without regard to case), ordered by name; one page at a time.
///
/// Errors: as [`list_teams`].
pub async fn search_teams(
    ctx: &Ctx,
    actor: &Actor,
    org: OrgRef,
    query: &str,
    include_description: bool,
    page: PageRequest,
) -> Result<Page<Team>, Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let org = load_seen_org_reader(ctx, actor, &org).await?;
    if !policy::sees_teams(actor, org.viewer_member) {
        return Err(Error::Forbidden);
    }
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TEAMS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::search(
        ctx.store().reader(),
        org.id,
        &query.trim().to_lowercase(),
        include_description,
        after.as_deref(),
        limit + 1,
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let is_member = is_in_team(ctx, actor, row.id).await?;
        items.push((row.lower_name.clone(), output(&org, row, is_member)?));
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(TEAMS_LIST, key),
        |(_, item)| item,
    ))
}

/// The teams the acting user is in, in every organization, by id.
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without `read:organization`); `Invalid` on `cursor`.
pub async fn list_my_teams(ctx: &Ctx, actor: &Actor, page: PageRequest) -> Result<Page<Team>, Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let user = actor.user_id().ok_or(Error::Unauthenticated)?;
    let after: Option<i64> = page.cursor.as_ref().map(|c| c.decode("my_teams")).transpose()?;
    let limit = page.limit();
    let rows = store::list_of_member(ctx.store().reader(), user, after, limit + 1).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let org = org_store::get(ctx.store().reader(), row.organization_id, Some(user))
            .await?
            .ok_or(Error::NotFound)?;
        items.push((row.id.get(), output(&org, row, true)?));
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode("my_teams", key),
        |(_, item)| item,
    ))
}

/// Lists the teams of an organization ordered by name (without regard to case); one page at a time.
///
/// Errors: `NotFound` (no organization, or not seen), `Unauthenticated`, `Forbidden` (no member of it,
/// a token without `read:organization`); `Invalid` on `cursor`.
pub async fn list_teams(
    ctx: &Ctx,
    actor: &Actor,
    query: TeamQuery,
    page: PageRequest,
) -> Result<Page<Team>, Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let org = load_seen_org_reader(ctx, actor, &query.org).await?;
    if !policy::sees_teams(actor, org.viewer_member) {
        return Err(Error::Forbidden);
    }
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TEAMS_LIST))
        .transpose()?;
    let limit = page.limit();
    let viewer = actor.user_id();
    if query.mine && viewer.is_none() {
        return Ok(Page {
            items: Vec::new(),
            next_cursor: None,
        });
    }
    let rows = store::list(
        ctx.store().reader(),
        org.id,
        viewer.filter(|_| query.mine),
        after.as_deref(),
        limit + 1,
    )
    .await?;
    let mine: Vec<TeamId> = match viewer {
        Some(user) if !query.mine => store::list(ctx.store().reader(), org.id, Some(user), None, limit + 1)
            .await?
            .into_iter()
            .map(|row| row.id)
            .collect(),
        _ => Vec::new(),
    };
    let items = rows
        .into_iter()
        .map(|row| {
            let is_member = query.mine || mine.contains(&row.id);
            Ok((row.lower_name.clone(), output(&org, row, is_member)?))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(TEAMS_LIST, key),
        |(_, item)| item,
    ))
}

/// Changes a team's name, description, role, units, reach or right to create repositories. Owners of
/// its organization, administrators and `System`. The owners team takes a new description only.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `name`, `description`, `units` (as
/// in [`create_team`], for the role after the change); `Conflict` with [`codes::NAME_TAKEN`],
/// [`codes::OWNERS_TEAM`]. Publishes [`Event::TeamUpdated`] when something changed.
pub async fn update_team(ctx: &Ctx, actor: &Actor, input: UpdateTeam) -> Result<Team, Error> {
    org_policy::write(actor)?;
    let description = input.description.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(name) = &input.name {
        v.check("name", rules::check_name(name));
    }
    if let Some(description) = description {
        v.check("description", rules::check_description(description));
    }

    let mut uow = ctx.write(actor).await?;
    let (org, old) = load_managed_team(&mut uow, actor, &input.team).await?;
    let old_role = role_of(&old)?;
    let old_units = TeamUnits::of_row(&old)?;
    let role = input.role.unwrap_or(old_role);
    let units = match input.units {
        Some(units) => units,
        None if role != old_role => TeamUnits::all(UnitAccess::of_role(role)),
        None => old_units,
    };
    if input.units.is_some() || role != old_role {
        v.check("units", units.check(role));
    }
    v.finish()?;

    let name = input.name.clone().unwrap_or_else(|| old.name.clone());
    let includes_all = input
        .includes_all_repositories
        .unwrap_or(old.includes_all_repositories);
    let can_create = input
        .can_create_repositories
        .unwrap_or(old.can_create_repositories);
    let mut changed = Vec::new();
    if name != old.name {
        changed.push("name");
    }
    if description.is_some_and(|d| d != old.description) {
        changed.push("description");
    }
    if role != old_role {
        changed.push("role");
    }
    if units != old_units {
        changed.push("units");
    }
    if includes_all != old.includes_all_repositories {
        changed.push("includes_all_repositories");
    }
    if can_create != old.can_create_repositories {
        changed.push("can_create_repositories");
    }
    let is_member = match actor.user_id() {
        Some(user) => store::is_member(uow.tx(), old.id, user).await?,
        None => false,
    };
    if changed.is_empty() {
        return output(&org, old, is_member);
    }
    if old.role == "owner" && changed != ["description"] {
        return Err(Error::conflict(codes::OWNERS_TEAM));
    }
    let lower_name = rules::lower_name(&name);
    let fields = TeamFields {
        name: &name,
        lower_name: &lower_name,
        description: description.unwrap_or(&old.description),
        role: if old.role == "owner" {
            "owner"
        } else {
            role.as_db()
        },
        units: units.as_db(),
        includes_all_repositories: includes_all,
        can_create_repositories: can_create,
        now: uow.now(),
    };
    match store::update(uow.tx(), old.id, &fields).await {
        Ok(()) => {}
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::NAME_TAKEN)),
        Err(error) => return Err(error.into()),
    }
    uow.publish(Event::TeamUpdated(TeamUpdated::new(
        org.id, old.id, &name, changed,
    )));
    let row = store::get(uow.tx(), old.id).await?.ok_or(Error::Internal)?;
    let team = output(&org, row, is_member)?;
    uow.commit().await?;
    Ok(team)
}

/// Deletes a team (not the owners team). Its members who were in no other team of the organization are
/// no members of it any more (see "Cleanup when a membership ends" in the module documentation). Owners
/// of its organization, administrators and `System`.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Conflict` with [`codes::OWNERS_TEAM`].
/// Publishes [`Event::TeamDeleted`] and [`Event::OrganizationMemberRemoved`] per former member.
pub async fn delete_team(ctx: &Ctx, actor: &Actor, team: TeamRef) -> Result<(), Error> {
    org_policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let (org, row) = load_managed_team(&mut uow, actor, &team).await?;
    if row.role == "owner" {
        return Err(Error::conflict(codes::OWNERS_TEAM));
    }
    let left = store::delete(uow.tx(), &row).await?;
    uow.publish(Event::TeamDeleted(TeamChange::new(org.id, row.id, &row.name)));
    for user in left {
        end_membership(&mut uow, org.id, user, false).await?;
    }
    uow.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Team members
// ---------------------------------------------------------------------------------------------------

/// Puts an existing, active user into a team; they become a member of the organization (concealed) if
/// they were not, and an owner when the team is the owners team. Owners of its organization,
/// administrators and `System`.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `user` (`unknown`, `disabled`);
/// `Conflict` with [`codes::TEAM_MEMBER_EXISTS`]. Publishes [`Event::TeamMemberAdded`].
pub async fn add_team_member(ctx: &Ctx, actor: &Actor, input: TeamMemberInput) -> Result<TeamMember, Error> {
    org_policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let (org, team) = load_managed_team(&mut uow, actor, &input.team).await?;
    let user = load_user(&mut uow, &input.user).await?;
    if UserState::from_db(&user.state)? == UserState::Disabled {
        return Err(Error::invalid("user", codes::DISABLED));
    }
    let now = uow.now();
    match store::add_member(uow.tx(), team.id, org.id, user.id, now).await {
        Ok(()) => {}
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::TEAM_MEMBER_EXISTS)),
        Err(error) => return Err(error.into()),
    }
    uow.publish(Event::TeamMemberAdded(TeamMemberChange::new(
        org.id, team.id, user.id, false,
    )));
    uow.commit().await?;
    Ok(TeamMember {
        team: team.id,
        id: user.id,
        name: user.name,
        display_name: user.display_name,
        created_at: now,
    })
}

/// Takes a user out of a team; out of the organization too when it was their last team there. Owners
/// of its organization, administrators and `System`.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `user` (`unknown`); `Conflict` with
/// [`codes::NOT_TEAM_MEMBER`], [`codes::LAST_OWNER`] (the last member of the owners team). Publishes
/// [`Event::TeamMemberRemoved`] (and [`Event::OrganizationMemberRemoved`] when the membership ends).
pub async fn remove_team_member(ctx: &Ctx, actor: &Actor, input: TeamMemberInput) -> Result<(), Error> {
    org_policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let (org, team) = load_managed_team(&mut uow, actor, &input.team).await?;
    let user = load_user(&mut uow, &input.user).await?;
    take_out_of_team(&mut uow, &org, &team, user.id, false).await?;
    uow.commit().await?;
    Ok(())
}

/// The acting user leaves a team; the organization too when it was their last team there.
///
/// Errors: `Unauthenticated`, `NotFound` (no such team, or not seen), `Forbidden` (`System`, a token
/// without `write:organization` or read-only); `Conflict` with [`codes::NOT_TEAM_MEMBER`],
/// [`codes::LAST_OWNER`]. Publishes as [`remove_team_member`] (with `left`).
pub async fn leave_team(ctx: &Ctx, actor: &Actor, team: TeamRef) -> Result<(), Error> {
    org_policy::write(actor)?;
    let me = policy::leaver(actor)?;
    let mut uow = ctx.write(actor).await?;
    let (org, row) = load_seen_team(&mut uow, actor, &team).await?;
    take_out_of_team(&mut uow, &org, &row, me, true).await?;
    uow.commit().await?;
    Ok(())
}

/// Lists the members of a team ordered by name (without regard to case); one page at a time.
///
/// Errors: as [`get_team`]; `Invalid` on `cursor`.
pub async fn list_team_members(
    ctx: &Ctx,
    actor: &Actor,
    team: TeamRef,
    page: PageRequest,
) -> Result<Page<TeamMember>, Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let (_, row) = load_seen_team_reader(ctx, actor, &team).await?;
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TEAM_MEMBERS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list_members(ctx.store().reader(), row.id, after.as_deref(), limit + 1).await?;
    let items = rows
        .into_iter()
        .map(|member| {
            (
                member.lower_name,
                TeamMember {
                    team: row.id,
                    id: member.id,
                    name: member.name,
                    display_name: member.display_name,
                    created_at: member.created_at,
                },
            )
        })
        .collect();
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(TEAM_MEMBERS_LIST, key),
        |(_, item)| item,
    ))
}

// ---------------------------------------------------------------------------------------------------
// Team repositories
// ---------------------------------------------------------------------------------------------------

/// Adds a repository of the team's organization to the team's list. Owners of the organization,
/// administrators and `System`.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `repo` ([`codes::UNKNOWN_REPOSITORY`]:
/// none, or not the organization's); `Conflict` with [`codes::INCLUDES_ALL_REPOSITORIES`],
/// [`codes::TEAM_REPOSITORY_EXISTS`]. Publishes [`Event::TeamRepositoryAdded`].
pub async fn add_team_repository(ctx: &Ctx, actor: &Actor, input: TeamRepositoryInput) -> Result<(), Error> {
    org_policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let (org, team) = load_managed_team(&mut uow, actor, &input.team).await?;
    let repo = load_org_repository(&mut uow, ctx, actor, &org, &input.repo).await?;
    if team.includes_all_repositories {
        return Err(Error::conflict(codes::INCLUDES_ALL_REPOSITORIES));
    }
    let now = uow.now();
    match store::add_repository(uow.tx(), team.id, repo, now).await {
        Ok(()) => {}
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::TEAM_REPOSITORY_EXISTS)),
        Err(error) => return Err(error.into()),
    }
    uow.publish(Event::TeamRepositoryAdded(TeamRepositoryChange::new(
        org.id, team.id, repo,
    )));
    uow.commit().await?;
    Ok(())
}

/// Removes a repository from the team's list. Owners of the organization, administrators and `System`.
///
/// Errors: as [`add_team_repository`], with [`codes::NOT_TEAM_REPOSITORY`] instead of
/// [`codes::TEAM_REPOSITORY_EXISTS`]. Publishes [`Event::TeamRepositoryRemoved`].
pub async fn remove_team_repository(
    ctx: &Ctx,
    actor: &Actor,
    input: TeamRepositoryInput,
) -> Result<(), Error> {
    org_policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let (org, team) = load_managed_team(&mut uow, actor, &input.team).await?;
    let repo = load_org_repository(&mut uow, ctx, actor, &org, &input.repo).await?;
    if team.includes_all_repositories {
        return Err(Error::conflict(codes::INCLUDES_ALL_REPOSITORIES));
    }
    if !store::remove_repository(uow.tx(), team.id, repo).await? {
        return Err(Error::conflict(codes::NOT_TEAM_REPOSITORY));
    }
    uow.publish(Event::TeamRepositoryRemoved(TeamRepositoryChange::new(
        org.id, team.id, repo,
    )));
    uow.commit().await?;
    Ok(())
}

/// Lists the repositories a team covers (all of its organization's, or those of its list) that the
/// actor may read, ordered as [`crate::repos::list_repositories`]; one page at a time.
///
/// Errors: as [`get_team`]; `Invalid` on `cursor`.
pub async fn list_team_repositories(
    ctx: &Ctx,
    actor: &Actor,
    team: TeamRef,
    page: PageRequest,
) -> Result<Page<Repository>, Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let (_, row) = load_seen_team_reader(ctx, actor, &team).await?;
    let resolver = access::Resolver::new(ctx, actor);
    crate::repos::list_in(ctx, resolver, RepositoryQuery::default(), Some(row.id), page).await
}

// ---------------------------------------------------------------------------------------------------
// Membership of organizations
// ---------------------------------------------------------------------------------------------------

/// Lists the members of an organization ordered by name (without regard to case): every member for its
/// members, administrators and `System`, the public memberships for everyone else who sees it; one page
/// at a time.
///
/// Errors: `NotFound` (no organization, or not seen), `Unauthenticated` (anonymous when the instance
/// requires signing in), `Forbidden` (a token without `read:organization`); `Invalid` on `cursor`.
pub async fn list_organization_members(
    ctx: &Ctx,
    actor: &Actor,
    org: OrgRef,
    page: PageRequest,
) -> Result<Page<OrganizationMember>, Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let org = load_seen_org_reader(ctx, actor, &org).await?;
    let public_only = !policy::sees_all_members(actor, org.viewer_member);
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(ORG_MEMBERS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = org_store::list_members(
        ctx.store().reader(),
        org.id,
        public_only,
        after.as_deref(),
        limit + 1,
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|member| {
            (
                member.lower_name,
                OrganizationMember {
                    id: member.id,
                    name: member.name,
                    display_name: member.display_name,
                    is_public: member.is_public,
                    is_owner: member.is_owner,
                    created_at: member.created_at,
                },
            )
        })
        .collect();
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(ORG_MEMBERS_LIST, key),
        |(_, item)| item,
    ))
}

/// Makes a membership public or conceals it: the member themself; owners may conceal another member's;
/// administrators and `System` either.
///
/// Errors: `Unauthenticated`, `NotFound` (no organization, or not seen), `Forbidden` (see above, a token
/// without `write:organization` or read-only); `Invalid` on `user` (`required` for `System`, `unknown`);
/// `Conflict` with [`codes::NOT_MEMBER`]. Publishes [`Event::OrganizationMemberVisibilityChanged`] when
/// it changed.
pub async fn set_membership_visibility(
    ctx: &Ctx,
    actor: &Actor,
    input: SetMembershipVisibility,
) -> Result<(), Error> {
    org_policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let org = load_seen_org(&mut uow, actor, &input.org).await?;
    let member = match &input.user {
        Some(user) => load_user(&mut uow, user).await?.id,
        None => actor
            .user_id()
            .ok_or_else(|| Error::invalid("user", codes::REQUIRED))?,
    };
    policy::set_member_visibility(actor, org.viewer_owner, member, input.public)?;
    let Some(was_public) = org_store::member_is_public(uow.tx(), org.id, member).await? else {
        return Err(Error::conflict(codes::NOT_MEMBER));
    };
    if was_public == input.public {
        return Ok(());
    }
    org_store::set_member_public(uow.tx(), org.id, member, input.public).await?;
    uow.publish(Event::OrganizationMemberVisibilityChanged(
        OrganizationMemberVisibility::new(org.id, member, input.public),
    ));
    uow.commit().await?;
    Ok(())
}

/// Removes a user from an organization: from every team of it (see "Cleanup when a membership ends" in
/// the module documentation). Owners, administrators and `System`.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `user` (`unknown`); `Conflict` with
/// [`codes::NOT_MEMBER`], [`codes::LAST_OWNER`]. Publishes [`Event::TeamMemberRemoved`] per team and
/// [`Event::OrganizationMemberRemoved`].
pub async fn remove_organization_member(
    ctx: &Ctx,
    actor: &Actor,
    input: OrganizationMemberInput,
) -> Result<(), Error> {
    org_policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let org = load_managed_org(&mut uow, actor, &input.org).await?;
    let user = load_user(&mut uow, &input.user).await?;
    leave_org(&mut uow, &org, user.id, false).await?;
    uow.commit().await?;
    Ok(())
}

/// The acting user leaves an organization (every team of it).
///
/// Errors: `Unauthenticated`, `NotFound` (no organization, or not seen), `Forbidden` (`System`, a token
/// without `write:organization` or read-only); `Conflict` with [`codes::NOT_MEMBER`],
/// [`codes::LAST_OWNER`]. Publishes as [`remove_organization_member`] (with `left`).
pub async fn leave_organization(ctx: &Ctx, actor: &Actor, org: OrgRef) -> Result<(), Error> {
    org_policy::write(actor)?;
    let me = policy::leaver(actor)?;
    let mut uow = ctx.write(actor).await?;
    let org = load_seen_org(&mut uow, actor, &org).await?;
    leave_org(&mut uow, &org, me, true).await?;
    uow.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Cleanup
// ---------------------------------------------------------------------------------------------------

/// The cleanup steps that run, in this order and in the same transaction, when a user's membership of
/// an organization ends (removed, left, or their last team deleted). Every step is idempotent: it may
/// find its part done already. Later features add a variant here and its arm in `run_cleanup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CleanupStep {
    /// Take the user out of every team of the organization and end the membership row: every grant the
    /// organization gave them through teams goes with it.
    Teams,
}

/// The registered steps.
pub(crate) const CLEANUP_STEPS: &[CleanupStep] = &[CleanupStep::Teams];

async fn run_cleanup(
    uow: &mut UnitOfWork,
    step: CleanupStep,
    org: UserId,
    user: UserId,
) -> Result<(), Error> {
    match step {
        CleanupStep::Teams => {
            org_store::remove_member(uow.tx(), org, user).await?;
        }
    }
    Ok(())
}

/// Ends the membership of `user` in `org`: the cleanup steps, then the event.
async fn end_membership(uow: &mut UnitOfWork, org: UserId, user: UserId, left: bool) -> Result<(), Error> {
    for step in CLEANUP_STEPS {
        run_cleanup(uow, *step, org, user).await?;
    }
    uow.publish(Event::OrganizationMemberRemoved(OrganizationMemberRemoved::new(
        org, user, left,
    )));
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------------

/// Takes `user` out of `team` of `org`, protecting the last owner; ends their membership when it was
/// their last team.
async fn take_out_of_team(
    uow: &mut UnitOfWork,
    org: &OrgRow,
    team: &TeamRow,
    user: UserId,
    left: bool,
) -> Result<(), Error> {
    if !store::is_member(uow.tx(), team.id, user).await? {
        return Err(Error::conflict(codes::NOT_TEAM_MEMBER));
    }
    if team.role == "owner" && !store::has_other_member(uow.tx(), team.id, user).await? {
        return Err(Error::conflict(codes::LAST_OWNER));
    }
    let removed = store::remove_member(uow.tx(), team.id, org.id, user).await?;
    uow.publish(Event::TeamMemberRemoved(TeamMemberChange::new(
        org.id, team.id, user, left,
    )));
    if removed.left_organization {
        end_membership(uow, org.id, user, left).await?;
    }
    Ok(())
}

/// Takes `user` out of `org`, protecting the last owner.
async fn leave_org(uow: &mut UnitOfWork, org: &OrgRow, user: UserId, left: bool) -> Result<(), Error> {
    let membership = org_store::membership(uow.tx(), org.id, user).await?;
    if !membership.member {
        return Err(Error::conflict(codes::NOT_MEMBER));
    }
    if membership.owner {
        let owners = store::owners_team(uow.tx(), org.id)
            .await?
            .ok_or(Error::Internal)?;
        if !store::has_other_member(uow.tx(), owners.id, user).await? {
            return Err(Error::conflict(codes::LAST_OWNER));
        }
    }
    // The teams step of the cleanup would do this too; done here first to name the teams in events.
    let teams = org_store::remove_member(uow.tx(), org.id, user).await?;
    for team in teams {
        uow.publish(Event::TeamMemberRemoved(TeamMemberChange::new(
            org.id, team, user, left,
        )));
    }
    end_membership(uow, org.id, user, left).await
}

fn role_of(row: &TeamRow) -> Result<Role, Error> {
    match row.role.as_str() {
        "owner" => Ok(Role::Admin),
        other => Role::from_db(other),
    }
}

/// The output of a team of `org`.
fn output(org: &OrgRow, row: TeamRow, is_member: bool) -> Result<Team, Error> {
    Ok(Team {
        id: row.id,
        organization: TeamOrganization {
            id: org.id,
            name: org.name.clone(),
        },
        role: role_of(&row)?,
        units: TeamUnits::of_row(&row)?,
        is_owners_team: row.role == "owner",
        name: row.name,
        description: row.description,
        includes_all_repositories: row.includes_all_repositories,
        can_create_repositories: row.can_create_repositories,
        is_member,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// Whether the acting user is in `team`.
async fn is_in_team(ctx: &Ctx, actor: &Actor, team: TeamId) -> Result<bool, Error> {
    Ok(match actor.user_id() {
        Some(user) => store::is_member(ctx.store().reader(), team, user).await?,
        None => false,
    })
}

/// `row` if the actor sees the organization, else `NotFound`.
fn seen(actor: &Actor, row: Option<OrgRow>) -> Result<OrgRow, Error> {
    let row = row.ok_or(Error::NotFound)?;
    let visibility = OrgVisibility::from_db(&row.visibility)?;
    if !org_policy::sees(actor, visibility, row.viewer_member) {
        return Err(Error::NotFound);
    }
    Ok(row)
}

/// The organization `org` names, if the actor sees it (on the reader pool).
async fn load_seen_org_reader(ctx: &Ctx, actor: &Actor, org: &OrgRef) -> Result<OrgRow, Error> {
    let viewer = org_policy::viewer(actor);
    let reader = ctx.store().reader();
    let row = match org {
        OrgRef::Id(id) => org_store::get(reader, *id, viewer).await?,
        OrgRef::Name(name) => {
            org_store::get_by_lower_name(reader, &user_rules::lower_name(name), viewer).await?
        }
    };
    seen(actor, row)
}

/// The organization `org` names, if the actor sees it (inside a command).
async fn load_seen_org(uow: &mut UnitOfWork, actor: &Actor, org: &OrgRef) -> Result<OrgRow, Error> {
    let viewer = org_policy::viewer(actor);
    let row = match org {
        OrgRef::Id(id) => org_store::get(uow.tx(), *id, viewer).await?,
        OrgRef::Name(name) => {
            org_store::get_by_lower_name(uow.tx(), &user_rules::lower_name(name), viewer).await?
        }
    };
    seen(actor, row)
}

/// The organization `org` names, if the actor sees it and owns it (or is an administrator or `System`).
async fn load_managed_org(uow: &mut UnitOfWork, actor: &Actor, org: &OrgRef) -> Result<OrgRow, Error> {
    let row = load_seen_org(uow, actor, org).await?;
    org_policy::manage(actor, row.viewer_owner)?;
    Ok(row)
}

/// The team `team` names and its organization, if the actor sees the organization's teams (on the
/// reader pool); `NotFound` otherwise.
async fn load_seen_team_reader(ctx: &Ctx, actor: &Actor, team: &TeamRef) -> Result<(OrgRow, TeamRow), Error> {
    let viewer = org_policy::viewer(actor);
    let reader = ctx.store().reader();
    let (org, row) = match team {
        TeamRef::Id(id) => {
            let row = store::get(reader, *id).await?.ok_or(Error::NotFound)?;
            let org = seen(actor, org_store::get(reader, row.organization_id, viewer).await?)?;
            (org, Some(row))
        }
        TeamRef::Name { org, name } => {
            let org = load_seen_org_reader(ctx, actor, org).await?;
            let row = store::get_by_lower_name(reader, org.id, &rules::lower_name(name)).await?;
            (org, row)
        }
    };
    if !policy::sees_teams(actor, org.viewer_member) {
        return Err(Error::NotFound);
    }
    Ok((org, row.ok_or(Error::NotFound)?))
}

/// [`load_seen_team_reader`] inside a command.
async fn load_seen_team(
    uow: &mut UnitOfWork,
    actor: &Actor,
    team: &TeamRef,
) -> Result<(OrgRow, TeamRow), Error> {
    let viewer = org_policy::viewer(actor);
    let (org, row) = match team {
        TeamRef::Id(id) => {
            let row = store::get(uow.tx(), *id).await?.ok_or(Error::NotFound)?;
            let org = seen(
                actor,
                org_store::get(uow.tx(), row.organization_id, viewer).await?,
            )?;
            (org, Some(row))
        }
        TeamRef::Name { org, name } => {
            let org = load_seen_org(uow, actor, org).await?;
            let row = store::get_by_lower_name(uow.tx(), org.id, &rules::lower_name(name)).await?;
            (org, row)
        }
    };
    if !policy::sees_teams(actor, org.viewer_member) {
        return Err(Error::NotFound);
    }
    Ok((org, row.ok_or(Error::NotFound)?))
}

/// The team `team` names, if the actor sees it and owns its organization.
async fn load_managed_team(
    uow: &mut UnitOfWork,
    actor: &Actor,
    team: &TeamRef,
) -> Result<(OrgRow, TeamRow), Error> {
    let (org, row) = load_seen_team(uow, actor, team).await?;
    org_policy::manage(actor, org.viewer_owner)?;
    Ok((org, row))
}

/// An existing user (never an organization).
async fn load_user(uow: &mut UnitOfWork, user: &UserRef) -> Result<user_store::UserRow, Error> {
    let row = match user {
        UserRef::Id(id) => user_store::get(uow.tx(), *id).await?,
        UserRef::Name(name) => user_store::get_by_lower_name(uow.tx(), &user_rules::lower_name(name)).await?,
    };
    row.ok_or_else(|| Error::invalid("user", codes::UNKNOWN))
}

/// The repository `repo` names, if it exists, the actor may read it and `org` owns it; else `Invalid`
/// on `repo` with [`codes::UNKNOWN_REPOSITORY`].
async fn load_org_repository(
    uow: &mut UnitOfWork,
    ctx: &Ctx,
    actor: &Actor,
    org: &OrgRow,
    repo: &RepoRef,
) -> Result<RepoId, Error> {
    let unknown = || Error::invalid("repo", codes::UNKNOWN_REPOSITORY);
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::REPOSITORY)
        .await
        .map_err(|_| unknown())?;
    if granted.row().owner_id != org.id {
        return Err(unknown());
    }
    Ok(granted.row().id)
}
