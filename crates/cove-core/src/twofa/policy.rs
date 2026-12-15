//! Permissions of the two-factor domain: the only place that decides who may do what.
//!
//! | Action | Allowed to |
//! |---|---|
//! | Set up, change and remove the own second factors, read the own status | the signed-in user (not a token: a token must not weaken the account it belongs to) |
//! | Ask whether a user may use the password for git | `System` (the transport), the user, administrators |
//! | Remove all second factors of a user (lost device) | administrators and `System` |
//! | Purge ended pending sign-ins | `System` |

use cove_store::ids::UserId;

use crate::actor::Actor;
use crate::error::Error;

/// The user who acts for their own account.
pub(crate) fn own(actor: &Actor) -> Result<UserId, Error> {
    match actor {
        Actor::User(user) => Ok(user.id()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::Token(_) | Actor::System => Err(Error::Forbidden),
    }
}

/// Reading a fact about `user`'s account.
pub(crate) fn about(actor: &Actor, user: UserId) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::User(own) if own.id() == user || own.is_admin() => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Administrators and `System`.
pub(crate) fn administer(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::User(user) if user.is_admin() => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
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
