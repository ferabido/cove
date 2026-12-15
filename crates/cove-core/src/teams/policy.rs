//! Permissions of teams and membership: the only place that decides who may see or change the teams
//! and the members of an organization. What a team grants on repositories is decided in
//! `repos::access`.
//!
//! | Action | Allowed to |
//! |---|---|
//! | See the teams of an organization, a team, its members and its repository list | members of the organization (those in one of its teams), administrators and `System`; a token needs `read:organization` |
//! | Create, change and delete teams; add and remove team members; change a team's repository list; remove a member from the organization | owners of the organization (the owners team), administrators and `System`; a token needs `write:organization`, not read-only |
//! | Leave a team or the organization | the member themself (not `System`); a token as for changes |
//! | List the members of an organization | everyone who sees the organization: its members, administrators and `System` see every member, everyone else the public memberships only |
//! | Make one's membership public | the member themself, administrators and `System` |
//! | Conceal a membership | the member themself, owners, administrators and `System` |
//!
//! Teams of an organization the actor may not see answer `NotFound`, and so does a team of an
//! organization the actor sees but is no member of; the team list of such an organization is
//! `Forbidden`.

use cove_store::ids::UserId;

use crate::actor::Actor;
use crate::error::Error;

/// Whether the actor is an administrator of the instance or `System`.
pub(crate) fn is_admin(actor: &Actor) -> bool {
    match actor {
        Actor::System => true,
        Actor::Anonymous | Actor::DeployKey(_) => false,
        Actor::User(user) => user.is_admin(),
        Actor::Token(token) => token.is_admin(),
    }
}

/// Whether the actor sees the teams of an organization of which its user is a `member` or not.
pub(crate) fn sees_teams(actor: &Actor, member: bool) -> bool {
    is_admin(actor) || (member && actor.user_id().is_some())
}

/// Whether the actor sees every membership of an organization (public and concealed).
pub(crate) fn sees_all_members(actor: &Actor, member: bool) -> bool {
    sees_teams(actor, member)
}

/// The user who leaves (a team or the organization): the actor's own, after `orgs::policy::write`.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (`System`, who is nobody's member).
pub(crate) fn leaver(actor: &Actor) -> Result<UserId, Error> {
    match actor {
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::System => Err(Error::Forbidden),
        Actor::User(user) => Ok(user.id()),
        Actor::Token(token) => Ok(token.user()),
    }
}

/// Make the membership of `member` public (`public`) or conceal it, as an actor that owns the
/// organization (`owner`) or not.
///
/// Errors: `Forbidden`.
pub(crate) fn set_member_visibility(
    actor: &Actor,
    owner: bool,
    member: UserId,
    public: bool,
) -> Result<(), Error> {
    if is_admin(actor) || actor.user_id() == Some(member) || (owner && !public) {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::UserActor;

    #[test]
    fn who_sees_and_who_changes_memberships() {
        let me = UserId::new(1);
        let other = UserId::new(2);
        let user = Actor::User(UserActor::new(me, false));
        let admin = Actor::User(UserActor::new(UserId::new(3), true));
        assert!(sees_teams(&user, true));
        assert!(!sees_teams(&user, false));
        assert!(sees_teams(&admin, false));
        assert!(sees_teams(&Actor::System, false));
        assert!(!sees_teams(&Actor::Anonymous, true));
        // Publishing: oneself only (and administrators); concealing: owners too.
        assert!(set_member_visibility(&user, false, me, true).is_ok());
        assert!(set_member_visibility(&user, true, other, true).is_err());
        assert!(set_member_visibility(&user, true, other, false).is_ok());
        assert!(set_member_visibility(&user, false, other, false).is_err());
        assert!(set_member_visibility(&admin, false, other, true).is_ok());
        assert_eq!(leaver(&Actor::System), Err(Error::Forbidden));
        assert_eq!(leaver(&Actor::Anonymous), Err(Error::Unauthenticated));
        assert_eq!(leaver(&user), Ok(me));
    }
}
