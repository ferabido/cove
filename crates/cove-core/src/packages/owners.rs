//! Owners of packages and the permission decision (see the table in the module documentation of
//! [`crate::packages`]): the only place that decides who may read or change an owner's packages.

use cove_store::ids::UserId;
use cove_store::packages as store;
use cove_store::users::OwnerRow;
use serde::Serialize;

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::orgs::OrgVisibility;

/// User or organization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKind {
    /// A user.
    User,
    /// An organization.
    Organization,
}

/// The owner of a package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OwnerInfo {
    /// The id (a user id: organizations are rows of `users`).
    pub id: UserId,
    /// The name.
    pub name: String,
    /// User or organization.
    pub kind: OwnerKind,
}

/// An owner the actor may read, or read and write (as asked for).
#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    pub(crate) row: OwnerRow,
}

impl Resolved {
    pub(crate) fn info(&self) -> OwnerInfo {
        OwnerInfo {
            id: self.row.id,
            name: self.row.name.clone(),
            kind: if self.row.kind == "organization" {
                OwnerKind::Organization
            } else {
                OwnerKind::User
            },
        }
    }
}

fn visibility(text: &str) -> OrgVisibility {
    match text {
        "private" => OrgVisibility::Private,
        "limited" => OrgVisibility::Limited,
        _ => OrgVisibility::Public,
    }
}

fn is_admin(actor: &Actor) -> bool {
    match actor {
        Actor::System => true,
        Actor::User(user) => user.is_admin(),
        Actor::Token(token) => token.is_admin(),
        _ => false,
    }
}

/// The owner named `name`, checked for `access`.
///
/// Errors: `Unauthenticated` (anonymous actors where signing in is required, or for writing), `Forbidden`
/// (a deploy key, a token without the scope, a visible owner the actor may not change), `NotFound`.
pub(crate) async fn resolve_owner(
    ctx: &Ctx,
    actor: &Actor,
    name: &str,
    access: Access,
) -> Result<Resolved, Error> {
    match actor {
        Actor::DeployKey(_) => return Err(Error::Forbidden),
        Actor::Token(_) => actor.require_scope(super::scope(access))?,
        Actor::Anonymous => {
            if access == Access::Write || ctx.instance().require_sign_in {
                return Err(Error::Unauthenticated);
            }
        }
        Actor::User(_) | Actor::System => {}
    }
    let row = cove_store::users::get_owner_by_lower_name(ctx.store().reader(), &name.to_lowercase())
        .await?
        .ok_or(Error::NotFound)?;
    let admin = is_admin(actor);
    if row.state != "active" && !admin {
        return Err(Error::NotFound);
    }
    let viewer = actor.user_id();
    let organization = row.kind == "organization";
    let member = match viewer {
        Some(user) if organization => store::org_member(ctx.store().reader(), row.id, user).await?,
        Some(user) => user == row.id,
        None => false,
    };
    if !crate::orgs::policy::sees(actor, visibility(&row.visibility), member) {
        return Err(Error::NotFound);
    }
    if access == Access::Write {
        let allowed = match viewer {
            _ if admin => true,
            Some(user) if organization => store::org_writer(ctx.store().reader(), row.id, user).await?,
            Some(user) => user == row.id,
            None => false,
        };
        if !allowed {
            return Err(Error::Forbidden);
        }
    }
    Ok(Resolved { row })
}
