//! The teams of a repository (E09.16): the teams of the owning organization that cover it.
//!
//! Adding and removing a team uses [`add_team_repository`](super::add_team_repository) and
//! [`remove_team_repository`](super::remove_team_repository) (owners of the organization).

use cove_store::repo_surface as surface;

use super::{
    TEAMS_LIST, Team, TeamRow, load_seen_org_reader, is_in_team, output, policy, store,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::orgs::OrgRef;
use crate::orgs::policy as org_policy;
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{OwnerKind, RepoRef};

/// The organization that owns a readable repository; `Conflict` `not_organization` for a repository of a
/// user.
async fn owner_of(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
) -> Result<(cove_store::ids::RepoId, cove_store::orgs::OrgRow), Error> {
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    if OwnerKind::from_db(&granted.row().owner_kind)? != OwnerKind::Organization {
        return Err(Error::conflict("not_organization"));
    }
    let org = load_seen_org_reader(ctx, actor, &OrgRef::Id(granted.row().owner_id)).await?;
    if !policy::sees_teams(actor, org.viewer_member) {
        return Err(Error::Forbidden);
    }
    Ok((granted.row().id, org))
}

/// The teams that cover a repository of an organization, by name, one page at a time. Whoever may read
/// the repository and sees the teams of its organization (members).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `not_organization`; `Invalid` on
/// `cursor`.
pub async fn list_repository_teams(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<Team>, Error> {
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TEAMS_LIST))
        .transpose()?;
    let (repo_id, org) = owner_of(ctx, actor, &repo).await?;
    let limit = page.limit();
    let ids =
        surface::repository_team_ids(ctx.store().reader(), repo_id, org.id, after.as_deref(), limit + 1)
            .await?;
    let mut rows: Vec<(String, TeamRow)> = Vec::new();
    for (id, lower) in ids {
        if let Some(row) = store::get(ctx.store().reader(), id).await? {
            rows.push((lower, row));
        }
    }
    let probe = rows.len() > limit as usize;
    let mut teams = Vec::new();
    let mut last = None;
    for (lower, row) in rows.into_iter().take(limit as usize) {
        last = Some(lower);
        let member = is_in_team(ctx, actor, row.id).await?;
        teams.push(output(&org, row, member)?);
    }
    Ok(Page {
        items: teams,
        next_cursor: if probe {
            last.map(|lower| Cursor::encode(TEAMS_LIST, &lower))
        } else {
            None
        },
    })
}

/// The team `name` of the repository's organization when it covers the repository.
///
/// Errors: as [`list_repository_teams`]; `NotFound` for a team that does not cover it.
pub async fn get_repository_team(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    name: &str,
) -> Result<Team, Error> {
    let (repo_id, org) = owner_of(ctx, actor, &repo).await?;
    let row = store::get_by_lower_name(ctx.store().reader(), org.id, &name.trim().to_lowercase())
        .await?
        .ok_or(Error::NotFound)?;
    let covers = row.includes_all_repositories
        || surface::repository_team_ids(ctx.store().reader(), repo_id, org.id, None, 1000)
            .await?
            .iter()
            .any(|(id, _)| *id == row.id);
    if !covers {
        return Err(Error::NotFound);
    }
    let member = is_in_team(ctx, actor, row.id).await?;
    output(&org, row, member)
}
