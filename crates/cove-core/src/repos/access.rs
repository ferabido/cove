//! Access to repositories, v1 (E05.3): the only place that decides who may read, write or administer a
//! repository, and who may create repositories or empty the trash. Every function of the repository
//! service calls it (a test scans them, see `tests/repos_access.rs`), and the git transport (M03) will too.
//!
//! The decision is [`decide`]. Its levels, each including the ones before:
//!
//! | Actor | Public repository | Private repository |
//! |---|---|---|
//! | `System` | admin | admin |
//! | the owner | admin | admin |
//! | an administrator | admin | admin |
//! | another user | read | none |
//! | anonymous | read, none if the instance requires signing in | none |
//! | a token | as its user, limited by the token (below) | as its user, limited by the token |
//!
//! A token's part ([`Actor::require_scope`], [`Actor::may_access_repository`]): a repository outside its
//! restriction gets nothing; `write:repository` (not read-only) keeps its user's level, `read:repository`
//! (or a read-only token) at most read, without either nothing.
//!
//! Refusals, so a private repository's existence is never revealed:
//!
//! | Case | Error |
//! |---|---|
//! | anonymous, the instance requires signing in (whether the repository exists or not) | `Unauthenticated` |
//! | the repository does not exist | `NotFound` |
//! | the actor may not read the private repository | `NotFound` (never `Forbidden`) |
//! | anonymous, may read but wants more | `Unauthenticated` |
//! | anyone else who may see the repository but wants more | `Forbidden` |
//!
//! Writing (pushing, M03) needs write; changing settings, renaming and deleting need admin. Lists show
//! exactly the repositories [`decide`] lets the actor read; [`listing`] turns the same rules into the
//! SQL filter of the list (a test compares the two for every case).
//!
//! | Other action | Allowed to |
//! |---|---|
//! | Create a repository owned by oneself | every user; a token needs `write:repository`, not read-only and not restricted to repositories |
//! | Create a repository owned by another user | administrators and `System` (tokens as above) |
//! | Empty the trash | administrators and `System`; an administrator's token needs `write:admin` |

use std::sync::Arc;

use cove_store::ids::{RepoId, UserId};
use cove_store::repos::{RepoRow, Visible};
use serde::{Deserialize, Serialize};

use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::error::Error;

/// What an actor may do with a repository, in increasing order: each level includes the ones before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoAccess {
    /// See it, clone and fetch.
    Read,
    /// Push (M03).
    Write,
    /// Change its settings, rename it, delete it.
    Admin,
}

/// The facts of a repository the decision depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Subject {
    pub(crate) id: RepoId,
    pub(crate) owner: UserId,
    pub(crate) private: bool,
}

impl Subject {
    fn of(row: &RepoRow) -> Self {
        Self {
            id: row.id,
            owner: row.owner_id,
            private: row.is_private,
        }
    }
}

const READ_REPOSITORY: Scope = Scope::Category(Access::Read, ScopeCategory::Repository);
const WRITE_REPOSITORY: Scope = Scope::Category(Access::Write, ScopeCategory::Repository);

/// The one decision: may `actor` have `wanted` access to `repo` (`None`: no such repository) on an
/// instance that requires signing in or not. Returns the actor's whole level, or the refusal of the
/// table in the module documentation.
pub(crate) fn decide(
    actor: &Actor,
    require_sign_in: bool,
    repo: Option<Subject>,
    wanted: RepoAccess,
) -> Result<RepoAccess, Error> {
    // An anonymous actor on an instance that requires signing in learns nothing, not even whether the
    // repository exists.
    if require_sign_in && matches!(actor, Actor::Anonymous) {
        return Err(Error::Unauthenticated);
    }
    let Some(repo) = repo else {
        return Err(Error::NotFound);
    };
    let level = level(actor, repo);
    if let Some(level) = level
        && level >= wanted
    {
        return Ok(level);
    }
    if level.is_none() && repo.private {
        Err(Error::NotFound)
    } else if matches!(actor, Actor::Anonymous) {
        Err(Error::Unauthenticated)
    } else {
        Err(Error::Forbidden)
    }
}

/// The actor's level on `repo`, with a token's limits; `None` when it may not even read.
fn level(actor: &Actor, repo: Subject) -> Option<RepoAccess> {
    let (user, is_admin) = match actor {
        Actor::System => return Some(RepoAccess::Admin),
        Actor::Anonymous => return (!repo.private).then_some(RepoAccess::Read),
        Actor::User(user) => (user.id(), user.is_admin()),
        Actor::Token(token) => (token.user(), token.is_admin()),
    };
    let own = if is_admin || user == repo.owner {
        Some(RepoAccess::Admin)
    } else if !repo.private {
        Some(RepoAccess::Read)
    } else {
        None
    };
    if !matches!(actor, Actor::Token(_)) {
        return own;
    }
    // The token's part.
    if !actor.may_access_repository(repo.id) {
        None
    } else if actor.require_scope(WRITE_REPOSITORY).is_ok() {
        own
    } else if actor.require_scope(READ_REPOSITORY).is_ok() {
        own.map(|own| own.min(RepoAccess::Read))
    } else {
        None
    }
}

/// A repository the actor was granted access to. Only [`authorize`] makes one, so a function holding it
/// has passed the check; the output of the service ([`Repository`](super::Repository)) is built from it.
#[derive(Debug)]
pub(crate) struct Authorized {
    row: RepoRow,
    level: RepoAccess,
}

impl Authorized {
    /// The repository.
    pub(crate) fn row(&self) -> &RepoRow {
        &self.row
    }

    /// The actor's whole level (at least what was asked for).
    pub(crate) fn level(&self) -> RepoAccess {
        self.level
    }

    /// The repository, taken out to be changed.
    pub(crate) fn into_row(self) -> RepoRow {
        self.row
    }
}

/// [`decide`] for a loaded repository row (`None`: not found).
pub(crate) fn authorize(
    actor: &Actor,
    require_sign_in: bool,
    row: Option<RepoRow>,
    wanted: RepoAccess,
) -> Result<Authorized, Error> {
    let subject = row.as_ref().map(Subject::of);
    let level = decide(actor, require_sign_in, subject, wanted)?;
    let row = row.ok_or(Error::NotFound)?;
    Ok(Authorized { row, level })
}

/// The repositories a list may show to an actor: exactly those [`decide`] lets it read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) visible: Visible,
    pub(crate) only: Option<Arc<[RepoId]>>,
}

/// The list filter of `actor`.
///
/// Errors: `Unauthenticated` for anonymous actors when the instance requires signing in, `Forbidden` for
/// a token without `read:repository` (it can read no repository at all).
pub(crate) fn listing(actor: &Actor, require_sign_in: bool) -> Result<Listing, Error> {
    let everything = |visible| Listing { visible, only: None };
    match actor {
        Actor::System => Ok(everything(Visible::All)),
        Actor::Anonymous if require_sign_in => Err(Error::Unauthenticated),
        Actor::Anonymous => Ok(everything(Visible::Public)),
        Actor::User(user) if user.is_admin() => Ok(everything(Visible::All)),
        Actor::User(user) => Ok(everything(Visible::PublicOrOwnedBy(user.id()))),
        Actor::Token(token) => {
            actor.require_scope(READ_REPOSITORY)?;
            let visible = if token.is_admin() {
                Visible::All
            } else {
                Visible::PublicOrOwnedBy(token.user())
            };
            Ok(Listing {
                visible,
                only: token.repositories().map(Arc::from),
            })
        }
    }
}

/// Create a repository owned by `owner`; with `None` (the owner is not known yet) only the actor's own
/// part is checked, so anonymous actors and tokens that may not create are refused before the input is
/// looked at.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`.
pub(crate) fn create(actor: &Actor, owner: Option<UserId>) -> Result<(), Error> {
    let (user, is_admin) = match actor {
        Actor::System => return Ok(()),
        Actor::Anonymous => return Err(Error::Unauthenticated),
        Actor::User(user) => (user.id(), user.is_admin()),
        Actor::Token(token) => {
            actor.require_scope(WRITE_REPOSITORY)?;
            if token.repositories().is_some() {
                // A token restricted to repositories cannot widen its own reach.
                return Err(Error::Forbidden);
            }
            (token.user(), token.is_admin())
        }
    };
    match owner {
        Some(owner) if owner != user && !is_admin => Err(Error::Forbidden),
        _ => Ok(()),
    }
}

/// Empty the trash of deleted repositories.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`.
pub(crate) fn purge_trash(actor: &Actor) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::User(user) if user.is_admin() => Ok(()),
        Actor::Token(token) if token.is_admin() => {
            actor.require_scope(Scope::Category(Access::Write, ScopeCategory::Admin))
        }
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}
