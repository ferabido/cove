//! Permissions of the access token domain: the only place that decides who may do what with tokens.
//!
//! | Action | Allowed to |
//! |---|---|
//! | List, create and revoke the own tokens | the user; a token needs `read:user` to list and `write:user` to create or revoke (so a read-only token never creates or revokes) |
//! | List, create and revoke any user's tokens | administrators and `System`; a token needs `read:admin` or `write:admin` and an administrator |
//! | Create a token with scopes, a repository restriction or a read-only flag | a token actor only within its own: no scope it lacks, a restricted token only restricted to a subset of its repositories |
//!
//! Resolving a presented token value ([`super::authenticate_token`]) needs no permission: the value decides.

use cove_store::ids::{RepoId, UserId};

use crate::actor::{Access, Actor, ScopeCategory, Scopes};
use crate::error::Error;

/// Anything about tokens needs a signed-in actor (`Unauthenticated` for anonymous ones).
pub(crate) fn signed_in(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) | Actor::System => Ok(()),
    }
}

/// Read (`Access::Read`) or change (`Access::Write`) the tokens of `owner`.
pub(crate) fn access(actor: &Actor, owner: UserId, access: Access) -> Result<(), Error> {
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

/// Like [`access`], but for a token that exists: whoever may not even read the owner's tokens learns
/// `NotFound`, not that the token exists.
pub(crate) fn access_existing(actor: &Actor, owner: UserId, wanted: Access) -> Result<(), Error> {
    match access(actor, owner, wanted) {
        Err(Error::Forbidden) if access(actor, owner, Access::Read).is_err() => Err(Error::NotFound),
        other => other,
    }
}

/// A token actor may only hand out what it has itself.
pub(crate) fn may_grant(actor: &Actor, scopes: Scopes, repositories: Option<&[RepoId]>) -> Result<(), Error> {
    let Actor::Token(token) = actor else {
        return Ok(());
    };
    if !token.scopes().contains(scopes) {
        return Err(Error::Forbidden);
    }
    if let Some(own) = token.repositories() {
        // A restricted token cannot make an unrestricted one, nor widen the restriction.
        match repositories {
            Some(list) if list.iter().all(|repo| own.contains(repo)) => {}
            _ => return Err(Error::Forbidden),
        }
    }
    Ok(())
}
