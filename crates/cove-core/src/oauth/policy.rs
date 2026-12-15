//! Permissions of applications and grants: the only place that decides who may do what.
//!
//! | Action | Allowed to |
//! |---|---|
//! | See, create, change and delete the applications of a user | that user, administrators and `System`; a token needs `read:user` / `write:user` (`read:admin` / `write:admin` for another user's) |
//! | The same for an organization | its owners, administrators and `System`; a token needs `read:organization` / `write:organization` |
//! | The same for the instance's applications | administrators and `System`; a token needs `read:admin` / `write:admin` |
//! | List and revoke grants | the user whose they are, administrators and `System`; a token needs `read:user` / `write:user` |
//! | Authorize an application (the flow) | a signed-in user in a browser session, nobody else |
//!
//! A write scope never works with a read-only token. Whoever may not see an application or grant learns
//! `NotFound`.

use cove_store::ids::UserId;

use super::applications::OwnerKind;
use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::error::Error;

/// Where an application belongs, resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    pub(crate) kind: OwnerKind,
    pub(crate) id: Option<UserId>,
}

/// The user an actor acts as, if it is one (`None` for `System`).
pub(crate) fn acting_user(actor: &Actor) -> Result<Option<UserId>, Error> {
    match actor {
        Actor::System => Ok(None),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) => Ok(Some(user.id())),
        Actor::Token(token) => Ok(Some(token.user())),
    }
}

/// Whether the actor may read (`Access::Read`) or change (`Access::Write`) the applications of `owner`.
/// `owns_org`: the acting user owns the organization (only asked for organizations).
///
/// `existing`: the application exists already (a lookup by id): whoever is not entitled learns `NotFound`.
/// Otherwise (listing, creating) an instance's applications answer `Forbidden` to a user who is no
/// administrator, and a user or organization the actor may not act for answers `NotFound`.
pub(crate) fn owner_access(
    actor: &Actor,
    owner: Owner,
    owns_org: bool,
    access: Access,
    existing: bool,
) -> Result<(), Error> {
    let Some(user) = acting_user(actor)? else {
        return Ok(()); // System
    };
    let is_admin = match actor {
        Actor::User(user) => user.is_admin(),
        Actor::Token(token) => token.is_admin(),
        _ => false,
    };
    let entitled = match (owner.kind, owner.id) {
        (OwnerKind::User, Some(id)) => id == user || is_admin,
        (OwnerKind::Organization, Some(_)) => is_admin || owns_org,
        (OwnerKind::Instance, _) => is_admin,
        _ => false,
    };
    finish(actor, owner, user, access, existing, entitled)
}

fn finish(
    actor: &Actor,
    owner: Owner,
    user: UserId,
    access: Access,
    existing: bool,
    entitled: bool,
) -> Result<(), Error> {
    if !entitled {
        return Err(match (owner.kind, existing) {
            (OwnerKind::Instance, false) => Error::Forbidden,
            _ => Error::NotFound,
        });
    }
    let category = match (owner.kind, owner.id) {
        (OwnerKind::User, Some(id)) if id == user => ScopeCategory::User,
        (OwnerKind::Organization, _) => ScopeCategory::Organization,
        _ => ScopeCategory::Admin,
    };
    actor.require_scope(Scope::Category(access, category))
}

/// Read or change the grants of `owner`: the user, administrators and `System`.
pub(crate) fn grant_access(actor: &Actor, owner: UserId, access: Access) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.id() == owner || user.is_admin() => Ok(()),
        Actor::Token(token)
            if (token.user() == owner && token.permits(ScopeCategory::User, access))
                || (token.is_admin() && token.permits(ScopeCategory::Admin, access)) =>
        {
            Ok(())
        }
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Like [`grant_access`] for a grant that exists: whoever may not read it learns `NotFound`.
pub(crate) fn grant_access_existing(actor: &Actor, owner: UserId, access: Access) -> Result<(), Error> {
    match grant_access(actor, owner, access) {
        Err(Error::Forbidden) if grant_access(actor, owner, Access::Read).is_err() => Err(Error::NotFound),
        other => other,
    }
}
