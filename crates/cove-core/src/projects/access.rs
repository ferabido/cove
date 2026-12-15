//! Who may see and change a project, and which cards a viewer sees (E21.1).
//!
//! | Owner | Read | Change (columns, cards, the project) |
//! |---|---|---|
//! | A repository | whoever may read its issues unit | whoever writes its issues unit, not while it is archived |
//! | An organization | whoever sees the organization (`orgs::policy::sees`) | its owners, administrators, `System`, and members of a team with write access to issues |
//! | A user | that user, administrators and `System` | that user, administrators and `System` |
//!
//! A token needs `read:issue` to read and `write:issue` (not read-only) to change; anonymous visitors read
//! the projects of public repositories and public organizations. What the actor may not see answers
//! `NotFound`: a project, a repository, an organization or a user project that belongs to someone else.
//!
//! The **cards** of an organization or user project can come from several repositories: a viewer sees
//! only those whose issue they may read (the visibility of the issue lists, `Where::Visible`); a
//! repository project shows all its cards to everyone who reads it.

use cove_store::ids::{ProjectId, RepoId, UserId};
use cove_store::issues::Where;
use cove_store::orgs as org_store;
use cove_store::projects::{self as store, ProjectRow};
use cove_store::users as user_store;

use crate::actor::{Access as Level, Actor, Scope, ScopeCategory};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::policy;
use crate::orgs::{OrgRef, OrgVisibility, policy as org_policy};
use crate::repos::access::{Db, Listing, Resolver, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::teams::policy::is_admin;
use crate::users::UserRef;

/// What a project belongs to, as named by a caller.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectOwner {
    /// A repository.
    Repository(RepoRef),
    /// An organization.
    Organization(OrgRef),
    /// A user.
    User(UserRef),
}

/// What a project belongs to, kind only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectScope {
    /// A repository.
    Repository,
    /// An organization.
    Organization,
    /// A user.
    User,
}

impl ProjectScope {
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Repository => "repository",
            Self::Organization => "organization",
            Self::User => "user",
        }
    }

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "repository" => Ok(Self::Repository),
            "organization" => Ok(Self::Organization),
            "user" => Ok(Self::User),
            other => {
                tracing::error!(scope = other, "unknown project scope in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// The checked owner of a project: what the actor may do with it.
pub(crate) struct Access {
    /// The kind of owner.
    pub scope: ProjectScope,
    /// The repository of a repository project.
    pub repository: Option<RepoId>,
    /// The user or organization that owns the project (the owner of the repository for a repository
    /// project).
    pub owner: UserId,
    /// `Ok` when the actor may change things, else the refusal.
    pub write: Result<(), Error>,
}

impl Access {
    /// The refusal of changes, or `Ok`.
    pub(crate) fn may_write(&self) -> Result<(), Error> {
        self.write.clone()
    }
}

/// The cards a viewer sees: one repository, or what the actor's listing shows.
pub(crate) struct Viewer {
    repository: Option<RepoId>,
    listing: Option<Listing>,
}

impl Viewer {
    /// The filter for the store.
    pub(crate) fn filter(&self) -> Where<'_> {
        match (&self.repository, &self.listing) {
            (Some(repo), _) => Where::Repository(*repo),
            (None, Some(listing)) => Where::Visible {
                visible: listing.visible,
                only: listing.only.as_deref(),
            },
            // Not reachable: `viewer` always sets one of the two.
            (None, None) => Where::Visible {
                visible: cove_store::repos::Visible::Public,
                only: Some(&[]),
            },
        }
    }
}

fn reborrow<'a>(db: &'a mut Db<'_>) -> Db<'a> {
    match db {
        Db::Reader(store) => Db::Reader(store),
        Db::Tx(tx) => Db::Tx(tx),
    }
}

/// The scope of the token for reading projects of organizations and users.
fn read_scope(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::Token(_) => actor.require_scope(Scope::Category(Level::Read, ScopeCategory::Issue)),
        _ => Ok(()),
    }
}

/// Changes by an actor that is signed in and has the token scope.
fn write_scope(actor: &Actor) -> Result<(), Error> {
    actor.require_scope(Scope::Category(Level::Write, ScopeCategory::Issue))
}

/// The checked owner `owner` names.
///
/// Errors: `NotFound` when it does not exist or the actor may not see it (and for a user's projects when
/// the actor is not that user).
pub(crate) async fn owner_access(
    ctx: &Ctx,
    actor: &Actor,
    mut db: Db<'_>,
    owner: &ProjectOwner,
) -> Result<Access, Error> {
    match owner {
        ProjectOwner::Repository(repo) => {
            let mut resolver = Resolver::new(ctx, actor);
            let row = resolver.load(reborrow(&mut db), repo).await?;
            let granted = resolver
                .authorize(reborrow(&mut db), row, Wanted::read(Unit::Issues))
                .await?;
            Ok(Access {
                scope: ProjectScope::Repository,
                repository: Some(granted.row().id),
                owner: granted.row().owner_id,
                write: policy::organize(actor, &granted, Unit::Issues),
            })
        }
        ProjectOwner::Organization(org) => {
            read_scope(actor)?;
            let viewer = org_policy::viewer(actor);
            let row = match (&mut db, org) {
                (Db::Reader(store), OrgRef::Id(id)) => org_store::get(store.reader(), *id, viewer).await?,
                (Db::Tx(tx), OrgRef::Id(id)) => org_store::get(&mut **tx, *id, viewer).await?,
                (Db::Reader(store), OrgRef::Name(name)) => {
                    org_store::get_by_lower_name(
                        store.reader(),
                        &crate::users::rules::lower_name(name),
                        viewer,
                    )
                    .await?
                }
                (Db::Tx(tx), OrgRef::Name(name)) => {
                    org_store::get_by_lower_name(&mut **tx, &crate::users::rules::lower_name(name), viewer)
                        .await?
                }
            };
            let row = row.ok_or(Error::NotFound)?;
            let visibility = OrgVisibility::from_db(&row.visibility)?;
            if !org_policy::sees(actor, visibility, row.viewer_member || row.viewer_owner) {
                return Err(Error::NotFound);
            }
            let write = org_write(actor, &mut db, row.id, row.viewer_owner).await;
            Ok(Access {
                scope: ProjectScope::Organization,
                repository: None,
                owner: row.id,
                write,
            })
        }
        ProjectOwner::User(user) => {
            read_scope(actor)?;
            let row = match (&mut db, user) {
                (Db::Reader(store), UserRef::Id(id)) => user_store::get(store.reader(), *id).await?,
                (Db::Tx(tx), UserRef::Id(id)) => user_store::get(&mut **tx, *id).await?,
                (Db::Reader(store), UserRef::Name(name)) => {
                    user_store::get_by_lower_name(store.reader(), &crate::users::rules::lower_name(name))
                        .await?
                }
                (Db::Tx(tx), UserRef::Name(name)) => {
                    user_store::get_by_lower_name(&mut **tx, &crate::users::rules::lower_name(name)).await?
                }
            };
            let row = row.ok_or(Error::NotFound)?;
            if !(is_admin(actor) || actor.user_id() == Some(row.id)) {
                return Err(Error::NotFound);
            }
            Ok(Access {
                scope: ProjectScope::User,
                repository: None,
                owner: row.id,
                write: write_scope(actor),
            })
        }
    }
}

/// May the actor change the projects of the organization `org`: owners, administrators, `System`, and
/// members of a team with write access to issues.
async fn org_write(actor: &Actor, db: &mut Db<'_>, org: UserId, owner: bool) -> Result<(), Error> {
    write_scope(actor)?;
    if is_admin(actor) || owner {
        return Ok(());
    }
    let user = actor.user_id().ok_or(Error::Unauthenticated)?;
    let writes = match db {
        Db::Reader(store) => store::team_writes_issues(store.reader(), org, user).await?,
        Db::Tx(tx) => store::team_writes_issues(&mut **tx, org, user).await?,
    };
    if writes { Ok(()) } else { Err(Error::Forbidden) }
}

/// The project `id` and the checked access to it.
///
/// Errors: `NotFound` (none, or not seen).
pub(crate) async fn open(
    ctx: &Ctx,
    actor: &Actor,
    mut db: Db<'_>,
    id: ProjectId,
) -> Result<(ProjectRow, Access), Error> {
    let row = match &mut db {
        Db::Reader(store) => store::get(store.reader(), id).await?,
        Db::Tx(tx) => store::get(&mut **tx, id).await?,
    };
    let row = row.ok_or(Error::NotFound)?;
    let owner = match (row.repository_id, row.owner_id) {
        (Some(repo), _) => ProjectOwner::Repository(RepoRef::Id(repo)),
        (None, Some(owner)) => match ProjectScope::from_db(&row.scope)? {
            ProjectScope::Organization => ProjectOwner::Organization(OrgRef::Id(owner)),
            _ => ProjectOwner::User(UserRef::Id(owner)),
        },
        (None, None) => return Err(Error::Internal),
    };
    let access = owner_access(ctx, actor, db, &owner).await?;
    Ok((row, access))
}

/// What the actor sees of the cards of a project.
///
/// A token without `read:repository` sees no cards of organization and user projects (it cannot read any
/// repository); anonymous actors on an instance that requires signing in cannot get here.
pub(crate) fn viewer(ctx: &Ctx, actor: &Actor, access: &Access) -> Result<Viewer, Error> {
    if let Some(repo) = access.repository {
        return Ok(Viewer {
            repository: Some(repo),
            listing: None,
        });
    }
    let resolver = Resolver::new(ctx, actor);
    let listing = match resolver.listing() {
        Ok(listing) => listing,
        Err(Error::Forbidden) => Listing {
            visible: cove_store::repos::Visible::Public,
            only: Some(std::sync::Arc::from(Vec::new())),
        },
        Err(error) => return Err(error),
    };
    Ok(Viewer {
        repository: None,
        listing: Some(listing),
    })
}
