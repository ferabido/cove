//! Permissions of the users domain: the only place that decides who may do what with user accounts.
//! Services of this domain call these functions; they never look at an actor's scopes themselves.
//!
//! | Action | Allowed to |
//! |---|---|
//! | Read profiles, list users | everyone; a token needs `read:user` (or `read:admin` as an administrator) |
//! | See private fields (e-mail, administrator flag, state) | the user themself and administrators; tokens need `read:user` for their own account, `read:admin` for others |
//! | Change the own profile and password | the user; a token needs `write:user` |
//! | Manage users (create, disable, enable, administrator flag, set passwords, hashing parameters) | administrators and `System`; a token needs `write:admin` and an administrator |
//! | Act as another user | `System` only |
//! | Create an administrator ([`create_admin`](super::create_admin); on an instance without one it is the bootstrap, with a token) | administrators and `System` (as managing users) |
//! | Bootstrap the first administrator ([`bootstrap_admin`](super::bootstrap_admin)) | `System` only: the wiring and local administration |
//! | Ask whether an administrator exists | everyone: a fresh instance shows its setup page to anyone |
//!
//! Signing in needs no permission: the password decides.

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
        Actor::DeployKey(_) => Err(Error::Forbidden),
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
        Actor::Token(_) | Actor::DeployKey(_) => Err(Error::Forbidden),
    }
}

/// Whether the actor sees the private fields of `user`'s account.
pub(crate) fn sees_private(actor: &Actor, user: UserId) -> bool {
    match actor {
        Actor::System => true,
        Actor::Anonymous | Actor::DeployKey(_) => false,
        Actor::User(own) => own.is_admin() || own.id() == user,
        Actor::Token(token) => {
            (token.user() == user && token.permits(ScopeCategory::User, Access::Read))
                || (token.is_admin() && token.permits(ScopeCategory::Admin, Access::Read))
        }
    }
}

/// Whether the actor sees every account, with disabled ones and e-mail addresses, in searches
/// (discovery): administrators, `System` and an administrator's token with `read:admin`.
pub(crate) fn sees_all(actor: &Actor) -> bool {
    match actor {
        Actor::System => true,
        Actor::User(user) => user.is_admin(),
        Actor::Token(token) => token.is_admin() && token.permits(ScopeCategory::Admin, Access::Read),
        Actor::Anonymous | Actor::DeployKey(_) => false,
    }
}

/// Changing anything needs a signed-in actor: `Unauthenticated` for anonymous ones, checked before the
/// target is looked up.
pub(crate) fn signed_in(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) | Actor::System => Ok(()),
    }
}

/// Change `user`'s profile or password: the user themself, or whoever may [`manage`] users.
pub(crate) fn update(actor: &Actor, user: UserId) -> Result<(), Error> {
    match actor {
        Actor::User(own) if own.id() == user => Ok(()),
        Actor::Token(token) if token.user() == user && token.permits(ScopeCategory::User, Access::Write) => {
            Ok(())
        }
        _ => manage(actor),
    }
}

/// Obtain the actor of another user.
pub(crate) fn act_for_others(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Bootstrap the first administrator.
pub(crate) fn bootstrap(actor: &Actor) -> Result<(), Error> {
    act_for_others(actor)
}
