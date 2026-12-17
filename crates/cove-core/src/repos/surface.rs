//! People around a repository (E09.16): who can be assigned to its issues, who can be asked to review its
//! pull requests, and who watches it.
//!
//! The candidates are the owner (a user), the collaborators and the members of the teams of the owning
//! organization that cover the repository; each is checked with the level they hold, as when an issue is
//! assigned or a review is asked for ([`crate::issues::assignees`]): an active user who writes the issues
//! unit may be assigned, an active user who reads the pull requests unit may review.

use cove_store::ids::UserId;
use cove_store::repo_surface as store;

use super::access::{self, Db, Wanted};
use super::{OwnerKind, RepoRef, Unit};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::IssueUser;
use crate::page::{Cursor, Page, PageRequest};
use crate::users::UserState;

const ASSIGNABLE_LIST: &str = "assignable_users";
const WATCHERS_LIST: &str = "repository_watchers";
/// The candidates read per round.
const BATCH: u32 = 100;

/// What a user is wanted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Candidacy {
    /// Assigned to issues: writes the issues unit.
    Assignee,
    /// Asked to review: reads the pull requests unit.
    Reviewer,
}

fn person(row: store::PersonRow) -> IssueUser {
    IssueUser {
        id: row.id,
        name: row.name,
        display_name: row.display_name,
    }
}

/// The users who can be assigned to the issues of a repository or asked to review its pull requests, by
/// id, one page at a time. Whoever may read the repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_candidates(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    candidacy: Candidacy,
    page: PageRequest,
) -> Result<Page<IssueUser>, Error> {
    let mut after: Option<UserId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(ASSIGNABLE_LIST))
        .transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let repo_row = granted.row();
    let is_org = OwnerKind::from_db(&repo_row.owner_kind)? == OwnerKind::Organization;
    let wanted = match candidacy {
        Candidacy::Assignee => Wanted::write(Unit::Issues),
        Candidacy::Reviewer => Wanted::read(Unit::PullRequests),
    };
    let limit = page.limit() as usize;
    let mut found: Vec<store::PersonRow> = Vec::new();
    loop {
        let batch = store::access_candidates(
            ctx.store().reader(),
            repo_row.id,
            (!is_org).then_some(repo_row.owner_id),
            is_org.then_some(repo_row.owner_id),
            after,
            BATCH,
        )
        .await?;
        let done = batch.len() < BATCH as usize;
        for candidate in batch {
            after = Some(candidate.id);
            if UserState::from_db(&candidate.state)? == UserState::Disabled {
                continue;
            }
            if access::user_may(
                Db::Reader(ctx.store()),
                repo_row,
                candidate.id,
                candidate.is_admin,
                wanted,
            )
            .await?
            {
                found.push(candidate);
                if found.len() > limit {
                    break;
                }
            }
        }
        if done || found.len() > limit {
            break;
        }
    }
    Ok(Page::from_probe(
        found,
        limit as u32,
        |row| Cursor::encode(ASSIGNABLE_LIST, &row.id),
        person,
    ))
}

/// The users who watch everything of a repository, by id, one page at a time. Whoever may read the
/// repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_repository_subscribers(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<IssueUser>, Error> {
    let after: Option<UserId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(WATCHERS_LIST))
        .transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let limit = page.limit();
    let rows =
        store::repository_subscribers(ctx.store().reader(), granted.row().id, after, limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(WATCHERS_LIST, &row.id),
        person,
    ))
}
