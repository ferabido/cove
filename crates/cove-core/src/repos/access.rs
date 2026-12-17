//! Access to repositories (E05.3, E05.4): the only place that decides who may do what with a repository,
//! and who may create repositories or empty the trash. Every function of the repository and collaborator
//! services calls it (a test scans them, see `tests/repos_access.rs`), and the git transports (M03, M08)
//! will too.
//!
//! # The model
//!
//! An actor has one **level** on a repository ([`RepoAccess`]: read < write < admin, or none). It comes
//! from the highest of:
//!
//! | Source | Level |
//! |---|---|
//! | `System`, an administrator of the instance, the owner, an owner of the owning organization (E05.10) | admin |
//! | a collaborator ([`Role`] read, write or admin) | the role |
//! | a team of the owning organization that covers the repository (E05.11, [`TeamGrant`]) | admin for admin teams (and the owners team); else, **per unit**, the team's access to that unit (read or write) |
//! | the [`Visibility`]: `public` for everyone (anonymous visitors only while the instance does not require signing in), `internal` for every signed-in user | read |
//!
//! A `private` repository gives nothing by its visibility. Neither does any repository of an **owner the
//! actor may not see** ([`OrgVisibility`], Gitea's `HasOrgOrUserVisible`): a `limited` organization's
//! repositories count as `internal` at most (never for anonymous visitors), a `private` organization's as
//! `private` for everyone but its members (those in one of its teams). Grants (collaborators, teams,
//! ownership) are not affected. Users are always `public` owners for now.
//!
//! The level is taken **per unit**: a team may give write access to the issues of a repository and
//! nothing else, so its member reads and writes the issues while the code counts for them as for anyone
//! else (seeing a repository, and listing it, is reading its code).
//!
//! What a level allows is decided per **unit**
//! ([`Unit`]) by one table, [`RepoAccess::allows`]:
//!
//! | Level | code, issues, pull requests, releases, wiki | settings |
//! |---|---|---|
//! | read | read | none |
//! | write | read and write | none |
//! | admin | read and write | read and write |
//!
//! A token limits its user's access per unit through the scope category of the unit
//! ([`Unit::scope_category`]: `issue` for issues, `repository` for every other unit): a repository outside
//! its restriction gets nothing; the write scope (not read-only) keeps what the user's level allows, the
//! read scope (or a read-only token) only its reading part (an admin's read token reads the settings,
//! writes nothing; the level it shows is read), without either nothing.
//!
//! A **unit switched off** for the repository (the issues, pull requests, releases and wiki units, `repositories.*_enabled`; E05.22)
//! does not exist: every request for it, reading or writing, is `NotFound` for everyone, administrators and
//! `System` included (Gitea answers 404 too). The settings switch it back on.
//!
//! An **archived** repository is read-only on every path: writing to a content unit is refused with the
//! conflict [`codes::REPOSITORY_ARCHIVED`] even for those who may write, while admins still change its
//! settings (and unarchive or delete it).
//!
//! # Refusals
//!
//! So that a repository's existence is never revealed to those who may not see it:
//!
//! | Case | Error |
//! |---|---|
//! | anonymous, the instance requires signing in (whether the repository exists or not) | `Unauthenticated` |
//! | the repository does not exist | `NotFound` |
//! | the unit is switched off | `NotFound` |
//! | no level for the unit, and the repository is not public | `NotFound` (never `Forbidden`) |
//! | a token restricted to other repositories, public or not | `NotFound` |
//! | anonymous, may see it but wants more | `Unauthenticated` |
//! | anyone else who may see it but wants more | `Forbidden` |
//! | allowed, but a content write on an archived repository | `Conflict` [`codes::REPOSITORY_ARCHIVED`] |
//!
//! # The resolver
//!
//! Services decide through a [`Resolver`], made per service call: it loads a repository together with
//! what the acting user holds on it ([`Grants`], in the same query) and keeps those grants for the rest
//! of the call, so a second check of the same repository costs nothing; nothing is kept across calls.
//! Lists show exactly the repositories [`decide`] lets the actor read ([`Wanted::REPOSITORY`]);
//! [`Resolver::listing`] turns the same rules into the SQL filter of the list (a test compares the two
//! for every case).
//!
//! | Other action | Allowed to |
//! |---|---|
//! | Create a repository owned by oneself | every user; a token needs `write:repository`, not read-only and not restricted to repositories |
//! | Create a repository owned by an organization | its owners, members of a team that may create repositories (E05.11), administrators and `System` (tokens as above) |
//! | Create a repository owned by another user | administrators and `System` (tokens as above) |
//! | Accept or decline a transfer to an owner | whoever may create a repository owned by it (the rows above) |
//! | Start a transfer, owner of a repository ([`Authorized::owns`]) | the owner, an owner of the owning organization, administrators and `System`; not admin collaborators (a transfer takes the repository away from its owner); a token as for the settings |
//! | Empty the trash | administrators and `System`; an administrator's token needs `write:admin` |
//! | Add, change and remove collaborators | admins of the repository (writing the settings unit) |
//! | List collaborators | admins of the repository (reading the settings unit: an admin's read token will do) |
//! | Leave a repository (stop being its collaborator) | the collaborator themself, if they may see it; a token needs `write:repository`, not read-only |

use std::collections::HashMap;
use std::sync::Arc;

use cove_store::ids::{RepoId, UserId};
use cove_store::repos::{self as store, RepoGrants, RepoRow, RepoWithGrants, Visible};
use cove_store::{Store, WriteTx};
use serde::{Deserialize, Serialize};

use super::{RepoRef, rules};
use crate::actor::{Access, Actor, Scope, ScopeCategory, UserActor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::orgs::OrgVisibility;

/// What an actor may do with a repository, in increasing order: each level includes the ones before.
/// What each level allows per unit is [`RepoAccess::allows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoAccess {
    /// See it and read every unit but the settings: clone, fetch, read issues.
    Read,
    /// Also write every unit but the settings: push, triage issues, merge, publish releases.
    Write,
    /// Also the settings: rename, visibility, collaborators, archive, delete.
    Admin,
}

impl RepoAccess {
    /// The one table of capabilities: what this level allows in `unit` (`None`: nothing).
    pub fn allows(self, unit: Unit) -> Option<Access> {
        match (self, unit) {
            (Self::Admin, _) => Some(Access::Write),
            (Self::Read | Self::Write, Unit::Settings) => None,
            (Self::Read, _) => Some(Access::Read),
            (Self::Write, _) => Some(Access::Write),
        }
    }
}

/// The role of a collaborator on a repository: the level it grants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Read every unit but the settings.
    Read,
    /// Read and write every unit but the settings.
    Write,
    /// Everything, settings and collaborators included.
    Admin,
}

impl Role {
    /// The level the role grants.
    pub fn level(self) -> RepoAccess {
        match self {
            Self::Read => RepoAccess::Read,
            Self::Write => RepoAccess::Write,
            Self::Admin => RepoAccess::Admin,
        }
    }

    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "read" => Ok(Self::Read),
            "write" => Ok(Self::Write),
            "admin" => Ok(Self::Admin),
            other => {
                tracing::error!(role = other, "unknown collaborator role in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// Who sees a repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Everyone who may see anything on the instance: anonymous visitors too, unless the instance
    /// requires signing in.
    Public,
    /// Every signed-in user; never anonymous visitors.
    Internal,
    /// The owner, collaborators and administrators only. The default for new repositories.
    #[default]
    Private,
}

impl Visibility {
    /// The stored form (`public`, `internal`, `private`).
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
            Self::Private => "private",
        }
    }

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "public" => Ok(Self::Public),
            "internal" => Ok(Self::Internal),
            "private" => Ok(Self::Private),
            other => {
                tracing::error!(visibility = other, "unknown visibility in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// A part of a repository with its own permission (Gitea's units).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// The git data: clone, fetch, push, browse files and commits.
    Code,
    /// Issues and their comments.
    Issues,
    /// Pull requests: open, review, merge.
    PullRequests,
    /// Releases and their files.
    Releases,
    /// The wiki.
    Wiki,
    /// The settings: name, visibility, collaborators, archiving, deletion.
    Settings,
}

impl Unit {
    /// Every unit.
    pub const ALL: [Unit; 6] = [
        Self::Code,
        Self::Issues,
        Self::PullRequests,
        Self::Releases,
        Self::Wiki,
        Self::Settings,
    ];

    /// The token scope category that covers the unit (Gitea's): `issue` for issues, `repository` for
    /// everything else.
    pub fn scope_category(self) -> ScopeCategory {
        match self {
            Self::Issues => ScopeCategory::Issue,
            _ => ScopeCategory::Repository,
        }
    }

    /// Whether the unit holds content (everything but the settings): writing it is refused while the
    /// repository is archived.
    pub fn is_content(self) -> bool {
        self != Self::Settings
    }
}

/// What a service asks for: reading or writing one unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Wanted {
    pub(crate) unit: Unit,
    pub(crate) access: Access,
}

impl Wanted {
    /// See the repository at all (its metadata, its code): what lists show.
    pub(crate) const REPOSITORY: Wanted = Wanted::read(Unit::Code);
    /// Change the settings: admin.
    pub(crate) const SETTINGS: Wanted = Wanted::write(Unit::Settings);

    /// Read `unit`.
    pub(crate) const fn read(unit: Unit) -> Wanted {
        Wanted {
            unit,
            access: Access::Read,
        }
    }

    /// Write `unit`.
    pub(crate) const fn write(unit: Unit) -> Wanted {
        Wanted {
            unit,
            access: Access::Write,
        }
    }
}

/// The facts of a repository the decision depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Subject {
    pub(crate) id: RepoId,
    pub(crate) owner: UserId,
    /// Who may see the owner (users: `public`).
    pub(crate) owner_visibility: OrgVisibility,
    pub(crate) visibility: Visibility,
    pub(crate) archived: bool,
    /// A pull mirror (E18.2): the content follows a remote and is read-only for everyone.
    pub(crate) mirror: bool,
    /// The issues unit is on (E10.1).
    pub(crate) issues_enabled: bool,
    /// The pull requests unit is on (E11.1).
    pub(crate) pull_requests_enabled: bool,
    /// The releases unit is on (E05.22).
    pub(crate) releases_enabled: bool,
    /// The wiki unit is on (E05.22).
    pub(crate) wiki_enabled: bool,
}

impl Subject {
    pub(crate) fn of(row: &RepoRow) -> Result<Self, Error> {
        Ok(Self {
            id: row.id,
            owner: row.owner_id,
            owner_visibility: OrgVisibility::from_db(&row.owner_visibility)?,
            visibility: Visibility::from_db(&row.visibility)?,
            archived: row.archived,
            mirror: row.mirror,
            issues_enabled: row.issues_enabled,
            pull_requests_enabled: row.pull_requests_enabled,
            releases_enabled: row.releases_enabled,
            wiki_enabled: row.wiki_enabled,
        })
    }

    /// Whether `unit` is switched on for the repository (every unit but the code and the settings can be
    /// switched off).
    pub(crate) fn unit_enabled(self, unit: Unit) -> bool {
        match unit {
            Unit::Issues => self.issues_enabled,
            Unit::PullRequests => self.pull_requests_enabled,
            Unit::Releases => self.releases_enabled,
            Unit::Wiki => self.wiki_enabled,
            _ => true,
        }
    }

    /// The visibility that counts for someone who is a member of the owning organization or not: an
    /// owner they may not see hides the repository. Ported from Gitea (MIT),
    /// models/organization/org.go (`HasOrgOrUserVisible`) and models/perm/access/repo_permission.go,
    /// see THIRD-PARTY-NOTICES.md.
    pub(crate) fn visibility_for(self, member: bool) -> Visibility {
        match self.owner_visibility {
            OrgVisibility::Public => self.visibility,
            OrgVisibility::Limited if self.visibility == Visibility::Public => Visibility::Internal,
            OrgVisibility::Limited => self.visibility,
            OrgVisibility::Private if member => self.visibility,
            OrgVisibility::Private => Visibility::Private,
        }
    }
}

/// What the teams of the acting user that cover a repository give them, together (the highest of
/// each): admin, or an access per content unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TeamGrant {
    /// One of the teams is an admin team or the owners team.
    pub(crate) admin: bool,
    /// The access per content unit, in the order of [`Unit::ALL`] (the settings are admin only).
    pub(crate) units: [Option<Access>; 5],
}

impl TeamGrant {
    /// The highest access per unit stored with a repository (0 none, 1 read, 2 write).
    fn from_store(grants: &RepoGrants) -> Self {
        let access = |value: Option<i64>| match value {
            Some(2) => Some(Access::Write),
            Some(1) => Some(Access::Read),
            _ => None,
        };
        Self {
            admin: grants.team_admin,
            units: [
                access(grants.team_code),
                access(grants.team_issues),
                access(grants.team_pull_requests),
                access(grants.team_releases),
                access(grants.team_wiki),
            ],
        }
    }

    /// The level the teams give for `unit`. For the settings it is the highest of the content units,
    /// which allows nothing there (only admin teams change settings) but makes a refusal `Forbidden`
    /// rather than `NotFound`, as for a collaborator.
    pub(crate) fn level(&self, unit: Unit) -> Option<RepoAccess> {
        if self.admin {
            return Some(RepoAccess::Admin);
        }
        let access = match Unit::ALL.iter().position(|u| *u == unit) {
            Some(index) if unit.is_content() => self.units.get(index).copied().flatten(),
            _ => self.units.iter().copied().flatten().max(),
        };
        match access? {
            Access::Read => Some(RepoAccess::Read),
            Access::Write => Some(RepoAccess::Write),
        }
    }
}

/// What the acting user holds on a repository besides owning it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Grants {
    /// Their collaborator role.
    pub(crate) collaborator: Option<Role>,
    /// They own the organization that owns the repository (they are in its owners team): admin.
    pub(crate) org_owner: bool,
    /// They are a member of the organization that owns the repository (in one of its teams): they see
    /// it even when it is private.
    pub(crate) org_member: bool,
    /// What their teams that cover the repository give them (E05.11).
    pub(crate) teams: TeamGrant,
}

impl Grants {
    pub(crate) fn from_store(grants: &RepoGrants) -> Result<Self, Error> {
        Ok(Self {
            collaborator: grants
                .collaborator_role
                .as_deref()
                .map(Role::from_db)
                .transpose()?,
            org_owner: grants.org_owner,
            org_member: grants.org_member,
            teams: TeamGrant::from_store(grants),
        })
    }

    /// The highest level the grants give for `unit`.
    fn level(&self, unit: Unit) -> Option<RepoAccess> {
        self.collaborator
            .map(Role::level)
            .into_iter()
            .chain(self.teams.level(unit))
            .chain(self.org_owner.then_some(RepoAccess::Admin))
            .max()
    }

    /// Whether they belong to the owning organization (an owner does).
    fn member(&self) -> bool {
        self.org_member || self.org_owner
    }

    /// Whether they give a level (the list filter's view of them).
    #[cfg(test)]
    fn any(&self) -> bool {
        self.collaborator.is_some() || self.org_owner || self.teams.level(Unit::Code).is_some()
    }
}

/// The one decision: may `actor` have `wanted` on `repo` (`None`: no such repository; with the grants
/// of the actor's user) on an instance that requires signing in or not. Returns the actor's whole level
/// as limited for the unit, or the refusal of the table in the module documentation.
pub(crate) fn decide(
    actor: &Actor,
    require_sign_in: bool,
    repo: Option<(Subject, &Grants)>,
    wanted: Wanted,
) -> Result<RepoAccess, Error> {
    // An anonymous actor on an instance that requires signing in learns nothing, not even whether the
    // repository exists.
    if require_sign_in && matches!(actor, Actor::Anonymous) {
        return Err(Error::Unauthenticated);
    }
    let Some((repo, grants)) = repo else {
        return Err(Error::NotFound);
    };
    // A unit that is switched off does not exist, for everyone (Gitea answers 404 too).
    if !repo.unit_enabled(wanted.unit) {
        return Err(Error::NotFound);
    }
    let visibility = repo.visibility_for(grants.member());
    let level = level_of(actor, repo, visibility, grants, wanted.unit);
    if let Some((own, most)) = level
        && own
            .allows(wanted.unit)
            .is_some_and(|allowed| allowed.min(most) >= wanted.access)
    {
        if repo.archived && wanted.access == Access::Write && wanted.unit.is_content() {
            return Err(Error::conflict(codes::REPOSITORY_ARCHIVED));
        }
        if repo.mirror && wanted.access == Access::Write && wanted.unit.is_content() {
            return Err(Error::conflict(codes::REPOSITORY_IS_MIRROR));
        }
        return Ok(match most {
            Access::Read => own.min(RepoAccess::Read),
            Access::Write => own,
        });
    }
    // Without any level, only a public repository may be known to exist; a token restricted to other
    // repositories does not see this one at all, public or not (E03.4). A team that grants another unit
    // of it (the issues only, say) makes it known too.
    let known_by_team = || {
        Unit::ALL.into_iter().any(|unit| {
            grants.teams.level(unit).is_some() && level_of(actor, repo, visibility, grants, unit).is_some()
        })
    };
    if level.is_none()
        && (visibility != Visibility::Public || !actor.may_access_repository(repo.id))
        && !known_by_team()
    {
        Err(Error::NotFound)
    } else if matches!(actor, Actor::Anonymous) {
        Err(Error::Unauthenticated)
    } else {
        Err(Error::Forbidden)
    }
}

/// The level of the actor's user on `repo` for `unit` (the repository's `visibility` counts for them,
/// see [`Subject::visibility_for`]) and the most a token lets it do with it for the unit's scope category
/// (`Write` without a token); `None` when it may not even read.
fn level_of(
    actor: &Actor,
    repo: Subject,
    visibility: Visibility,
    grants: &Grants,
    unit: Unit,
) -> Option<(RepoAccess, Access)> {
    let category = unit.scope_category();
    let (user, is_admin) = match actor {
        Actor::System => return Some((RepoAccess::Admin, Access::Write)),
        Actor::Anonymous => {
            return (visibility == Visibility::Public).then_some((RepoAccess::Read, Access::Read));
        }
        // A deploy key reads (or also writes) the code of its one repository and nothing else.
        Actor::DeployKey(key) => {
            return (key.repository() == repo.id && unit == Unit::Code).then_some((
                if key.can_write() {
                    RepoAccess::Write
                } else {
                    RepoAccess::Read
                },
                Access::Write,
            ));
        }
        Actor::User(user) => (user.id(), user.is_admin()),
        Actor::Token(token) => (token.user(), token.is_admin()),
    };
    let own = if is_admin || user == repo.owner {
        Some(RepoAccess::Admin)
    } else {
        let seen = (visibility != Visibility::Private).then_some(RepoAccess::Read);
        seen.max(grants.level(unit))
    }?;
    if !matches!(actor, Actor::Token(_)) {
        return Some((own, Access::Write));
    }
    // The token's part.
    if !actor.may_access_repository(repo.id) {
        None
    } else if actor
        .require_scope(Scope::Category(Access::Write, category))
        .is_ok()
    {
        Some((own, Access::Write))
    } else if actor
        .require_scope(Scope::Category(Access::Read, category))
        .is_ok()
    {
        Some((own, Access::Read))
    } else {
        None
    }
}

/// A repository the actor was granted access to. Only [`Resolver::authorize`] makes one, so a function
/// holding it has passed the check; the output of the service ([`Repository`](super::Repository)) is
/// built from it.
#[derive(Debug)]
pub(crate) struct Authorized {
    row: RepoRow,
    level: RepoAccess,
    owns: bool,
}

impl Authorized {
    /// Whether the actor owns the repository: `System`, an administrator of the instance, the owning
    /// user or an owner of the owning organization (not an admin collaborator). Starting a transfer needs
    /// it besides the settings level.
    pub(crate) fn owns(&self) -> bool {
        self.owns
    }

    /// The repository.
    pub(crate) fn row(&self) -> &RepoRow {
        &self.row
    }

    /// The actor's whole level (at least what was asked for).
    pub(crate) fn level(&self) -> RepoAccess {
        self.level
    }

    /// The repository, taken out to be changed.
    pub(crate) fn into_row(self) -> RepoRow {
        self.row
    }
}

/// Where the resolver reads: the reader pool (queries) or a command's transaction.
pub(crate) enum Db<'c> {
    /// One query on any reader connection.
    Reader(&'c Store),
    /// The transaction of a command (it sees the command's own changes).
    Tx(&'c mut WriteTx),
}

/// The access check of one service call: [`decide`] with the grants of the acting user, read with the
/// repository and kept for the rest of the call (never across calls: a new call makes a new resolver).
#[derive(Debug)]
pub(crate) struct Resolver<'a> {
    actor: &'a Actor,
    require_sign_in: bool,
    /// The user whose grants matter: `None` for `System`, anonymous actors and administrators, whose
    /// level does not depend on them.
    viewer: Option<UserId>,
    grants: HashMap<RepoId, Grants>,
}

impl<'a> Resolver<'a> {
    /// The resolver of a call of `actor` on `ctx`'s instance.
    pub(crate) fn new(ctx: &Ctx, actor: &'a Actor) -> Self {
        Self::with(actor, ctx.instance().require_sign_in)
    }

    /// The resolver of a call of `actor` on an instance that requires signing in or not.
    pub(crate) fn with(actor: &'a Actor, require_sign_in: bool) -> Self {
        let viewer = match actor {
            Actor::User(user) if !user.is_admin() => Some(user.id()),
            Actor::Token(token) if !token.is_admin() => Some(token.user()),
            _ => None,
        };
        Self {
            actor,
            require_sign_in,
            viewer,
            grants: HashMap::new(),
        }
    }

    /// The user whose grants are read with repositories (for list queries).
    pub(crate) fn viewer(&self) -> Option<UserId> {
        self.viewer
    }

    /// The repository `repo` names (`None`: not found), read in one query with the grants of the acting
    /// user, which are kept for the call.
    pub(crate) async fn load(&mut self, db: Db<'_>, repo: &RepoRef) -> Result<Option<RepoRow>, Error> {
        let viewer = self.viewer;
        let found = match (db, repo) {
            (Db::Reader(store), RepoRef::Id(id)) => {
                store::get_with_grants(store.reader(), *id, viewer).await?
            }
            (Db::Tx(tx), RepoRef::Id(id)) => store::get_with_grants(tx, *id, viewer).await?,
            (Db::Reader(store), RepoRef::Name { owner, name }) => {
                store::get_by_name_with_grants(
                    store.reader(),
                    &owner.to_ascii_lowercase(),
                    &rules::lower_name(name),
                    viewer,
                )
                .await?
            }
            (Db::Tx(tx), RepoRef::Name { owner, name }) => {
                store::get_by_name_with_grants(
                    tx,
                    &owner.to_ascii_lowercase(),
                    &rules::lower_name(name),
                    viewer,
                )
                .await?
            }
        };
        found.map(|found| self.remember(found)).transpose()
    }

    /// Keeps the grants a list query read with a row (for [`viewer`](Self::viewer)) and returns the row.
    pub(crate) fn remember(&mut self, found: RepoWithGrants) -> Result<RepoRow, Error> {
        if self.viewer.is_some() {
            self.grants
                .insert(found.row.id, Grants::from_store(&found.grants)?);
        }
        Ok(found.row)
    }

    /// [`decide`] for a repository row (`None`: not found). The grants come from [`load`](Self::load)
    /// or [`remember`](Self::remember); for a row from elsewhere they are read from `db` first (one
    /// query, and only when they can matter).
    pub(crate) async fn authorize(
        &mut self,
        db: Db<'_>,
        row: Option<RepoRow>,
        wanted: Wanted,
    ) -> Result<Authorized, Error> {
        let Some(row) = row else {
            decide(self.actor, self.require_sign_in, None, wanted)?;
            return Err(Error::NotFound);
        };
        let subject = Subject::of(&row)?;
        let grants = self.grants_of(db, subject).await?;
        let level = decide(self.actor, self.require_sign_in, Some((subject, &grants)), wanted)?;
        let owns = owns(self.actor, subject, &grants);
        Ok(Authorized { row, level, owns })
    }

    /// The grants of the acting user on `repo`.
    async fn grants_of(&mut self, db: Db<'_>, repo: Subject) -> Result<Grants, Error> {
        let Some(viewer) = self.viewer.filter(|viewer| *viewer != repo.owner) else {
            return Ok(Grants::default());
        };
        if let Some(grants) = self.grants.get(&repo.id) {
            return Ok(grants.clone());
        }
        let stored: RepoGrants = match db {
            Db::Reader(store) => store::grants(store.reader(), repo.id, Some(viewer)).await?,
            Db::Tx(tx) => store::grants(tx, repo.id, Some(viewer)).await?,
        };
        let grants = Grants::from_store(&stored)?;
        self.grants.insert(repo.id, grants.clone());
        Ok(grants)
    }

    /// The list filter of the actor: exactly the repositories [`decide`] lets it read
    /// ([`Wanted::REPOSITORY`]).
    ///
    /// Errors: `Unauthenticated` for anonymous actors when the instance requires signing in, `Forbidden`
    /// for a token without `read:repository` (it can read no repository at all).
    pub(crate) fn listing(&self) -> Result<Listing, Error> {
        let everything = |visible| Listing { visible, only: None };
        match self.actor {
            Actor::System => Ok(everything(Visible::All)),
            Actor::Anonymous if self.require_sign_in => Err(Error::Unauthenticated),
            Actor::Anonymous => Ok(everything(Visible::Public)),
            Actor::User(user) if user.is_admin() => Ok(everything(Visible::All)),
            Actor::User(user) => Ok(everything(Visible::SignedIn(user.id()))),
            // A deploy key lists nothing: it only fetches and pushes its own repository.
            Actor::DeployKey(_) => Err(Error::Forbidden),
            Actor::Token(token) => {
                self.actor
                    .require_scope(Scope::Category(Access::Read, ScopeCategory::Repository))?;
                let visible = if token.is_admin() {
                    Visible::All
                } else {
                    Visible::SignedIn(token.user())
                };
                Ok(Listing {
                    visible,
                    only: token.repositories().map(Arc::from),
                })
            }
        }
    }
}

/// The repositories a list may show to an actor: exactly those [`decide`] lets it read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) visible: Visible,
    pub(crate) only: Option<Arc<[RepoId]>>,
}

/// The owner of a repository to be created, or of a repository on offer (accepting a transfer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewOwner {
    /// A user.
    User(UserId),
    /// An organization, and whether the acting user may create repositories in it: they own it or are
    /// in a team that may (E05.11).
    Organization {
        /// The organization.
        id: UserId,
        /// The acting user owns it or is in a team that may create repositories.
        actor_may_create: bool,
    },
}

/// Create a repository owned by `owner` (also: accept or decline a transfer to it); with `None` (the
/// owner is not known yet) only the actor's own part is checked, so anonymous actors and tokens that may
/// not create are refused before the input is looked at.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`.
pub(crate) fn create(actor: &Actor, owner: Option<NewOwner>) -> Result<(), Error> {
    let (user, is_admin) = match actor {
        Actor::System => return Ok(()),
        Actor::Anonymous => return Err(Error::Unauthenticated),
        Actor::DeployKey(_) => return Err(Error::Forbidden),
        Actor::User(user) => (user.id(), user.is_admin()),
        Actor::Token(token) => {
            actor.require_scope(Scope::Category(Access::Write, ScopeCategory::Repository))?;
            if token.repositories().is_some() {
                // A token restricted to repositories cannot widen its own reach.
                return Err(Error::Forbidden);
            }
            (token.user(), token.is_admin())
        }
    };
    match owner {
        _ if is_admin => Ok(()),
        Some(NewOwner::User(owner)) if owner != user => Err(Error::Forbidden),
        Some(NewOwner::Organization {
            actor_may_create: false,
            ..
        }) => Err(Error::Forbidden),
        _ => Ok(()),
    }
}

/// Whether `actor` owns `repo` with these grants (see [`Authorized::owns`]); the token's part is the
/// decision's.
fn owns(actor: &Actor, repo: Subject, grants: &Grants) -> bool {
    match actor {
        Actor::System => true,
        Actor::Anonymous | Actor::DeployKey(_) => false,
        Actor::User(user) => user.is_admin() || user.id() == repo.owner || grants.org_owner,
        Actor::Token(token) => token.is_admin() || token.user() == repo.owner || grants.org_owner,
    }
}

/// Leave a repository: the user the actor acts for, who must be a signed-in user (the repository is
/// checked with [`Wanted::REPOSITORY`] afterwards).
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (`System`, which is nobody's collaborator, and a
/// token without `write:repository` or read-only).
pub(crate) fn leave(actor: &Actor) -> Result<UserId, Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::System => Err(Error::Forbidden),
        Actor::User(user) => Ok(user.id()),
        Actor::Token(token) => {
            actor.require_scope(Scope::Category(Access::Write, ScopeCategory::Repository))?;
            Ok(token.user())
        }
    }
}

/// Star or unstar a repository: the signed-in user the actor acts for. The repository itself must be
/// readable (checked with [`Wanted::REPOSITORY`] afterwards).
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (`System`, a deploy key, a token without
/// `write:user` or read-only).
pub(crate) fn star(actor: &Actor) -> Result<UserId, Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) | Actor::System => Err(Error::Forbidden),
        Actor::User(user) => Ok(user.id()),
        Actor::Token(token) => {
            actor.require_scope(Scope::Category(Access::Write, ScopeCategory::User))?;
            Ok(token.user())
        }
    }
}

/// The user the actor acts for, if it is one (`None` for `System`, anonymous actors and deploy keys).
pub(crate) fn acting_user(actor: &Actor) -> Option<UserId> {
    match actor {
        Actor::User(user) => Some(user.id()),
        Actor::Token(token) => Some(token.user()),
        Actor::System | Actor::Anonymous | Actor::DeployKey(_) => None,
    }
}

/// List the pending transfers one may accept: the user the actor acts for (`None` for `System`, who
/// accepts none of its own).
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (a token without `read:repository`).
pub(crate) fn incoming_transfers(actor: &Actor) -> Result<Option<UserId>, Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::System => Ok(None),
        Actor::User(user) => Ok(Some(user.id())),
        Actor::Token(token) => {
            actor.require_scope(Scope::Category(Access::Read, ScopeCategory::Repository))?;
            Ok(Some(token.user()))
        }
    }
}

/// Empty the trash of deleted repositories.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`.
pub(crate) fn purge_trash(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.is_admin() => Ok(()),
        Actor::Token(token) if token.is_admin() => {
            actor.require_scope(Scope::Category(Access::Write, ScopeCategory::Admin))
        }
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Whether the user `user` (an administrator of the instance or not) would be allowed `wanted` on the
/// repository `row`, by the level they hold (no token): who may be assigned to an issue, who may be
/// mentioned. Reads the user's grants unless the level does not depend on them.
pub(crate) async fn user_may(
    db: Db<'_>,
    row: &RepoRow,
    user: UserId,
    is_admin: bool,
    wanted: Wanted,
) -> Result<bool, Error> {
    let subject = Subject::of(row)?;
    let grants = if is_admin || user == subject.owner {
        Grants::default()
    } else {
        let stored: RepoGrants = match db {
            Db::Reader(store) => store::grants(store.reader(), row.id, Some(user)).await?,
            Db::Tx(tx) => store::grants(tx, row.id, Some(user)).await?,
        };
        Grants::from_store(&stored)?
    };
    let actor = Actor::User(UserActor::new(user, is_admin));
    Ok(decide(&actor, false, Some((subject, &grants)), wanted).is_ok())
}

/// Whether `listing` shows `repo`, with the grants of the listing's user on it (the SQL filter's
/// meaning, for the test that compares it with [`decide`]).
#[cfg(test)]
pub(crate) fn listing_shows(listing: &Listing, repo: Subject, grants: &Grants) -> bool {
    let visible = match listing.visible {
        Visible::All => true,
        Visible::Public => repo.visibility_for(false) == Visibility::Public,
        Visible::SignedIn(user) => {
            repo.visibility_for(grants.member()) != Visibility::Private || repo.owner == user || grants.any()
        }
    };
    visible && listing.only.as_ref().is_none_or(|only| only.contains(&repo.id))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::actor::{Scopes, TokenActor, UserActor};
    use crate::{RepoId, TokenId, UserId};

    const OWNER: UserId = UserId::new(1);
    const OTHER: UserId = UserId::new(2);
    const ADMIN: UserId = UserId::new(3);
    const READER: UserId = UserId::new(4);
    const WRITER: UserId = UserId::new(5);
    const MAINTAINER: UserId = UserId::new(6);
    const ORG: UserId = UserId::new(7);
    const REPO: RepoId = RepoId::new(10);
    const ELSEWHERE: RepoId = RepoId::new(11);

    fn user(id: UserId, is_admin: bool) -> Actor {
        Actor::User(UserActor::new(id, is_admin))
    }

    fn token(id: UserId, is_admin: bool, scopes: &str, repos: Option<&[RepoId]>, read_only: bool) -> Actor {
        Actor::Token(TokenActor::new(
            id,
            is_admin,
            TokenId::new(99),
            Scopes::parse(scopes).unwrap(),
            repos.map(Arc::from),
            read_only,
        ))
    }

    /// The collaborators of [`REPO`] (and of every repository of the list test): reader, writer and
    /// maintainer.
    fn grants_of(user: Option<UserId>) -> Grants {
        let collaborator = [
            (READER, Role::Read),
            (WRITER, Role::Write),
            (MAINTAINER, Role::Admin),
        ]
        .into_iter()
        .find(|(id, _)| Some(*id) == user)
        .map(|(_, role)| role);
        Grants {
            collaborator,
            ..Grants::default()
        }
    }

    fn subject(visibility: Visibility) -> Subject {
        Subject {
            id: REPO,
            owner: OWNER,
            owner_visibility: OrgVisibility::Public,
            visibility,
            archived: false,
            mirror: false,
            issues_enabled: true,
            pull_requests_enabled: true,
            releases_enabled: true,
            wiki_enabled: true,
        }
    }

    /// Every kind of actor the decision distinguishes, by name.
    fn actors() -> Vec<(&'static str, Actor)> {
        vec![
            ("system", Actor::System),
            ("admin", user(ADMIN, true)),
            ("owner", user(OWNER, false)),
            ("collaborator read", user(READER, false)),
            ("collaborator write", user(WRITER, false)),
            ("collaborator admin", user(MAINTAINER, false)),
            ("other", user(OTHER, false)),
            ("anonymous", Actor::Anonymous),
            ("owner token all", token(OWNER, false, "all", None, false)),
            (
                "owner token write:repository",
                token(OWNER, false, "write:repository", None, false),
            ),
            (
                "owner token read:repository",
                token(OWNER, false, "read:repository", None, false),
            ),
            (
                "owner token write:issue",
                token(OWNER, false, "write:user,write:issue", None, false),
            ),
            ("owner token read-only", token(OWNER, false, "all", None, true)),
            (
                "owner token this repository",
                token(OWNER, false, "all", Some(&[REPO]), false),
            ),
            (
                "owner token other repository",
                token(OWNER, false, "all", Some(&[ELSEWHERE]), false),
            ),
            (
                "writer token repository+issue",
                token(WRITER, false, "write:repository,write:issue", None, false),
            ),
            (
                "maintainer token read-only",
                token(MAINTAINER, false, "all", None, true),
            ),
            (
                "reader token this repository",
                token(READER, false, "all", Some(&[REPO]), false),
            ),
            ("other token all", token(OTHER, false, "all", None, false)),
            (
                "admin token write:repository",
                token(ADMIN, true, "write:repository", None, false),
            ),
            (
                "admin token write:admin",
                token(ADMIN, true, "write:admin", None, false),
            ),
        ]
    }

    /// Every unit, read and write, in the order of the columns of the tables below: code, issues, pull
    /// requests, releases, wiki, settings.
    fn every_wanted() -> Vec<Wanted> {
        Unit::ALL
            .into_iter()
            .flat_map(|unit| [Wanted::read(unit), Wanted::write(unit)])
            .collect()
    }

    /// `A` admin, `W` write, `R` read granted (the level returned); `N` not found, `F` forbidden, `U`
    /// unauthenticated, `C` conflict (archived).
    fn code(result: Result<RepoAccess, Error>) -> char {
        match result {
            Ok(RepoAccess::Admin) => 'A',
            Ok(RepoAccess::Write) => 'W',
            Ok(RepoAccess::Read) => 'R',
            Err(Error::NotFound) => 'N',
            Err(Error::Forbidden) => 'F',
            Err(Error::Unauthenticated) => 'U',
            Err(Error::Conflict {
                code: codes::REPOSITORY_ARCHIVED,
            }) => 'C',
            Err(other) => panic!("unexpected {other:?}"),
        }
    }

    /// The row of `actor` on `repo` with the grants of its user: one character per [`every_wanted`].
    fn row(actor: &Actor, require_sign_in: bool, repo: Subject, grants: &Grants) -> String {
        every_wanted()
            .into_iter()
            .map(|wanted| code(decide(actor, require_sign_in, Some((repo, grants)), wanted)))
            .collect()
    }

    #[test]
    fn the_capability_table() {
        // Columns: code, issues, pull requests, releases, wiki, settings; `r` read, `w` write, `-` none.
        let expected = [
            (RepoAccess::Read, "rrrrr-"),
            (RepoAccess::Write, "wwwww-"),
            (RepoAccess::Admin, "wwwwww"),
        ];
        for (level, want) in expected {
            let got: String = Unit::ALL
                .into_iter()
                .map(|unit| match level.allows(unit) {
                    Some(Access::Read) => 'r',
                    Some(Access::Write) => 'w',
                    None => '-',
                })
                .collect();
            assert_eq!(got, want, "{level:?}");
        }
        assert_eq!(
            [Role::Read, Role::Write, Role::Admin].map(Role::level),
            [RepoAccess::Read, RepoAccess::Write, RepoAccess::Admin]
        );
        let categories: Vec<ScopeCategory> = Unit::ALL.into_iter().map(Unit::scope_category).collect();
        assert_eq!(
            categories,
            [
                ScopeCategory::Repository,
                ScopeCategory::Issue,
                ScopeCategory::Repository,
                ScopeCategory::Repository,
                ScopeCategory::Repository,
                ScopeCategory::Repository,
            ]
        );
    }

    #[test]
    fn the_access_matrix() {
        // Per actor: public, internal, private, on an instance that does not require signing in. Each
        // string has a character per unit and access: code r/w, issues r/w, pull requests r/w, releases
        // r/w, wiki r/w, settings r/w.
        const ALL: &str = "AAAAAAAAAAAA";
        const READS: &str = "RFRFRFRFRFFF";
        // An admin's read token: reads the settings too, writes nothing.
        const ADMIN_READS: &str = "RFRFRFRFRFRF";
        const WRITES: &str = "WWWWWWWWWWFF";
        const NONE: &str = "NNNNNNNNNNNN";
        #[rustfmt::skip]
        let expected: &[(&str, &str, &str, &str)] = &[
            // actor                          public          internal        private
            ("system",                         ALL,            ALL,            ALL),
            ("admin",                          ALL,            ALL,            ALL),
            ("owner",                          ALL,            ALL,            ALL),
            ("collaborator read",              READS,          READS,          READS),
            ("collaborator write",             WRITES,         WRITES,         WRITES),
            ("collaborator admin",             ALL,            ALL,            ALL),
            ("other",                          READS,          READS,          NONE),
            ("anonymous",                      "RURURURURUUU", NONE,           NONE),
            ("owner token all",                ALL,            ALL,            ALL),
            ("owner token write:repository",   "AAFFAAAAAAAA", "AANNAAAAAAAA", "AANNAAAAAAAA"),
            ("owner token read:repository",    "RFFFRFRFRFRF", "RFNNRFRFRFRF", "RFNNRFRFRFRF"),
            ("owner token write:issue",        "FFAAFFFFFFFF", "NNAANNNNNNNN", "NNAANNNNNNNN"),
            ("owner token read-only",          ADMIN_READS,    ADMIN_READS,    ADMIN_READS),
            ("owner token this repository",    ALL,            ALL,            ALL),
            ("owner token other repository",   NONE,           NONE,           NONE),
            ("writer token repository+issue",  WRITES,         WRITES,         WRITES),
            ("maintainer token read-only",     ADMIN_READS,    ADMIN_READS,    ADMIN_READS),
            ("reader token this repository",   READS,          READS,          READS),
            ("other token all",                READS,          READS,          NONE),
            ("admin token write:repository",   "AAFFAAAAAAAA", "AANNAAAAAAAA", "AANNAAAAAAAA"),
            ("admin token write:admin",        "FFFFFFFFFFFF", NONE,           NONE),
        ];
        let actors = actors();
        assert_eq!(actors.len(), expected.len());
        for ((name, actor), (row_name, public, internal, private)) in actors.iter().zip(expected) {
            assert_eq!(name, row_name);
            let grants = grants_of(actor.user_id());
            for (visibility, want) in [
                (Visibility::Public, public),
                (Visibility::Internal, internal),
                (Visibility::Private, private),
            ] {
                let got = row(actor, false, subject(visibility), &grants);
                assert_eq!(&got, want, "{name}, {visibility:?}");
                // Requiring sign-in changes nothing for anyone but anonymous actors, who get nothing.
                let closed = row(actor, true, subject(visibility), &grants);
                if *actor == Actor::Anonymous {
                    assert_eq!(closed, "UUUUUUUUUUUU", "{name}, {visibility:?}, sign-in required");
                } else {
                    assert_eq!(closed, got, "{name}, {visibility:?}, sign-in required");
                }
            }
        }
    }

    #[test]
    fn an_archived_repository_is_read_only_but_admins_keep_the_settings() {
        #[rustfmt::skip]
        let expected: &[(&str, &str)] = &[
            // actor                        public, archived
            ("system",                      "ACACACACACAA"),
            ("owner",                       "ACACACACACAA"),
            ("collaborator write",          "WCWCWCWCWCFF"),
            ("collaborator read",           "RFRFRFRFRFFF"),
            ("other",                       "RFRFRFRFRFFF"),
            ("anonymous",                   "RURURURURUUU"),
            ("owner token read-only",       "RFRFRFRFRFRF"),
            ("owner token other repository", "NNNNNNNNNNNN"),
        ];
        let actors = actors();
        for (name, want) in expected {
            let actor = &actors.iter().find(|(n, _)| n == name).unwrap().1;
            let archived = Subject {
                archived: true,
                ..subject(Visibility::Public)
            };
            let got = row(actor, false, archived, &grants_of(actor.user_id()));
            assert_eq!(&got, want, "{name}");
        }
    }

    #[test]
    fn a_unit_switched_off_does_not_exist() {
        let off = Subject {
            issues_enabled: false,
            pull_requests_enabled: true,
            releases_enabled: true,
            wiki_enabled: true,
            ..subject(Visibility::Public)
        };
        for (name, actor) in actors() {
            let grants = grants_of(actor.user_id());
            let got = row(&actor, false, off, &grants);
            let on = row(&actor, false, subject(Visibility::Public), &grants);
            // Issues read and write are not found; every other unit is as before.
            assert_eq!(&got[2..4], "NN", "{name}");
            assert_eq!(&got[..2], &on[..2], "{name}");
            assert_eq!(&got[4..], &on[4..], "{name}");
            if actor == Actor::Anonymous {
                assert_eq!(row(&actor, true, off, &grants), "UUUUUUUUUUUU");
            }
        }
    }

    #[test]
    fn the_releases_and_wiki_units_can_be_switched_off_too() {
        // E05.22: the columns of `row` are read and write of code, issues, pull requests, releases, wiki and
        // the settings.
        for (name, off, at) in [
            (
                "releases",
                Subject {
                    releases_enabled: false,
                    ..subject(Visibility::Public)
                },
                6..8,
            ),
            (
                "wiki",
                Subject {
                    wiki_enabled: false,
                    ..subject(Visibility::Public)
                },
                8..10,
            ),
        ] {
            for (actor_name, actor) in actors() {
                let grants = grants_of(actor.user_id());
                let got = row(&actor, false, off, &grants);
                let on = row(&actor, false, subject(Visibility::Public), &grants);
                assert_eq!(&got[at.clone()], "NN", "{name} {actor_name}");
                assert_eq!(&got[..at.start], &on[..at.start], "{name} {actor_name}");
                assert_eq!(&got[at.end..], &on[at.end..], "{name} {actor_name}");
            }
        }
    }

    #[test]
    fn team_grants_count_per_unit() {
        let other = user(OTHER, false);
        let write_all = TeamGrant {
            admin: false,
            units: [Some(Access::Write); 5],
        };
        // Two teams, read and write: the highest per unit wins.
        let teams = Grants {
            teams: write_all,
            ..Grants::default()
        };
        assert_eq!(
            row(&other, false, subject(Visibility::Private), &teams),
            "WWWWWWWWWWFF"
        );
        // An admin team, or a read collaborator and an admin team: admin.
        let both = Grants {
            collaborator: Some(Role::Read),
            teams: TeamGrant {
                admin: true,
                units: [None; 5],
            },
            ..Grants::default()
        };
        assert_eq!(
            row(&other, false, subject(Visibility::Private), &both),
            "AAAAAAAAAAAA"
        );
        // Write access to the issues only: the rest of a private repository is refused (it is known
        // through the issues), of an internal one readable as for everyone.
        let issues = Grants {
            teams: TeamGrant {
                admin: false,
                units: [None, Some(Access::Write), None, None, None],
            },
            ..Grants::default()
        };
        assert_eq!(
            row(&other, false, subject(Visibility::Private), &issues),
            "FFWWFFFFFFFF"
        );
        assert_eq!(
            row(&other, false, subject(Visibility::Internal), &issues),
            "RFWWRFRFRFFF"
        );
        // Read code, write wiki; a read collaborator on top changes nothing.
        let mixed = Grants {
            collaborator: Some(Role::Read),
            teams: TeamGrant {
                admin: false,
                units: [Some(Access::Read), None, None, None, Some(Access::Write)],
            },
            ..Grants::default()
        };
        assert_eq!(
            row(&other, false, subject(Visibility::Private), &mixed),
            "RFRFRFRFWWFF"
        );
        // A grant below what the visibility gives changes nothing.
        let low = Grants {
            teams: TeamGrant {
                admin: false,
                units: [Some(Access::Read); 5],
            },
            ..Grants::default()
        };
        assert_eq!(
            row(&other, false, subject(Visibility::Internal), &low),
            "RFRFRFRFRFFF"
        );
    }

    #[test]
    fn a_missing_repository_is_not_found_unless_anonymous_must_sign_in() {
        for (name, actor) in actors() {
            for require_sign_in in [false, true] {
                let want = if require_sign_in && actor == Actor::Anonymous {
                    Error::Unauthenticated
                } else {
                    Error::NotFound
                };
                for wanted in every_wanted() {
                    assert_eq!(
                        decide(&actor, require_sign_in, None, wanted),
                        Err(want.clone()),
                        "{name}"
                    );
                }
            }
        }
    }

    #[test]
    fn lists_show_exactly_what_the_check_lets_read() {
        // Repositories of three owners in every visibility, two ids each; the collaborators of
        // `grants_of` collaborate on every one of them.
        // The organization `ORG` owns repositories in every owner visibility; `OTHER` owns it, `WRITER` and
        // `READER` are members.
        let owners = [OWNER, OTHER, ADMIN, READER]
            .map(|owner| (owner, OrgVisibility::Public))
            .into_iter()
            .chain(
                [
                    OrgVisibility::Public,
                    OrgVisibility::Limited,
                    OrgVisibility::Private,
                ]
                .map(|v| (ORG, v)),
            );
        let repos: Vec<Subject> = owners
            .flat_map(|(owner, owner_visibility)| {
                [REPO, ELSEWHERE].into_iter().flat_map(move |id| {
                    [Visibility::Public, Visibility::Internal, Visibility::Private]
                        .into_iter()
                        .map(move |visibility| Subject {
                            id,
                            owner,
                            owner_visibility,
                            visibility,
                            archived: false,
                            mirror: false,
                            issues_enabled: true,
                            pull_requests_enabled: true,
                            releases_enabled: true,
                            wiki_enabled: true,
                        })
                })
            })
            .collect();
        for (name, actor) in actors() {
            // The owner of a repository is never its collaborator.
            let grants = |repo: &Subject| {
                if actor.user_id() == Some(repo.owner) {
                    Grants::default()
                } else if repo.owner == ORG {
                    // On `ELSEWHERE` of the organization the collaborators are in teams instead: `READER`
                    // in one that reads the code, `WRITER` in one that writes the issues only.
                    let me = actor.user_id();
                    let teams = match me {
                        _ if repo.id != ELSEWHERE => TeamGrant::default(),
                        Some(user) if user == READER => TeamGrant {
                            admin: false,
                            units: [Some(Access::Read), None, None, None, None],
                        },
                        Some(user) if user == WRITER => TeamGrant {
                            admin: false,
                            units: [None, Some(Access::Write), None, None, None],
                        },
                        _ => TeamGrant::default(),
                    };
                    let collaborator = if repo.id == ELSEWHERE {
                        Grants::default()
                    } else {
                        grants_of(actor.user_id())
                    };
                    Grants {
                        org_owner: actor.user_id() == Some(OTHER),
                        org_member: [Some(OTHER), Some(WRITER), Some(READER)].contains(&actor.user_id()),
                        teams,
                        ..collaborator
                    }
                } else {
                    grants_of(actor.user_id())
                }
            };
            for require_sign_in in [false, true] {
                let resolver = Resolver::with(&actor, require_sign_in);
                match resolver.listing() {
                    Ok(listing) => {
                        for repo in &repos {
                            let grants = grants(repo);
                            let readable = decide(
                                &actor,
                                require_sign_in,
                                Some((*repo, &grants)),
                                Wanted::REPOSITORY,
                            )
                            .is_ok();
                            assert_eq!(
                                listing_shows(&listing, *repo, &grants),
                                readable,
                                "{name}, {repo:?}, require sign-in {require_sign_in}"
                            );
                        }
                    }
                    Err(error) => {
                        // Refused as a whole: then no single repository is readable either.
                        for repo in &repos {
                            let grants = grants(repo);
                            assert!(
                                decide(
                                    &actor,
                                    require_sign_in,
                                    Some((*repo, &grants)),
                                    Wanted::REPOSITORY
                                )
                                .is_err(),
                                "{name} lists nothing ({error:?}) but may read {repo:?}"
                            );
                        }
                    }
                }
            }
        }
        let anonymous = Resolver::with(&Actor::Anonymous, true);
        assert_eq!(anonymous.listing(), Err(Error::Unauthenticated));
        let no_scope = token(OWNER, false, "write:user", None, false);
        assert_eq!(Resolver::with(&no_scope, false).listing(), Err(Error::Forbidden));
    }

    #[test]
    fn only_users_whose_grants_matter_are_viewers() {
        let viewers: Vec<Option<UserId>> = [
            Actor::System,
            Actor::Anonymous,
            user(ADMIN, true),
            token(ADMIN, true, "all", None, false),
            user(OTHER, false),
            token(READER, false, "read:repository", None, true),
        ]
        .iter()
        .map(|actor| Resolver::with(actor, false).viewer())
        .collect();
        assert_eq!(viewers, [None, None, None, None, Some(OTHER), Some(READER)]);
    }

    #[test]
    fn who_may_create_and_purge() {
        #[rustfmt::skip]
        let expected: &[(&str, &str)] = &[
            // actor: any owner (before it is known), own, another user's, an organization the actor owns,
            // one it does not; purge
            ("system",                          "yyyyyy"),
            ("admin",                           "yyyyyy"),
            ("owner",                           "yyFyFF"),
            ("collaborator read",               "yyFyFF"),
            ("collaborator write",              "yyFyFF"),
            ("collaborator admin",              "yyFyFF"),
            ("other",                           "yyFyFF"),
            ("anonymous",                       "UUUUUU"),
            ("owner token all",                 "yyFyFF"),
            ("owner token write:repository",    "yyFyFF"),
            ("owner token read:repository",     "FFFFFF"),
            ("owner token write:issue",         "FFFFFF"),
            ("owner token read-only",           "FFFFFF"),
            ("owner token this repository",     "FFFFFF"),
            ("owner token other repository",    "FFFFFF"),
            ("writer token repository+issue",   "yyFyFF"),
            ("maintainer token read-only",      "FFFFFF"),
            ("reader token this repository",    "FFFFFF"),
            ("other token all",                 "yyFyFF"),
            ("admin token write:repository",    "yyyyyF"),
            ("admin token write:admin",         "FFFFFy"),
        ];
        let short = |result: Result<(), Error>| match result {
            Ok(()) => 'y',
            Err(Error::Forbidden) => 'F',
            Err(Error::Unauthenticated) => 'U',
            Err(other) => panic!("unexpected {other:?}"),
        };
        let actors = actors();
        assert_eq!(actors.len(), expected.len());
        for ((name, actor), (row, want)) in actors.iter().zip(expected) {
            assert_eq!(name, row);
            let me = actor.user_id().unwrap_or(OWNER);
            let someone_else = if me == OTHER { OWNER } else { OTHER };
            let org = |actor_may_create| NewOwner::Organization {
                id: ORG,
                actor_may_create,
            };
            let got: String = [
                create(actor, None),
                create(actor, Some(NewOwner::User(me))),
                create(actor, Some(NewOwner::User(someone_else))),
                create(actor, Some(org(true))),
                create(actor, Some(org(false))),
                purge_trash(actor),
            ]
            .into_iter()
            .map(short)
            .collect();
            assert_eq!(&got, want, "{name}");
        }
    }

    #[test]
    fn who_owns_a_repository() {
        // `owns` (starting a transfer): the owner, an owner of the owning organization, administrators
        // and `System`; never a collaborator, whatever their role.
        let org_owner = Grants {
            org_owner: true,
            org_member: true,
            ..Grants::default()
        };
        let users_repo = subject(Visibility::Public);
        let orgs_repo = Subject {
            owner: ORG,
            ..users_repo
        };
        for (name, actor) in actors() {
            let grants = grants_of(actor.user_id());
            let expected = match &actor {
                Actor::System => true,
                Actor::Anonymous => false,
                _ => actor.user_id() == Some(OWNER) || actor.user_id() == Some(ADMIN),
            };
            assert_eq!(owns(&actor, users_repo, &grants), expected, "{name}");
            let expected = matches!(actor, Actor::System) || actor.user_id() == Some(ADMIN);
            assert_eq!(
                owns(&actor, orgs_repo, &grants),
                expected,
                "{name} on an organization's"
            );
        }
        assert!(owns(&user(OTHER, false), orgs_repo, &org_owner));
        assert!(!owns(&Actor::Anonymous, orgs_repo, &org_owner));
    }

    #[test]
    fn organization_repositories_follow_the_owner_visibility() {
        const ALL: &str = "AAAAAAAAAAAA";
        const READS: &str = "RFRFRFRFRFFF";
        const NONE: &str = "NNNNNNNNNNNN";
        const ANON_PUBLIC: &str = "RURURURURUUU";
        let owner = Grants {
            org_owner: true,
            org_member: true,
            ..Grants::default()
        };
        let member = Grants {
            org_member: true,
            ..Grants::default()
        };
        let reader = Grants {
            collaborator: Some(Role::Read),
            ..Grants::default()
        };
        let none = Grants::default();
        #[rustfmt::skip]
        let expected: &[(&str, Actor, &Grants, OrgVisibility, [&str; 3])] = &[
            // actor, grants, owner visibility: public, internal, private repository
            ("org owner",  user(OTHER, false), &owner,  OrgVisibility::Public,  [ALL, ALL, ALL]),
            ("org owner",  user(OTHER, false), &owner,  OrgVisibility::Limited, [ALL, ALL, ALL]),
            ("org owner",  user(OTHER, false), &owner,  OrgVisibility::Private, [ALL, ALL, ALL]),
            ("member",     user(OTHER, false), &member, OrgVisibility::Public,  [READS, READS, NONE]),
            ("member",     user(OTHER, false), &member, OrgVisibility::Limited, [READS, READS, NONE]),
            ("member",     user(OTHER, false), &member, OrgVisibility::Private, [READS, READS, NONE]),
            ("reader",     user(READER, false), &reader, OrgVisibility::Private, [READS, READS, READS]),
            ("other",      user(OTHER, false), &none,   OrgVisibility::Public,  [READS, READS, NONE]),
            ("other",      user(OTHER, false), &none,   OrgVisibility::Limited, [READS, READS, NONE]),
            ("other",      user(OTHER, false), &none,   OrgVisibility::Private, [NONE, NONE, NONE]),
            ("anonymous",  Actor::Anonymous,   &none,   OrgVisibility::Public,  [ANON_PUBLIC, NONE, NONE]),
            ("anonymous",  Actor::Anonymous,   &none,   OrgVisibility::Limited, [NONE, NONE, NONE]),
            ("anonymous",  Actor::Anonymous,   &none,   OrgVisibility::Private, [NONE, NONE, NONE]),
            ("admin",      user(ADMIN, true),  &none,   OrgVisibility::Private, [ALL, ALL, ALL]),
            ("other token", token(OTHER, false, "all", None, false), &none, OrgVisibility::Private,
                [NONE, NONE, NONE]),
            ("owner token", token(OTHER, false, "read:repository", None, false), &owner,
                OrgVisibility::Private, ["RFFFRFRFRFRF", "RFNNRFRFRFRF", "RFNNRFRFRFRF"]),
        ];
        for (name, actor, grants, owner_visibility, cells) in expected {
            for (visibility, want) in [Visibility::Public, Visibility::Internal, Visibility::Private]
                .into_iter()
                .zip(cells)
            {
                let repo = Subject {
                    owner: ORG,
                    owner_visibility: *owner_visibility,
                    ..subject(visibility)
                };
                let got = row(actor, false, repo, grants);
                assert_eq!(&got, want, "{name}, {owner_visibility:?}, {visibility:?}");
            }
        }
    }
}
