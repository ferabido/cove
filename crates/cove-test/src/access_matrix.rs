//! The access matrix of repositories (E05.4, E05.5): one table of who may do what with a repository of
//! each visibility, checked over every transport.
//!
//! A row of the table ([`table`]) is a [`Who`]: a [`Persona`] (anonymous, an administrator of the
//! instance, the owner, an owner of the organizations, a collaborator of each [`Role`], another user,
//! a member of the organizations' teams, E05.11) with a [`Credential`] (the user themself, or an access
//! token with scopes, read-only, restricted), acting on the repositories of one [`OwnerGroup`] (owned by a user, by a public organization, by a
//! private organization, E05.10). A cell is the outcome of an [`Action`] on the repository of one
//! visibility. The table is written down, not computed from the
//! access check, so it is the specification the transports are held to.
//!
//! A transport ([`Transport`]) performs an action as someone and reports what it saw ([`Outcome`]);
//! [`check`] builds the users, repositories, collaborators and tokens through the services
//! ([`World::build`]), runs every cell once without and once with "require sign-in" and fails with
//! every cell that differs. A transport that cannot perform an action yet (no tool for it) answers
//! `None` and the cell is skipped; one that hides an action from a caller (MCP lists only the tools a
//! token's scopes allow) answers [`Outcome::Unavailable`], which counts as any refusal.
//!
//! ```no_run
//! use cove_test::TestServer;
//! use cove_test::access_matrix::{self, McpTransport};
//!
//! # async fn example() {
//! let server = TestServer::start().await;
//! let world = access_matrix::World::build(&server).await;
//! let report = access_matrix::check(&world, &mut McpTransport::new(&server)).await;
//! assert!(report.checked > 0);
//! # }
//! ```

use std::collections::HashMap;
use std::future::Future;

use base64ct::Encoding as _;

use cove_core::collaborators::{self, AddCollaborator, RemoveCollaborator, Role};
use cove_core::instance::{self, UpdateInstanceSettings};
use cove_core::orgs::{self, CreateOrganization, OrgVisibility};
use cove_core::repos::{
    self, CreateRepository, RepoAccess, RepoRef, RepositoryQuery, UpdateRepository, Visibility,
};
use cove_core::teams::{self, CreateTeam, TeamMemberInput, TeamRepositoryInput, TeamUnits, UnitAccess};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Ctx, Error, PageRequest, RepoId, Scopes, UserId};
use serde_json::{Value, json};

use crate::{McpClient, TestServer};

/// The visibilities, in the order of the cells of a [`Row`].
pub const VISIBILITIES: [Visibility; 3] = [Visibility::Public, Visibility::Internal, Visibility::Private];

/// The person acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Persona {
    /// Not signed in.
    Anonymous,
    /// An administrator of the instance.
    Admin,
    /// The owner of the users' repositories (no part of the organizations).
    Owner,
    /// An owner of the organizations (no part of the users' repositories).
    OrgOwner,
    /// A collaborator of the repositories with this role.
    Collaborator(Role),
    /// A signed-in user without a role in the repositories.
    Other,
    /// In the team `readers` of each organization: read, every repository (E05.11).
    TeamReader,
    /// In the team `writers` of each organization: write, a list with the matrix's repositories.
    TeamWriter,
    /// In both `readers` and `writers`: several teams with different roles, the highest wins.
    TeamMulti,
    /// In the team `admins` of each organization: admin, every repository.
    TeamAdmin,
    /// In the team `triage` of each organization: write to the issues only, every repository. Reading a
    /// repository is reading its code, so a private one is refused (it is known through its issues).
    TeamIssues,
}

/// A team the matrix makes in each organization: name, role, units (`None`: every unit at the role),
/// every repository (else a list with the matrix's repositories), and the personas in it.
type TeamSpec = (&'static str, Role, Option<TeamUnits>, bool, &'static [Persona]);

/// The teams of each organization.
const TEAMS: [TeamSpec; 4] = [
    (
        "readers",
        Role::Read,
        None,
        true,
        &[Persona::TeamReader, Persona::TeamMulti],
    ),
    (
        "writers",
        Role::Write,
        None,
        false,
        &[Persona::TeamWriter, Persona::TeamMulti],
    ),
    ("admins", Role::Admin, None, true, &[Persona::TeamAdmin]),
    (
        "triage",
        Role::Write,
        Some(TeamUnits {
            code: UnitAccess::None,
            issues: UnitAccess::Write,
            pull_requests: UnitAccess::None,
            releases: UnitAccess::None,
            wiki: UnitAccess::None,
        }),
        true,
        &[Persona::TeamIssues],
    ),
];

/// Which repositories a token is restricted to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Restriction {
    /// None.
    None,
    /// The users' repositories of the matrix ([`OwnerGroup::User`]).
    Targets,
    /// Another repository of the owner.
    Elsewhere,
}

/// How a persona acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Credential {
    /// As the user themself: a session (a token with every scope where a transport knows only tokens).
    User,
    /// An access token.
    Token {
        /// The scopes, as `Scopes::parse` reads them.
        scopes: &'static str,
        /// Read-only.
        read_only: bool,
        /// The repository restriction.
        restriction: Restriction,
    },
}

/// A row's actor: a persona with a credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Who {
    /// The person.
    pub persona: Persona,
    /// How they act.
    pub credential: Credential,
}

/// What is done with a repository; the characters of a cell, in this order ([`ACTIONS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// Get it (code, read): the permission shown.
    Read,
    /// List the owner's repositories by its name: listed or not.
    List,
    /// Change its description (settings, write).
    UpdateSettings,
    /// Delete it (settings, write).
    Delete,
    /// List its collaborators (settings, read).
    ListCollaborators,
    /// Add a collaborator (settings, write).
    AddCollaborator,
    /// Fetch over git (code, read): the repositories' history.
    Fetch,
    /// Push a new branch over git (code, write).
    Push,
}

/// The actions, in the order of the characters of a cell.
pub const ACTIONS: [Action; 8] = [
    Action::Read,
    Action::List,
    Action::UpdateSettings,
    Action::Delete,
    Action::ListCollaborators,
    Action::AddCollaborator,
    Action::Fetch,
    Action::Push,
];

/// Who owns the repositories of a [`Row`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OwnerGroup {
    /// The user [`Persona::Owner`].
    User,
    /// A public organization owned by [`Persona::OrgOwner`].
    Organization,
    /// A private organization owned by [`Persona::OrgOwner`]: it hides its repositories from everyone
    /// but its members, the administrators and the collaborators.
    PrivateOrganization,
}

/// The owner groups, each with every visibility.
pub const OWNER_GROUPS: [OwnerGroup; 3] = [
    OwnerGroup::User,
    OwnerGroup::Organization,
    OwnerGroup::PrivateOrganization,
];

/// A row of the table: who, on whose repositories, and per visibility ([`VISIBILITIES`]) one character per action ([`ACTIONS`]):
/// `R`, `W`, `A` read with that permission; `Y` listed or done; `-` not listed; `N` not found, `F`
/// forbidden, `U` unauthenticated. With "require sign-in" anonymous actors get `U` everywhere and
/// nothing else changes.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    /// Who acts.
    pub who: Who,
    /// Whose repositories.
    pub owner: OwnerGroup,
    /// The cells: public, internal, private.
    pub cells: [&'static str; 3],
}

/// The expected outcomes.
pub fn table() -> Vec<Row> {
    use Persona::{
        Admin, Anonymous, Collaborator, OrgOwner, Other, Owner, TeamAdmin, TeamIssues, TeamMulti, TeamReader,
        TeamWriter,
    };
    const ALL: &str = "AYYYYYYY";
    const READER: &str = "RYFFFFYF";
    const WRITER: &str = "WYFFFFYY";
    // An admin's read token: reads the settings (the collaborators) too, changes nothing.
    const ADMIN_READER: &str = "RYFFYFYF";
    // A token without `read:repository` (`F`) or restricted to other repositories (`N`) gets nothing of a
    // public repository, over git too: the git transport sends its credentials up front (see
    // `GitHttpTransport`), so the server decides for the token, not for an anonymous visitor.
    const PUBLIC_CODE_FF: &str = "FFFFFFFF";
    const PUBLIC_CODE_NN: &str = "N-NNNNNN";
    const HIDDEN: &str = "N-NNNNNN";
    // Git over HTTP asks anonymous clients to sign in instead of hiding a repository.
    const ANON_HIDDEN: &str = "N-NNNNUU";
    let user = |persona| Who {
        persona,
        credential: Credential::User,
    };
    let token = |persona, scopes, read_only, restriction| Who {
        persona,
        credential: Credential::Token {
            scopes,
            read_only,
            restriction,
        },
    };
    let row = |who, public, internal, private| Row {
        who,
        owner: OwnerGroup::User,
        cells: [public, internal, private],
    };
    let org = |who, public, internal, private| Row {
        who,
        owner: OwnerGroup::Organization,
        cells: [public, internal, private],
    };
    let private_org = |who, cells| Row {
        who,
        owner: OwnerGroup::PrivateOrganization,
        cells: [cells; 3],
    };
    let none = Restriction::None;
    let mut rows = vec![
        row(user(Anonymous), "RYUUUUYU", ANON_HIDDEN, ANON_HIDDEN),
        row(user(Admin), ALL, ALL, ALL),
        row(user(Owner), ALL, ALL, ALL),
        row(user(Collaborator(Role::Read)), READER, READER, READER),
        row(user(Collaborator(Role::Write)), WRITER, WRITER, WRITER),
        row(user(Collaborator(Role::Admin)), ALL, ALL, ALL),
        row(user(Other), READER, READER, HIDDEN),
        row(token(Owner, "all", false, none), ALL, ALL, ALL),
        row(
            token(Owner, "read:repository", false, none),
            ADMIN_READER,
            ADMIN_READER,
            ADMIN_READER,
        ),
        row(
            token(Owner, "write:repository", true, none),
            ADMIN_READER,
            ADMIN_READER,
            ADMIN_READER,
        ),
        row(
            token(Owner, "write:issue", false, none),
            PUBLIC_CODE_FF,
            "NFNNNNNN",
            "NFNNNNNN",
        ),
        row(token(Owner, "all", false, Restriction::Targets), ALL, ALL, ALL),
        row(
            token(Owner, "all", false, Restriction::Elsewhere),
            PUBLIC_CODE_NN,
            HIDDEN,
            HIDDEN,
        ),
        row(
            token(Collaborator(Role::Read), "all", false, Restriction::Targets),
            READER,
            READER,
            READER,
        ),
        row(
            token(Collaborator(Role::Write), "write:repository", false, none),
            WRITER,
            WRITER,
            WRITER,
        ),
        row(
            token(Collaborator(Role::Admin), "read:repository", false, none),
            ADMIN_READER,
            ADMIN_READER,
            ADMIN_READER,
        ),
        row(token(Other, "all", false, none), READER, READER, HIDDEN),
        row(
            token(Admin, "write:admin", false, none),
            PUBLIC_CODE_FF,
            "NFNNNNNN",
            "NFNNNNNN",
        ),
        row(user(OrgOwner), READER, READER, HIDDEN),
    ];
    // Repositories of a public organization: its owners administer them, the rest as for a user's.
    rows.extend([
        org(user(Anonymous), "RYUUUUYU", ANON_HIDDEN, ANON_HIDDEN),
        org(user(Admin), ALL, ALL, ALL),
        org(user(OrgOwner), ALL, ALL, ALL),
        org(
            token(OrgOwner, "read:repository", false, none),
            ADMIN_READER,
            ADMIN_READER,
            ADMIN_READER,
        ),
        org(user(Collaborator(Role::Read)), READER, READER, READER),
        org(user(Collaborator(Role::Write)), WRITER, WRITER, WRITER),
        org(user(Collaborator(Role::Admin)), ALL, ALL, ALL),
        org(user(Owner), READER, READER, HIDDEN),
        org(user(Other), READER, READER, HIDDEN),
    ]);
    // Repositories of a private organization: hidden from all but its owners, the administrators and
    // the collaborators, whatever their own visibility.
    rows.extend([
        private_org(user(Anonymous), ANON_HIDDEN),
        private_org(user(Admin), ALL),
        private_org(user(OrgOwner), ALL),
        private_org(token(OrgOwner, "all", false, none), ALL),
        private_org(user(Collaborator(Role::Read)), READER),
        private_org(user(Collaborator(Role::Write)), WRITER),
        private_org(user(Collaborator(Role::Admin)), ALL),
        private_org(user(Owner), HIDDEN),
        private_org(user(Other), HIDDEN),
        private_org(token(Other, "all", false, none), HIDDEN),
    ]);
    // Team-granted access (E05.11), the same in both organizations: their members see a private
    // organization's repositories as its members do.
    // Write to the issues only: a private repository is known, its code refused.
    const ISSUES_ONLY: &str = "F-FFFFFF";
    for group in [OwnerGroup::Organization, OwnerGroup::PrivateOrganization] {
        let team_row = |who, public, internal, private| Row {
            who,
            owner: group,
            cells: [public, internal, private],
        };
        rows.extend([
            team_row(user(TeamReader), READER, READER, READER),
            team_row(user(TeamWriter), WRITER, WRITER, WRITER),
            team_row(user(TeamMulti), WRITER, WRITER, WRITER),
            team_row(user(TeamAdmin), ALL, ALL, ALL),
            team_row(user(TeamIssues), READER, READER, ISSUES_ONLY),
            team_row(
                token(TeamAdmin, "read:repository", false, none),
                ADMIN_READER,
                ADMIN_READER,
                ADMIN_READER,
            ),
            team_row(
                token(TeamMulti, "read:repository", false, none),
                READER,
                READER,
                READER,
            ),
        ]);
    }
    // Teams grant nothing outside their organization.
    rows.push(row(user(TeamMulti), READER, READER, HIDDEN));
    rows
}

/// A repository of the matrix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The id.
    pub id: RepoId,
    /// The owner's name.
    pub owner: String,
    /// The repository's name.
    pub name: String,
    /// Its visibility.
    pub visibility: Visibility,
    /// Who owns it.
    pub group: OwnerGroup,
}

impl Target {
    /// `owner/name`.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

/// What a transport needs to act as a [`Who`].
#[derive(Clone, Copy, Debug)]
pub enum Credentials<'a> {
    /// Not signed in.
    Anonymous,
    /// The user themself: their id, and a token with every scope for transports that know only tokens.
    User {
        /// The user.
        id: UserId,
        /// A token of the user with the scope `all`.
        token: &'a str,
    },
    /// An access token.
    Token(&'a str),
}

/// The users, repositories, collaborators and tokens of the matrix, made through the services.
pub struct World {
    ctx: Ctx,
    users: HashMap<Persona, UserId>,
    user_tokens: HashMap<Persona, String>,
    tokens: HashMap<Who, String>,
    newcomer: UserId,
    targets: Vec<Target>,
    /// Copies to delete, per row, visibility and "require sign-in".
    copies: HashMap<(Who, OwnerGroup, Visibility, bool), Target>,
}

/// The owner's name.
const OWNER: &str = "owner";
/// The public organization's name.
const ORG: &str = "acme";
/// The private organization's name.
const PRIVATE_ORG: &str = "secretorg";

impl OwnerGroup {
    /// The name of the owner.
    fn owner_name(self) -> &'static str {
        match self {
            OwnerGroup::User => OWNER,
            OwnerGroup::Organization => ORG,
            OwnerGroup::PrivateOrganization => PRIVATE_ORG,
        }
    }
}
/// The user added by [`Action::AddCollaborator`] (and removed again).
const NEWCOMER: &str = "newcomer";

impl World {
    /// Makes the users, repositories, collaborators and tokens through the services of `server`.
    pub async fn build(server: &TestServer) -> World {
        let ctx = server.services().clone();
        let system = Actor::System;
        let mut users = HashMap::new();
        for (persona, name, is_admin) in [
            (Persona::Admin, "root", true),
            (Persona::Owner, OWNER, false),
            (Persona::OrgOwner, "orgowner", false),
            (Persona::Collaborator(Role::Read), "reader", false),
            (Persona::Collaborator(Role::Write), "writer", false),
            (Persona::Collaborator(Role::Admin), "maintainer", false),
            (Persona::Other, "outsider", false),
            (Persona::TeamReader, "teamreader", false),
            (Persona::TeamWriter, "teamwriter", false),
            (Persona::TeamMulti, "teammulti", false),
            (Persona::TeamAdmin, "teamadmin", false),
            (Persona::TeamIssues, "teamissues", false),
        ] {
            users.insert(persona, create_user(&ctx, name, is_admin).await);
        }
        let newcomer = create_user(&ctx, NEWCOMER, false).await;
        for (name, visibility) in [
            (ORG, OrgVisibility::Public),
            (PRIVATE_ORG, OrgVisibility::Private),
        ] {
            let input = CreateOrganization {
                owner: Some(users[&Persona::OrgOwner].into()),
                name: name.to_owned(),
                visibility,
                ..Default::default()
            };
            orgs::create_organization(&ctx, &system, input)
                .await
                .expect("create an organization");
        }

        // The targets, a copy per expected deletion, and a repository the restricted tokens may not see.
        let mut targets = Vec::new();
        for group in OWNER_GROUPS {
            for visibility in VISIBILITIES {
                let name = format!("{visibility:?}").to_lowercase();
                targets.push(create_repo(&ctx, group, &name, visibility).await);
            }
        }
        let mut copies = HashMap::new();
        let delete = ACTIONS
            .iter()
            .position(|action| *action == Action::Delete)
            .unwrap_or_default();
        for (n, row) in table().into_iter().enumerate() {
            for (cells, visibility) in row.cells.into_iter().zip(VISIBILITIES) {
                for require_sign_in in [false, true] {
                    let anonymous = require_sign_in && row.who.persona == Persona::Anonymous;
                    if cells.as_bytes()[delete] == b'Y' && !anonymous {
                        let name = format!("delete-{n}-{visibility:?}-{require_sign_in}").to_lowercase();
                        let copy = create_repo(&ctx, row.owner, &name, visibility).await;
                        copies.insert((row.who, row.owner, visibility, require_sign_in), copy);
                    }
                }
            }
        }
        let elsewhere = create_repo(&ctx, OwnerGroup::User, "elsewhere", Visibility::Private).await;
        for org in [ORG, PRIVATE_ORG] {
            for (name, role, units, includes_all, members) in TEAMS {
                let mut input = CreateTeam::new(org, name, role);
                input.units = units;
                input.includes_all_repositories = includes_all;
                let team = teams::create_team(&ctx, &system, input)
                    .await
                    .expect("create a team")
                    .id;
                for persona in members {
                    let input = TeamMemberInput {
                        team: team.into(),
                        user: users[persona].into(),
                    };
                    teams::add_team_member(&ctx, &system, input)
                        .await
                        .expect("add a team member");
                }
                if includes_all {
                    continue;
                }
                let listed = targets
                    .iter()
                    .chain(copies.values())
                    .filter(|target| target.owner == org);
                for target in listed {
                    let input = TeamRepositoryInput {
                        team: team.into(),
                        repo: target.id.into(),
                    };
                    teams::add_team_repository(&ctx, &system, input)
                        .await
                        .expect("add a team repository");
                }
            }
        }
        for target in targets.iter().chain(copies.values()) {
            for role in [Role::Read, Role::Write, Role::Admin] {
                let input = AddCollaborator {
                    repo: target.id.into(),
                    user: users[&Persona::Collaborator(role)].into(),
                    role,
                };
                collaborators::add_collaborator(&ctx, &system, input)
                    .await
                    .expect("add a collaborator");
            }
        }

        // A token with every scope per user, and the tokens of the rows.
        let mut user_tokens = HashMap::new();
        for (persona, user) in &users {
            let secret = create_token(&ctx, *user, "session", "all", false, None).await;
            user_tokens.insert(*persona, secret);
        }
        // Tokens restricted to the targets act on the users' repositories only.
        let all_targets: Vec<RepoId> = targets
            .iter()
            .chain(copies.values())
            .filter(|target| target.group == OwnerGroup::User)
            .map(|target| target.id)
            .collect();
        let mut tokens = HashMap::new();
        for (n, row) in table().into_iter().enumerate() {
            let Credential::Token {
                scopes,
                read_only,
                restriction,
            } = row.who.credential
            else {
                continue;
            };
            if tokens.contains_key(&row.who) {
                // The same token acts on the repositories of several owner groups.
                continue;
            }
            let repositories = match restriction {
                Restriction::None => None,
                Restriction::Targets => Some(all_targets.clone()),
                Restriction::Elsewhere => Some(vec![elsewhere.id]),
            };
            let user = users[&row.who.persona];
            let secret = create_token(&ctx, user, &format!("row-{n}"), scopes, read_only, repositories).await;
            tokens.insert(row.who, secret);
        }
        World {
            ctx,
            users,
            user_tokens,
            tokens,
            newcomer,
            targets,
            copies,
        }
    }

    /// The service context.
    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// How `who` acts.
    pub fn credentials(&self, who: &Who) -> Credentials<'_> {
        match (who.persona, who.credential) {
            (Persona::Anonymous, _) => Credentials::Anonymous,
            (persona, Credential::User) => Credentials::User {
                id: self.users[&persona],
                token: &self.user_tokens[&persona],
            },
            (_, Credential::Token { .. }) => Credentials::Token(&self.tokens[who]),
        }
    }

    /// The user [`Action::AddCollaborator`] adds.
    pub fn newcomer(&self) -> (UserId, &'static str) {
        (self.newcomer, NEWCOMER)
    }

    /// The user's repository of `visibility`.
    pub fn target(&self, visibility: Visibility) -> &Target {
        self.target_of(OwnerGroup::User, visibility)
    }

    /// The repository of `visibility` owned by `group`.
    pub fn target_of(&self, group: OwnerGroup, visibility: Visibility) -> &Target {
        self.targets
            .iter()
            .find(|target| target.group == group && target.visibility == visibility)
            .expect("a target per owner group and visibility")
    }

    /// Turns "require sign-in" on or off.
    pub async fn set_require_sign_in(&self, on: bool) {
        let input = UpdateInstanceSettings {
            require_sign_in: Some(on),
            ..Default::default()
        };
        instance::update_instance_settings(&self.ctx, &Actor::System, input)
            .await
            .expect("change require sign-in");
    }

    /// Takes the newcomer out of `target` again after a successful [`Action::AddCollaborator`].
    async fn remove_newcomer(&self, target: &Target) {
        let input = RemoveCollaborator {
            repo: target.id.into(),
            user: self.newcomer.into(),
        };
        collaborators::remove_collaborator(&self.ctx, &Actor::System, input)
            .await
            .expect("remove the newcomer");
    }
}

async fn create_user(ctx: &Ctx, name: &str, is_admin: bool) -> UserId {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.org"),
        is_admin,
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input)
        .await
        .expect("create a user")
        .id
}

async fn create_repo(ctx: &Ctx, group: OwnerGroup, name: &str, visibility: Visibility) -> Target {
    let owner = group.owner_name();
    let input = CreateRepository {
        owner: Some(UserRef::Name(owner.to_owned())),
        name: name.to_owned(),
        visibility,
        ..Default::default()
    };
    let repo = repos::create_repository(ctx, &Actor::System, input)
        .await
        .expect("create a repository");
    Target {
        id: repo.id,
        owner: owner.to_owned(),
        name: repo.name,
        visibility,
        group,
    }
}

async fn create_token(
    ctx: &Ctx,
    user: UserId,
    name: &str,
    scopes: &str,
    read_only: bool,
    repositories: Option<Vec<RepoId>>,
) -> String {
    let input = CreateToken {
        user: Some(user.into()),
        name: name.to_owned(),
        scopes: Scopes::parse(scopes).expect("scopes"),
        read_only,
        repositories,
        ..Default::default()
    };
    let created = tokens::create_token(ctx, &Actor::System, input)
        .await
        .expect("create a token");
    created.secret.expose().to_owned()
}

/// A refusal, by the service error it stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `not_found`.
    NotFound,
    /// `forbidden`.
    Forbidden,
    /// `unauthenticated`.
    Unauthenticated,
}

impl Refusal {
    /// The refusal of an error code (`not_found`, ...), `None` for any other code.
    pub fn from_code(code: &str) -> Option<Refusal> {
        match code {
            "not_found" => Some(Refusal::NotFound),
            "forbidden" => Some(Refusal::Forbidden),
            "unauthenticated" => Some(Refusal::Unauthenticated),
            _ => None,
        }
    }

    fn letter(self) -> char {
        match self {
            Refusal::NotFound => 'N',
            Refusal::Forbidden => 'F',
            Refusal::Unauthenticated => 'U',
        }
    }
}

/// What a transport saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Read, with the permission shown.
    Read(RepoAccess),
    /// The list showed the repository (`true`) or not.
    Listed(bool),
    /// Done.
    Done,
    /// Refused.
    Refused(Refusal),
    /// Not offered to this caller (an MCP tool hidden by the token's scopes): counts as any refusal.
    Unavailable,
    /// Anything else (an unexpected error code, a malformed answer).
    Failed(String),
}

impl Outcome {
    /// The outcome of a service error.
    pub fn of_error(error: &Error) -> Outcome {
        match Refusal::from_code(error.code()) {
            Some(refusal) => Outcome::Refused(refusal),
            None => Outcome::Failed(format!("{error:?}")),
        }
    }

    /// Whether this outcome is what the character `expected` of a [`Row`] says.
    pub fn matches(&self, expected: char) -> bool {
        match self {
            Outcome::Read(level) => {
                let letter = match level {
                    RepoAccess::Read => 'R',
                    RepoAccess::Write => 'W',
                    RepoAccess::Admin => 'A',
                };
                letter == expected
            }
            Outcome::Listed(listed) => expected == if *listed { 'Y' } else { '-' },
            Outcome::Done => expected == 'Y',
            Outcome::Refused(refusal) => refusal.letter() == expected,
            Outcome::Unavailable => matches!(expected, 'N' | 'F' | 'U'),
            Outcome::Failed(_) => false,
        }
    }
}

/// A way to act on the forge: the services, MCP, the web UI, REST, git transports.
pub trait Transport {
    /// Its name, for failure messages.
    fn name(&self) -> &'static str;

    /// Forgets what it holds for the callers (connections): "require sign-in" changed.
    fn reset(&mut self) -> impl Future<Output = ()>;

    /// Performs `action` on `target` as `who` (credentials from `world`); `None` when the transport
    /// has no way to perform the action yet.
    fn perform(
        &mut self,
        world: &World,
        who: &Who,
        action: Action,
        target: &Target,
    ) -> impl Future<Output = Option<Outcome>>;
}

/// What [`check`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// Cells compared.
    pub checked: usize,
    /// Cells the transport cannot perform yet.
    pub skipped: usize,
}

/// Runs every cell of [`table`] over `transport`, without and with "require sign-in"; panics with
/// every cell whose outcome differs from the table.
pub async fn check<T: Transport>(world: &World, transport: &mut T) -> Report {
    let mut mismatches = Vec::new();
    let mut report = Report {
        checked: 0,
        skipped: 0,
    };
    for require_sign_in in [false, true] {
        world.set_require_sign_in(require_sign_in).await;
        transport.reset().await;
        for row in table() {
            let anonymous = require_sign_in && row.who.persona == Persona::Anonymous;
            for (cells, visibility) in row.cells.into_iter().zip(VISIBILITIES) {
                for (action, expected) in ACTIONS.into_iter().zip(cells.chars()) {
                    let expected = if anonymous { 'U' } else { expected };
                    let copy = world
                        .copies
                        .get(&(row.who, row.owner, visibility, require_sign_in));
                    let target = match copy {
                        Some(copy) if action == Action::Delete && expected == 'Y' => copy,
                        _ => world.target_of(row.owner, visibility),
                    };
                    let Some(outcome) = transport.perform(world, &row.who, action, target).await else {
                        report.skipped += 1;
                        continue;
                    };
                    report.checked += 1;
                    if action == Action::AddCollaborator && outcome == Outcome::Done {
                        world.remove_newcomer(target).await;
                    }
                    if !outcome.matches(expected) {
                        mismatches.push(format!(
                            "{:?} {:?} on {:?} {visibility:?} {action:?} (sign-in {require_sign_in}): expected {expected}, got {outcome:?}",
                            row.who.persona, row.who.credential, row.owner
                        ));
                    }
                }
            }
        }
    }
    world.set_require_sign_in(false).await;
    transport.reset().await;
    assert!(
        mismatches.is_empty(),
        "the access matrix over {} has {} wrong cells:\n{}",
        transport.name(),
        mismatches.len(),
        mismatches.join("\n")
    );
    report
}

/// The services of `cove-core`, called directly: the reference transport.
#[derive(Debug, Default)]
pub struct ServiceTransport;

impl ServiceTransport {
    async fn actor(world: &World, who: &Who) -> Result<Actor, Error> {
        match world.credentials(who) {
            Credentials::Anonymous => Ok(Actor::Anonymous),
            Credentials::User { id, .. } => users::user_actor(world.ctx(), &Actor::System, id.into()).await,
            Credentials::Token(secret) => tokens::authenticate_token(world.ctx(), secret).await,
        }
    }
}

impl Transport for ServiceTransport {
    fn name(&self) -> &'static str {
        "the services"
    }

    async fn reset(&mut self) {}

    async fn perform(
        &mut self,
        world: &World,
        who: &Who,
        action: Action,
        target: &Target,
    ) -> Option<Outcome> {
        if matches!(action, Action::Fetch | Action::Push) {
            return None;
        }
        let ctx = world.ctx();
        let actor = match Self::actor(world, who).await {
            Ok(actor) => actor,
            Err(error) => return Some(Outcome::of_error(&error)),
        };
        let repo = RepoRef::Id(target.id);
        let result = match action {
            Action::Read => repos::get_repository(ctx, &actor, repo)
                .await
                .map(|repo| Outcome::Read(repo.permission)),
            Action::List => {
                let query = RepositoryQuery {
                    owner: Some(target.owner.clone()),
                    name_prefix: Some(target.name.clone()),
                    ..Default::default()
                };
                repos::list_repositories(ctx, &actor, query, PageRequest::first().with_limit(100))
                    .await
                    .map(|page| Outcome::Listed(page.items.iter().any(|item| item.id == target.id)))
            }
            Action::UpdateSettings => {
                let mut change = UpdateRepository::of(target.id);
                change.description = Some(format!("changed by {:?}", who.persona));
                repos::update_repository(ctx, &actor, change)
                    .await
                    .map(|_| Outcome::Done)
            }
            Action::Delete => repos::delete_repository(ctx, &actor, repo)
                .await
                .map(|()| Outcome::Done),
            Action::ListCollaborators => {
                collaborators::list_collaborators(ctx, &actor, repo, PageRequest::first())
                    .await
                    .map(|_| Outcome::Done)
            }
            Action::Fetch | Action::Push => unreachable!("answered with `None` above"),
            Action::AddCollaborator => {
                let input = AddCollaborator {
                    repo,
                    user: world.newcomer().0.into(),
                    role: Role::Read,
                };
                collaborators::add_collaborator(ctx, &actor, input)
                    .await
                    .map(|_| Outcome::Done)
            }
        };
        Some(result.unwrap_or_else(|error| Outcome::of_error(&error)))
    }
}

/// The MCP endpoint (`/mcp?toolsets=all`), one connection per row; users act through a token with every
/// scope. The collaborator actions go through the tools of the `access` toolset.
pub struct McpTransport {
    url: String,
    clients: HashMap<Who, Result<McpClient, String>>,
}

impl McpTransport {
    /// The transport of `server`'s MCP endpoint.
    pub fn new(server: &TestServer) -> McpTransport {
        McpTransport {
            url: server.url("/mcp?toolsets=all"),
            clients: HashMap::new(),
        }
    }

    /// Calls `tool` as `who`: its structured result or the outcome of its refusal.
    async fn call(
        &mut self,
        world: &World,
        who: &Who,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, Outcome> {
        if !self.clients.contains_key(who) {
            let token = match world.credentials(who) {
                Credentials::Anonymous => None,
                Credentials::User { token, .. } | Credentials::Token(token) => Some(token),
            };
            let client = McpClient::try_connect(&self.url, token).await;
            self.clients.insert(*who, client);
        }
        let client = match &self.clients[who] {
            Ok(client) => client,
            // The endpoint refuses anonymous connections while the instance requires signing in.
            Err(_) if who.persona == Persona::Anonymous => {
                return Err(Outcome::Refused(Refusal::Unauthenticated));
            }
            Err(error) => return Err(Outcome::Failed(format!("cannot connect: {error}"))),
        };
        match client.try_call_raw(tool, arguments).await {
            // A tool the token's scopes do not allow: unknown to the list, or refused with 403
            // `insufficient_scope` (the step-up challenge of the MCP authorization specification).
            Err(error)
                if error.to_string().contains("unknown tool")
                    || error.to_string().contains("Insufficient scope") =>
            {
                Err(Outcome::Unavailable)
            }
            Err(error) => Err(Outcome::Failed(error.to_string())),
            Ok(result) if result.is_error == Some(true) => {
                let error = crate::mcp::error_of(&result);
                let code = error["code"].as_str().unwrap_or_default();
                Err(match Refusal::from_code(code) {
                    Some(refusal) => Outcome::Refused(refusal),
                    None => Outcome::Failed(error.to_string()),
                })
            }
            Ok(result) => Ok(result.structured_content.unwrap_or_default()),
        }
    }
}

impl Transport for McpTransport {
    fn name(&self) -> &'static str {
        "MCP"
    }

    async fn reset(&mut self) {
        for (_, client) in self.clients.drain() {
            if let Ok(client) = client {
                client.close().await;
            }
        }
    }

    async fn perform(
        &mut self,
        world: &World,
        who: &Who,
        action: Action,
        target: &Target,
    ) -> Option<Outcome> {
        let id = target.id.get();
        let (tool, arguments) = match action {
            Action::Fetch | Action::Push => return None,
            Action::Read => ("get_repository", json!({ "repository": id })),
            Action::List => (
                "list_repositories",
                json!({ "owner": target.owner, "name_prefix": target.name, "limit": 100 }),
            ),
            Action::UpdateSettings => (
                "update_repository",
                json!({ "repository": id, "description": format!("changed by {:?}", who.persona) }),
            ),
            Action::Delete => (
                "delete_repository",
                json!({ "repository": id, "confirm": target.full_name() }),
            ),
            Action::ListCollaborators => ("list_collaborators", json!({ "repository": id })),
            Action::AddCollaborator => (
                "add_collaborator",
                json!({ "repository": id, "user": world.newcomer().1, "role": "read" }),
            ),
        };
        let result = match self.call(world, who, tool, arguments).await {
            Ok(result) => result,
            Err(outcome) => return Some(outcome),
        };
        Some(match action {
            Action::Read => match result["permission"].as_str() {
                Some("read") => Outcome::Read(RepoAccess::Read),
                Some("write") => Outcome::Read(RepoAccess::Write),
                Some("admin") => Outcome::Read(RepoAccess::Admin),
                _ => Outcome::Failed(format!("no permission in {result}")),
            },
            Action::List => {
                let items = result["items"].as_array().cloned().unwrap_or_default();
                Outcome::Listed(items.iter().any(|item| item["id"] == json!(id)))
            }
            _ => Outcome::Done,
        })
    }
}

/// Git over smart HTTP, with the real `git` client: [`Action::Fetch`] is `git ls-remote` (the
/// advertisement and, with protocol v2, the `ls-refs` request), [`Action::Push`] creates a new branch with
/// `git push`. Credentials go into the URL (`x-access-token` and the token); an anonymous caller sends
/// none. The outcome comes from the HTTP status the client reports: 401 `U`, 403 `F`, 404 `N`. Every
/// other action is `None`.
///
/// It runs the client blocking inside the test's runtime, so the test must use the multi-threaded one
/// (`#[tokio::test(flavor = "multi_thread")]`).
pub struct GitHttpTransport {
    git: crate::GitClient,
    base: String,
    local: std::path::PathBuf,
    pushes: usize,
}

impl GitHttpTransport {
    /// The transport of `server`'s git endpoints; `None` (after a notice) when `git` is not installed.
    pub fn new(server: &TestServer) -> Option<GitHttpTransport> {
        let git = crate::GitClient::find()?;
        let work = git.env().work_dir();
        git.run(&work, ["init", "-q", "-b", "main", "matrix"]);
        let local = work.join("matrix");
        std::fs::write(local.join("matrix.txt"), "matrix\n").expect("write a file");
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "matrix"]);
        Some(GitHttpTransport {
            git,
            base: server.base_url(),
            local,
            pushes: 0,
        })
    }

    /// The outcome of a failed client, from the status in its message.
    fn refused(output: &crate::ClientOutput) -> Outcome {
        let text = output.stderr();
        if text.contains("returned error: 401")
            || text.contains("terminal prompts disabled")
            || text.contains("Authentication failed")
        {
            Outcome::Refused(Refusal::Unauthenticated)
        } else if text.contains("returned error: 403") {
            Outcome::Refused(Refusal::Forbidden)
        } else if text.contains("returned error: 404") || text.contains("repository not found") {
            Outcome::Refused(Refusal::NotFound)
        } else {
            Outcome::Failed(text)
        }
    }
}

impl Transport for GitHttpTransport {
    fn name(&self) -> &'static str {
        "git over HTTP"
    }

    async fn reset(&mut self) {}

    async fn perform(
        &mut self,
        world: &World,
        who: &Who,
        action: Action,
        target: &Target,
    ) -> Option<Outcome> {
        if !matches!(action, Action::Fetch | Action::Push) {
            return None;
        }
        // The credentials go in a header sent with the first request. In the URL, git would send them
        // only after a 401, and would read a public repository anonymously, without ever showing the token.
        let header = match world.credentials(who) {
            Credentials::Anonymous => String::new(),
            Credentials::User { token, .. } | Credentials::Token(token) => format!(
                "http.extraHeader=Authorization: Basic {}",
                base64ct::Base64::encode_string(format!("x-access-token:{token}").as_bytes())
            ),
        };
        let url = format!("{}/{}/{}.git", self.base, target.owner, target.name);
        self.pushes += 1;
        let branch = format!("HEAD:refs/heads/matrix-{}", self.pushes);
        let mut args: Vec<&str> = Vec::new();
        if !header.is_empty() {
            args.extend(["-c", header.as_str()]);
        }
        match action {
            Action::Fetch => args.extend(["ls-remote", url.as_str()]),
            _ => args.extend(["push", "-q", url.as_str(), branch.as_str()]),
        }
        let output = tokio::task::block_in_place(|| self.git.output(&self.local, args));
        Some(if output.success() {
            Outcome::Done
        } else {
            Self::refused(&output)
        })
    }
}

/// Git over SSH, with the real `git` client and OpenSSH: [`Action::Fetch`] is `git ls-remote`,
/// [`Action::Push`] creates a new branch with `git push`, like [`GitHttpTransport`]. The caller is a user
/// with an Ed25519 key that the transport makes and adds to the account the first time it is needed (through
/// the key service). SSH knows no anonymous caller and no tokens: those rows are `None` (skipped). The outcome
/// comes from the refusal the server prints: `repository not found` is `N`, `do not have write access` `F`,
/// a refused key `U`.
///
/// It runs the client blocking inside the test's runtime, so the test must use the multi-threaded one.
pub struct GitSshTransport {
    git: crate::GitClient,
    ssh: crate::SshClient,
    addr: std::net::SocketAddr,
    local: std::path::PathBuf,
    pushes: usize,
    keys: HashMap<UserId, crate::ClientKey>,
}

impl GitSshTransport {
    /// The transport of `server`'s SSH endpoint; `None` (after a notice) when `git` or OpenSSH is not
    /// installed.
    pub fn new(server: &TestServer) -> Option<GitSshTransport> {
        let git = crate::GitClient::find()?;
        let ssh = crate::SshClient::find()?;
        let work = git.env().work_dir();
        git.run(&work, ["init", "-q", "-b", "main", "matrix"]);
        let local = work.join("matrix");
        std::fs::write(local.join("matrix.txt"), "matrix\n").expect("write a file");
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "matrix"]);
        Some(GitSshTransport {
            git,
            ssh,
            addr: server.ssh_addr(),
            local,
            pushes: 0,
            keys: HashMap::new(),
        })
    }

    /// The key of `user`, made and registered on first use.
    async fn key_of(&mut self, world: &World, user: UserId) -> crate::ClientKey {
        if let Some(key) = self.keys.get(&user) {
            return key.clone();
        }
        let key = self.ssh.keygen(&format!("user{}", user.get()), "ed25519");
        cove_core::ssh_keys::add_key(
            world.ctx(),
            &Actor::System,
            cove_core::ssh_keys::AddSshKey {
                user: Some(user.into()),
                title: None,
                key: key.public.clone(),
            },
        )
        .await
        .expect("add the key of a matrix user");
        self.keys.insert(user, key.clone());
        key
    }

    /// The outcome of a failed client, from the message the server (or the SSH client) printed.
    fn refused(output: &crate::ClientOutput) -> Outcome {
        let text = output.stderr();
        if text.contains("repository not found") {
            Outcome::Refused(Refusal::NotFound)
        } else if text.contains("do not have write access") || text.contains("access denied") {
            Outcome::Refused(Refusal::Forbidden)
        } else if text.contains("Permission denied") {
            Outcome::Refused(Refusal::Unauthenticated)
        } else {
            Outcome::Failed(text)
        }
    }
}

impl Transport for GitSshTransport {
    fn name(&self) -> &'static str {
        "git over SSH"
    }

    async fn reset(&mut self) {}

    async fn perform(
        &mut self,
        world: &World,
        who: &Who,
        action: Action,
        target: &Target,
    ) -> Option<Outcome> {
        if !matches!(action, Action::Fetch | Action::Push) {
            return None;
        }
        // Only users with their own key: no anonymous callers and no tokens over SSH.
        let Credentials::User { id, .. } = world.credentials(who) else {
            return None;
        };
        let key = self.key_of(world, id).await;
        let url = format!("ssh://git@{}/{}/{}.git", self.addr, target.owner, target.name);
        self.pushes += 1;
        let branch = format!("HEAD:refs/heads/matrix-{}", self.pushes);
        let mut command = self
            .git
            .command(&self.local)
            .env("GIT_SSH_COMMAND", self.ssh.git_ssh_command(&key));
        command = match action {
            Action::Fetch => command.args(["ls-remote", url.as_str()]),
            _ => command.args(["push", "-q", url.as_str(), branch.as_str()]),
        };
        let output = tokio::task::block_in_place(|| command.output());
        Some(if output.success() {
            Outcome::Done
        } else {
            Self::refused(&output)
        })
    }
}
