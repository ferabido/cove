//! Permissions of the session domain: the only place that decides who may do what with sessions.
//!
//! | Action | Allowed to |
//! |---|---|
//! | Sign in, resolve a session value, sign out | anyone: the password or the session value decides |
//! | List the own sessions | the user; a token needs `read:user` |
//! | End the own sessions (one or all) | the user; a token needs `write:user` |
//! | End any user's sessions | administrators and `System`; a token needs `write:admin` and an administrator |
//! | Purge ended sessions of all users | `System` (the periodic job) |

use cove_store::ids::UserId;

use crate::actor::{Access, Actor, ScopeCategory};
use crate::error::Error;

/// Anything about the sessions of a user needs a signed-in actor (`Unauthenticated` for anonymous ones).
pub(crate) fn signed_in(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) | Actor::System => Ok(()),
    }
}

/// End the sessions of `owner`.
pub(crate) fn access(actor: &Actor, owner: UserId) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.id() == owner || user.is_admin() => Ok(()),
        Actor::Token(token)
            if (token.user() == owner && token.permits(ScopeCategory::User, Access::Write))
                || (token.is_admin() && token.permits(ScopeCategory::Admin, Access::Write)) =>
        {
            Ok(())
        }
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Read the sessions of `owner`: like [`access`], but a token needs `read` only.
pub(crate) fn access_read(actor: &Actor, owner: UserId) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.id() == owner || user.is_admin() => Ok(()),
        Actor::Token(token)
            if (token.user() == owner && token.permits(ScopeCategory::User, Access::Read))
                || (token.is_admin() && token.permits(ScopeCategory::Admin, Access::Read)) =>
        {
            Ok(())
        }
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Like [`access`], for a session that exists: whoever may not end it learns `NotFound`, not that it
/// exists.
pub(crate) fn access_existing(actor: &Actor, owner: UserId) -> Result<(), Error> {
    match access(actor, owner) {
        Err(Error::Forbidden) => Err(Error::NotFound),
        other => other,
    }
}

/// Only the server itself.
pub(crate) fn system(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}
