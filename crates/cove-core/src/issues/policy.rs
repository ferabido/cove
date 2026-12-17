//! Who may do what with issues (E10.1). The repository part (seeing the repository, its unit switched on,
//! the level, a token's restriction and scope) is the access check of `repos/access.rs`: every function of
//! `issues/mod.rs` first gets an [`Authorized`] for reading the unit of the issue (issues; pull requests
//! from M13 on) and then asks this module. The rules follow Gitea (MIT), routers/web/repo/issue.go and
//! routers/api/v1/repo/issue*.go (`NewIssue`, `UpdateIssueTitle`, `UpdateIssueContent`,
//! `UpdateIssueStatus`, `NewComment`, `UpdateCommentContent`, `DeleteComment`), see
//! THIRD-PARTY-NOTICES.md.
//!
//! | Action | Who may |
//! |---|---|
//! | Read issues, comments, the timeline and the history of edits | whoever may read the unit |
//! | Open an issue, comment | every signed-in user who may read the unit (Gitea's rule: a reader may take part) |
//! | Edit the title or body of an issue, close or reopen it | its author (while they may read the unit), and whoever may write the unit |
//! | Edit or delete a comment | its author (while they may read the unit), and whoever may write the unit |
//! | Delete a version from the history of edits | the author of the content (while they may read the unit), and admins of the repository |
//! | Manage labels and milestones, set labels, milestone and assignees of an issue | whoever may write the unit (Gitea: writers; the author of an issue has no part in this) |
//! | Switch the issues unit on or off | admins of the repository (the settings) |
//!
//! - **Tokens** need `write:issue` and must not be read-only for everything but reading
//!   (`read:issue` reads). With `read:issue` only, even a writer of the repository only reads.
//! - **`System`** has the admin level: it closes, reopens and edits everything, but it is nobody, so it
//!   cannot author issues or comments (`Forbidden`); its changes are recorded without a user.
//! - **Content by an account that is gone** (no author) is edited by writers only.
//! - **Archived repositories** refuse every change with the conflict
//!   [`codes::REPOSITORY_ARCHIVED`], after the permission was decided (as in `repos/access.rs`).
//! - **A unit switched off** does not exist: `NotFound` for everyone (`repos/access.rs`).
//! - Refusals: `NotFound` (the repository, the unit or the issue may not be seen), `Unauthenticated`
//!   (anonymous visitors who may read), `Forbidden` (signed in, may read, may not do this).

use crate::UserId;
use crate::actor::{Access, Actor, Scope};
use crate::error::{Error, codes};
use crate::repos::Unit;
use crate::repos::access::{Authorized, RepoAccess};

/// The token's part of every change: `write:<category of unit>`, not read-only. Anonymous actors are
/// `Unauthenticated`.
fn may_change(actor: &Actor, unit: Unit) -> Result<(), Error> {
    actor.require_scope(Scope::Category(Access::Write, unit.scope_category()))
}

/// The refusal of a change on an archived repository, once the change was allowed.
fn not_archived(granted: &Authorized) -> Result<(), Error> {
    if granted.row().archived {
        Err(Error::conflict(codes::REPOSITORY_ARCHIVED))
    } else {
        Ok(())
    }
}

/// Whether the actor's level writes `unit` (the token's scope is already part of the level).
fn writes(granted: &Authorized, unit: Unit) -> bool {
    granted.level().allows(unit) == Some(Access::Write)
}

/// Open an issue or comment in `unit` of a repository the actor may read (`granted`): returns the author.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (`System`, a token without `write:issue` or
/// read-only), `Conflict` [`codes::REPOSITORY_ARCHIVED`].
pub(crate) fn participate(actor: &Actor, granted: &Authorized, unit: Unit) -> Result<UserId, Error> {
    may_change(actor, unit)?;
    let author = actor.user_id().ok_or(Error::Forbidden)?;
    not_archived(granted)?;
    Ok(author)
}

/// Change content authored by `author` (`None`: an account that is gone) in `unit`, or the state of an
/// issue opened by `author`: its author or a writer of the unit.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`, `Conflict` [`codes::REPOSITORY_ARCHIVED`].
pub(crate) fn change(
    actor: &Actor,
    granted: &Authorized,
    unit: Unit,
    author: Option<UserId>,
) -> Result<(), Error> {
    may_change(actor, unit)?;
    let own = author.is_some() && actor.user_id() == author;
    if !own && !writes(granted, unit) {
        return Err(Error::Forbidden);
    }
    not_archived(granted)
}

/// Manage what organizes the issues of `unit` (labels, milestones) and set it on an issue (labels,
/// milestone, assignees): whoever writes the unit. The author of an issue gets no part in this.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`, `Conflict` [`codes::REPOSITORY_ARCHIVED`].
pub(crate) fn organize(actor: &Actor, granted: &Authorized, unit: Unit) -> Result<(), Error> {
    may_change(actor, unit)?;
    if !writes(granted, unit) {
        return Err(Error::Forbidden);
    }
    not_archived(granted)
}

/// Delete a version from the history of content authored by `author` (`None`: an account that is gone) in
/// `unit` (E10.20): the author of the content, or an admin of the repository (Gitea:
/// `canSoftDeleteContentHistory`, routers/web/repo/issue_content_history.go).
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`, `Conflict` [`codes::REPOSITORY_ARCHIVED`].
pub(crate) fn delete_version(
    actor: &Actor,
    granted: &Authorized,
    unit: Unit,
    author: Option<UserId>,
) -> Result<(), Error> {
    may_change(actor, unit)?;
    let own = author.is_some() && actor.user_id() == author;
    if !own && granted.level() != RepoAccess::Admin {
        return Err(Error::Forbidden);
    }
    not_archived(granted)
}
/// Take part in the conversation of an issue (comment on it, react to it or to a comment): everyone who
/// may open an issue ([`participate`]); while the conversation is `locked` only collaborators, the
/// writers of the unit (Gitea's rule, routers/web/repo/issue.go `NewComment`, `ChangeIssueReaction`).
/// Returns the user.
///
/// Errors: as for [`participate`]; `Conflict` [`codes::CONVERSATION_LOCKED`] for everyone else while the
/// conversation is locked.
pub(crate) fn take_part(
    actor: &Actor,
    granted: &Authorized,
    unit: Unit,
    locked: bool,
) -> Result<UserId, Error> {
    let user = participate(actor, granted, unit)?;
    if locked && !writes(granted, unit) {
        return Err(Error::conflict(codes::CONVERSATION_LOCKED));
    }
    Ok(user)
}

/// Delete an issue or pull request with everything that hangs on it (Gitea: `DeleteIssue`): admins of the
/// repository.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden`, `Conflict` [`codes::REPOSITORY_ARCHIVED`].
pub(crate) fn delete_issue(actor: &Actor, granted: &Authorized, unit: Unit) -> Result<(), Error> {
    may_change(actor, unit)?;
    if granted.level() != RepoAccess::Admin {
        return Err(Error::Forbidden);
    }
    not_archived(granted)
}
