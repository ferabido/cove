//! Permissions of the SSH key domain: the only place that decides who may do what with keys.
//!
//! | Action | Allowed to |
//! |---|---|
//! | List, add and delete the own keys | the user; a token needs `read:user` to list and `write:user` to add or delete |
//! | List, add and delete any user's keys | administrators and `System`; a token needs `read:admin` or `write:admin` and an administrator |
//!
//! Resolving a presented key ([`super::authenticate`]) needs no permission: the key decides.

use cove_store::ids::UserId;

use crate::actor::{Access, Actor, ScopeCategory};
use crate::error::Error;

/// Anything about keys needs a signed-in actor (`Unauthenticated` for anonymous ones).
pub(crate) fn signed_in(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) | Actor::System => Ok(()),
    }
}

/// Read (`Access::Read`) or change (`Access::Write`) the keys of `owner`.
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

/// Like [`access`], but for a key that exists: whoever may not even read the owner's keys learns
/// `NotFound`, not that the key exists.
pub(crate) fn access_existing(actor: &Actor, owner: UserId, wanted: Access) -> Result<(), Error> {
    match access(actor, owner, wanted) {
        Err(Error::Forbidden) if access(actor, owner, Access::Read).is_err() => Err(Error::NotFound),
        other => other,
    }
}
