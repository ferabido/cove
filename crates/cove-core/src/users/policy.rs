//! Permissions of the users domain: the only place that decides who may do what with user accounts.
//! Services of this domain call these functions; they never look at an actor's scopes themselves.
//!
//! | Action | Allowed to |
//! |---|---|
//! | Read profiles, list users | everyone; a token needs `read:user` (or `read:admin` as an administrator) |
//! | See private fields (e-mail, administrator flag, state) | the user themself and administrators; tokens need `read:user` for their own account, `read:admin` for others |
//! | Manage users (create, ...) | administrators and `System`; a token needs `write:admin` and an administrator |

use cove_store::ids::UserId;

use crate::actor::{Access, Actor, ScopeCategory};
use crate::error::Error;

/// Create users and change what only administrators may change.
pub(crate) fn manage(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::User(user) if user.is_admin() => Ok(()),
        Actor::Token(token) if token.is_admin() && token.permits(ScopeCategory::Admin, Access::Write) => {
            Ok(())
        }
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Read profiles and list users. Profiles are public (user visibility settings come with discovery,
/// E05.8).
pub(crate) fn read(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::Anonymous | Actor::System | Actor::User(_) => Ok(()),
        Actor::Token(token)
            if token.permits(ScopeCategory::User, Access::Read)
                || (token.is_admin() && token.permits(ScopeCategory::Admin, Access::Read)) =>
        {
            Ok(())
        }
        Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Whether the actor sees the private fields of `user`'s account.
pub(crate) fn sees_private(actor: &Actor, user: UserId) -> bool {
    match actor {
        Actor::System => true,
        Actor::Anonymous => false,
        Actor::User(own) => own.is_admin() || own.id() == user,
        Actor::Token(token) => {
            (token.user() == user && token.permits(ScopeCategory::User, Access::Read))
                || (token.is_admin() && token.permits(ScopeCategory::Admin, Access::Read))
        }
    }
}
