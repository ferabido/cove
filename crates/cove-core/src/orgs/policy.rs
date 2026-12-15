//! Permissions of the organizations domain: the only place that decides who may see or change an
//! organization. Creating repositories in an organization is a repository decision
//! (`repos::access::create`).
//!
//! | Action | Allowed to |
//! |---|---|
//! | See an organization (get, list, search) | `public`: everyone (anonymous visitors only while the instance does not require signing in); `limited`: signed-in users; `private`: its members (those in one of its teams); administrators and `System` see every one. A token needs `read:organization` |
//! | Create an organization (the acting user is its first owner) | every user while `users_may_create_organizations` is on, administrators always, `System` (naming the owner); a token needs `write:organization`, not read-only |
//! | Create one with another user as its first owner | administrators and `System` |
//! | Change and delete an organization | its owners (the members of its owners team), administrators and `System`; a token needs `write:organization`, not read-only |
//!
//! An organization the actor may not see answers `NotFound`, also to those who would change it.

use cove_store::ids::UserId;
use cove_store::orgs::OrgsVisible;

use super::OrgVisibility;
use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::error::Error;

/// Read organizations: anonymous actors unless the instance requires signing in; a token needs
/// `read:organization`.
pub(crate) fn read(actor: &Actor, require_sign_in: bool) -> Result<(), Error> {
    match actor {
        Actor::Anonymous if require_sign_in => Err(Error::Unauthenticated),
        Actor::Token(_) => actor.require_scope(Scope::Category(Access::Read, ScopeCategory::Organization)),
        Actor::Anonymous | Actor::User(_) | Actor::System => Ok(()),
        Actor::DeployKey(_) => Err(Error::Forbidden),
    }
}

/// Change organizations at all (before the organization is looked at): a signed-in actor; a token needs
/// `write:organization` and must not be read-only.
pub(crate) fn write(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::Token(_) => actor.require_scope(Scope::Category(Access::Write, ScopeCategory::Organization)),
        Actor::User(_) | Actor::System => Ok(()),
    }
}

/// Whether the actor sees an organization of `visibility` of which its user is a `member` or not (Gitea's
/// `HasOrgOrUserVisible`; anonymous actors on an instance that requires signing in are refused before).
// Ported from Gitea (MIT), models/organization/org.go (`HasOrgOrUserVisible`), see THIRD-PARTY-NOTICES.md.
pub(crate) fn sees(actor: &Actor, visibility: OrgVisibility, member: bool) -> bool {
    match actor {
        Actor::System => true,
        Actor::Anonymous => visibility == OrgVisibility::Public,
        Actor::User(user) if user.is_admin() => true,
        Actor::Token(token) if token.is_admin() => true,
        Actor::User(_) | Actor::Token(_) => visibility != OrgVisibility::Private || member,
        // A deploy key knows no organization.
        Actor::DeployKey(_) => false,
    }
}

/// The SQL twin of [`sees`] for lists, after [`read`] passed.
pub(crate) fn listing(actor: &Actor) -> OrgsVisible {
    match actor {
        Actor::System => OrgsVisible::All,
        Actor::Anonymous | Actor::DeployKey(_) => OrgsVisible::Public,
        Actor::User(user) if user.is_admin() => OrgsVisible::All,
        Actor::Token(token) if token.is_admin() => OrgsVisible::All,
        Actor::User(user) => OrgsVisible::SignedIn(user.id()),
        Actor::Token(token) => OrgsVisible::SignedIn(token.user()),
    }
}

/// Create an organization, after [`write`] passed: `Forbidden` for a user who is no administrator while
/// the instance does not let users create organizations.
pub(crate) fn create(actor: &Actor, users_may_create: bool) -> Result<(), Error> {
    let is_admin = match actor {
        Actor::System => true,
        Actor::Anonymous => return Err(Error::Unauthenticated),
        Actor::DeployKey(_) => return Err(Error::Forbidden),
        Actor::User(user) => user.is_admin(),
        Actor::Token(token) => token.is_admin(),
    };
    if is_admin || users_may_create {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}

/// Make another user than oneself the first owner of a new organization: administrators and `System`.
pub(crate) fn create_for(actor: &Actor, owner: UserId) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.is_admin() || user.id() == owner => Ok(()),
        Actor::Token(token) if token.is_admin() || token.user() == owner => Ok(()),
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Change or delete an organization the actor sees, of which its user is an `owner` or not, after
/// [`write`] passed.
pub(crate) fn manage(actor: &Actor, owner: bool) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.is_admin() || owner => Ok(()),
        Actor::Token(token) if token.is_admin() || owner => Ok(()),
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// The user whose ownership and membership are read with organizations.
pub(crate) fn viewer(actor: &Actor) -> Option<UserId> {
    actor.user_id()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TokenId;
    use crate::actor::{Scopes, TokenActor, UserActor};

    fn user(id: i64, is_admin: bool) -> Actor {
        Actor::User(UserActor::new(UserId::new(id), is_admin))
    }

    fn token(id: i64, is_admin: bool, scopes: &str, read_only: bool) -> Actor {
        Actor::Token(TokenActor::new(
            UserId::new(id),
            is_admin,
            TokenId::new(1),
            Scopes::parse(scopes).unwrap(),
            None,
            read_only,
        ))
    }

    #[test]
    fn who_sees_an_organization() {
        use OrgVisibility::{Limited, Private, Public};
        // Per actor: public, limited, private (not a member), private (a member).
        #[rustfmt::skip]
        let expected: &[(&str, Actor, [bool; 4])] = &[
            ("system",       Actor::System,                  [true, true, true, true]),
            ("anonymous",    Actor::Anonymous,               [true, false, false, false]),
            ("user",         user(1, false),                 [true, true, false, true]),
            ("admin",        user(2, true),                  [true, true, true, true]),
            ("token",        token(1, false, "read:organization", false), [true, true, false, true]),
            ("admin token",  token(2, true, "read:organization", false),  [true, true, true, true]),
        ];
        for (name, actor, want) in expected {
            let got = [
                sees(actor, Public, false),
                sees(actor, Limited, false),
                sees(actor, Private, false),
                sees(actor, Private, true),
            ];
            assert_eq!(&got, want, "{name}");
        }
    }

    #[test]
    fn who_may_read_create_and_manage() {
        let short = |result: Result<(), Error>| match result {
            Ok(()) => 'y',
            Err(Error::Forbidden) => 'F',
            Err(Error::Unauthenticated) => 'U',
            Err(other) => panic!("unexpected {other:?}"),
        };
        // read (open instance), read (sign-in required), write, create (users may), create (users may
        // not), create for another user, manage as owner, manage as non-owner.
        #[rustfmt::skip]
        let expected: &[(&str, Actor, &str)] = &[
            ("system",              Actor::System,                                  "yyyyyyyy"),
            ("anonymous",           Actor::Anonymous,                               "yUUUUUUU"),
            ("user",                user(1, false),                                 "yyyyFFyF"),
            ("admin",               user(2, true),                                  "yyyyyyyy"),
            ("token all",           token(1, false, "all", false),                  "yyyyFFyF"),
            ("token read:org",      token(1, false, "read:organization", false),    "yyFyFFyF"),
            ("token write:repo",    token(1, false, "write:repository", false),     "FFFyFFyF"),
            ("read-only token",     token(1, false, "all", true),                   "yyFyFFyF"),
            ("admin token",         token(2, true, "write:organization", false),    "yyyyyyyy"),
        ];
        for (name, actor, want) in expected {
            let got: String = [
                read(actor, false),
                read(actor, true),
                write(actor),
                create(actor, true),
                create(actor, false),
                create_for(actor, UserId::new(99)),
                manage(actor, true),
                manage(actor, false),
            ]
            .into_iter()
            .map(short)
            .collect();
            assert_eq!(&got, want, "{name}");
        }
    }
}
