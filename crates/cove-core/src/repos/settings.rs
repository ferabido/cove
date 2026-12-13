//! Repository settings that are more than a field change (E05.6): the visibility, changed only after its
//! consequences were previewed and confirmed, and the archive. Name, description, website and default
//! branch change through [`update_repository`](super::update_repository).
//!
//! # Visibility
//!
//! [`preview_visibility_change`] says what a change would do: who gains or loses read access and how many
//! access tokens stop working, plus a `confirm` value. [`change_visibility`] makes the change only with
//! that value, and only while the repository is as it was previewed (its name, visibility and last
//! change, and the instance's "require sign-in"); otherwise it is refused and the caller previews again.
//! A change to the visibility the repository already has does nothing and needs no confirmation, so a
//! repeated call after a success is not an error.
//!
//! The consequences come from the access check itself: [`access::decide`] is asked before and after for an
//! anonymous visitor, for a signed-in user without a role in the repository, and for every user with
//! tokens restricted to it. Those with a role (the owner, administrators) keep their access whatever the
//! visibility. Later milestones add forks, stars and watches to the preview.
//!
//! # Archive
//!
//! An archived repository is read-only on every path. That is the access check's decision (E05.4: it
//! reads [`RepoRow::archived`] and refuses every writing action with the conflict `repository_archived`);
//! this module keeps the flag. Its administrators keep the settings: they may still rename it, change
//! its description, website, visibility and default branch, take it out of the archive
//! ([`unarchive_repository`]) and delete it. Archiving an archived repository, or taking one out that is
//! not archived, changes nothing.

use std::fmt::Write as _;

use cove_store::repos::{self as store, RepoRow, RepoUpdate};
use cove_store::tokens as token_store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::access::{self, Authorized, Subject};
use super::{RepoAccess, RepoRef, Repository, Visibility, load, load_in, output};
use crate::actor::{Actor, UserActor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, RepositoryArchiveState, RepositoryVisibilityChanged};
use crate::uow::UnitOfWork;
use crate::{RepoId, UserId};

/// The most users with tokens restricted to a repository that a preview looks at.
const TOKEN_HOLDERS_MAX: u32 = 1000;

/// A signed-in user without a role in any repository: no user has the id 0 (ids start at 1).
const NO_ROLE: UserId = UserId::new(0);

/// Who gains or loses read access by a visibility change. Those with a role in the repository (the owner,
/// administrators) are not listed: their access does not depend on the visibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Audience {
    /// Visitors who are not signed in (never listed while the instance requires signing in).
    Anonymous,
    /// Signed-in users without a role in the repository, with their tokens.
    SignedInUsers,
}

/// What a visibility change would do: the result of [`preview_visibility_change`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct VisibilityChange {
    /// The repository.
    pub repository: RepoId,
    /// `<owner>/<name>`, the current name.
    pub full_name: String,
    /// The visibility now.
    pub from: Visibility,
    /// The visibility asked for. Equal to `from`: nothing would change.
    pub to: Visibility,
    /// Who could read the repository afterwards and cannot now.
    pub gains_read: Vec<Audience>,
    /// Who can read the repository now and could not afterwards.
    pub loses_read: Vec<Audience>,
    /// Access tokens restricted to this repository whose users would lose read access, so the tokens
    /// would stop working for it (expired tokens and those of disabled users not counted; at most 1,000
    /// users are looked at).
    pub tokens_losing_access: u64,
    /// The value [`change_visibility`] wants as `confirm`. It fits only while the repository and the
    /// instance's "require sign-in" stay as previewed. Empty when nothing would change.
    pub confirm: String,
}

/// Input of [`change_visibility`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ChangeVisibility {
    /// The repository to change.
    pub repo: RepoRef,
    /// The new visibility.
    pub visibility: Visibility,
    /// The `confirm` of a [`preview_visibility_change`] of this change.
    #[serde(default)]
    pub confirm: String,
}

/// Says what changing the visibility of `repo` to `visibility` would do, and gives the value that
/// confirms it ([`VisibilityChange::confirm`]). Changes nothing. Needs admin access (the owner,
/// administrators, `System`).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn preview_visibility_change(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    visibility: Visibility,
) -> Result<VisibilityChange, Error> {
    let require_sign_in = ctx.instance().require_sign_in;
    let row = load(ctx, &repo).await?;
    let granted = access::authorize(actor, require_sign_in, row, RepoAccess::Admin)?;
    let row = granted.row();
    let from = Visibility::of(row.is_private);
    let mut change = VisibilityChange {
        repository: row.id,
        full_name: format!("{}/{}", row.owner_name, row.name),
        from,
        to: visibility,
        gains_read: Vec::new(),
        loses_read: Vec::new(),
        tokens_losing_access: 0,
        confirm: String::new(),
    };
    if from == visibility {
        return Ok(change);
    }

    let (before, after) = (subject(row, from), subject(row, visibility));
    let reads = |actor: &Actor, repo: Subject| {
        access::decide(actor, require_sign_in, Some(repo), RepoAccess::Read).is_ok()
    };
    let audiences = [
        (Audience::Anonymous, Actor::Anonymous),
        (
            Audience::SignedInUsers,
            Actor::User(UserActor::new(NO_ROLE, false)),
        ),
    ];
    for (audience, someone) in &audiences {
        match (reads(someone, before), reads(someone, after)) {
            (false, true) => change.gains_read.push(*audience),
            (true, false) => change.loses_read.push(*audience),
            _ => {}
        }
    }
    if !change.loses_read.is_empty() {
        let holders =
            token_store::restricted_to(ctx.store().reader(), row.id, ctx.now(), TOKEN_HOLDERS_MAX).await?;
        for holder in holders {
            let user = Actor::User(UserActor::new(holder.user_id, holder.is_admin));
            if reads(&user, before) && !reads(&user, after) {
                change.tokens_losing_access += u64::try_from(holder.tokens).unwrap_or(0);
            }
        }
    }
    change.confirm = confirmation(row, visibility, require_sign_in);
    Ok(change)
}

/// Changes the visibility of a repository, confirmed by the `confirm` of a preview of the same change
/// ([`preview_visibility_change`]). Needs admin access (the owner, administrators, `System`); allowed on
/// an archived repository too. A repository that has the visibility already is returned unchanged,
/// whatever `confirm` says.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `confirm`: `required` (empty),
/// `incorrect` (not the value of a preview of this change, or the repository or the instance's "require
/// sign-in" changed since: preview again). Publishes [`Event::RepositoryVisibilityChanged`].
pub async fn change_visibility(
    ctx: &Ctx,
    actor: &Actor,
    input: ChangeVisibility,
) -> Result<Repository, Error> {
    let require_sign_in = ctx.instance().require_sign_in;
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &input.repo).await?;
    let granted = access::authorize(actor, require_sign_in, row, RepoAccess::Admin)?;
    let from = Visibility::of(granted.row().is_private);
    let to = input.visibility;
    if from == to {
        return output(ctx, &granted);
    }
    if input.confirm.is_empty() {
        return Err(Error::invalid("confirm", codes::REQUIRED));
    }
    if input.confirm != confirmation(granted.row(), to, require_sign_in) {
        return Err(Error::invalid("confirm", codes::INCORRECT));
    }

    let mut row = granted.into_row();
    row.is_private = to.is_private();
    row.updated_at = uow.now();
    store::update(
        uow.tx(),
        row.id,
        &RepoUpdate {
            name: &row.name,
            lower_name: &row.lower_name,
            description: &row.description,
            website: &row.website,
            is_private: row.is_private,
            default_branch: &row.default_branch,
            now: row.updated_at,
        },
    )
    .await?;
    uow.publish(Event::RepositoryVisibilityChanged(
        RepositoryVisibilityChanged::new(row.id, row.owner_id, &row.name, from, to),
    ));
    uow.commit().await?;
    let granted = access::authorize(actor, require_sign_in, Some(row), RepoAccess::Read)?;
    output(ctx, &granted)
}

/// Archives a repository: from now on it is read-only on every path (see "Archive" in the module
/// documentation). Needs admin access (the owner, administrators, `System`). An archived repository is
/// returned unchanged.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`. Publishes [`Event::RepositoryArchived`].
pub async fn archive_repository(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Repository, Error> {
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &repo).await?;
    let granted = access::authorize(actor, ctx.instance().require_sign_in, row, RepoAccess::Admin)?;
    set_archived(ctx, actor, uow, granted, true).await
}

/// Takes a repository out of the archive: it can be written to again. Needs admin access (the owner,
/// administrators, `System`). A repository that is not archived is returned unchanged.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`. Publishes [`Event::RepositoryUnarchived`].
pub async fn unarchive_repository(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Repository, Error> {
    let mut uow = ctx.write(actor).await?;
    let row = load_in(&mut uow, &repo).await?;
    let granted = access::authorize(actor, ctx.instance().require_sign_in, row, RepoAccess::Admin)?;
    set_archived(ctx, actor, uow, granted, false).await
}

/// Puts a repository the actor administers into the archive or takes it out, in `uow`.
async fn set_archived(
    ctx: &Ctx,
    actor: &Actor,
    mut uow: UnitOfWork,
    granted: Authorized,
    archived: bool,
) -> Result<Repository, Error> {
    if granted.row().archived == archived {
        return output(ctx, &granted);
    }
    let mut row = granted.into_row();
    let now = uow.now();
    row.archived = archived;
    row.archived_at = archived.then_some(now);
    row.updated_at = now;
    store::set_archived(uow.tx(), row.id, row.archived_at, now).await?;
    let state = RepositoryArchiveState::new(row.id, row.owner_id, &row.name);
    uow.publish(if archived {
        Event::RepositoryArchived(state)
    } else {
        Event::RepositoryUnarchived(state)
    });
    uow.commit().await?;
    let granted = access::authorize(actor, ctx.instance().require_sign_in, Some(row), RepoAccess::Read)?;
    output(ctx, &granted)
}

/// The facts the access check sees of `row` with the visibility `visibility`.
fn subject(row: &RepoRow, visibility: Visibility) -> Subject {
    Subject {
        id: row.id,
        owner: row.owner_id,
        private: visibility.is_private(),
    }
}

/// The confirmation of changing `row` to `to`: 16 hex digits of a SHA-256 over what the preview depended
/// on. Any change of the repository (its name, visibility, last change) or of "require sign-in" gives
/// another value.
fn confirmation(row: &RepoRow, to: Visibility, require_sign_in: bool) -> String {
    let state = serde_json::json!([
        "visibility",
        row.id,
        row.owner_id,
        row.lower_name,
        Visibility::of(row.is_private),
        to,
        row.updated_at.as_unix_millis(),
        require_sign_in,
    ]);
    let digest = Sha256::digest(state.to_string().as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
