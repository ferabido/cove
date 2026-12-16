//! Review requests (E11.10): asking users and teams to review a pull request.
//!
//! - **Who may ask**: the author of the pull request and writers of the pull requests unit
//!   (`policy::change`); the pull request must be open (`Conflict not_open`).
//! - **Who may be asked**: an active user who may read the pull requests unit by the level they hold and
//!   is not the pull request's author (`Invalid user` `not_requestable`, `disabled`, `unknown`,
//!   `own_pull_request`); a team of the organization that owns the repository and covers it with at least
//!   read access to the pull requests unit (`Invalid team` `unknown`, `not_requestable`). Teams are named
//!   as the team of the owning organization (without regard to case).
//! - **Re-requesting**: a review request ends when its reviewer submits a review (a member of a requested
//!   team ends the team's request by reviewing). Asking again after changes is a new request, with a new
//!   notification and a new timeline entry; asking someone who has an open request changes nothing.
//! - **Notifications**: each newly asked user (for a team: up to [`TEAM_MEMBERS_NOTIFIED`] of its members,
//!   not the actor) gets `Event::PullReviewRequested`, which notifies them like an assignment.
//! - **Timeline**: `review_requested` and `review_request_removed` with the user or the team.
//! - **List filter**: `ListPullRequests::review_requested_from_me` (also teams of the user).

use cove_store::Timestamp;
use cove_store::ids::{IssueId, TeamId, UserId};
use cove_store::reviews::{self as store, RequestRow};
use cove_store::teams as team_store;
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use super::reviews::{load_pull, read_pull, require_open};
use super::{UNIT, codes as pull_codes};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, IssueChange, PullReviewRequest};
use crate::issues::{IssueRef, IssueUser, kinds, policy};
use crate::repos::access::{self, Db, Wanted};
use crate::uow::UnitOfWork;
use crate::users::{UserRef, UserState};

/// The most users of a team notified by one request.
pub const TEAM_MEMBERS_NOTIFIED: u32 = 100;
/// The most users and teams of one call.
pub const REQUESTS_MAX: usize = 20;

/// A team as named in a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RequestedTeam {
    /// The id.
    pub id: TeamId,
    /// The name.
    pub name: String,
}

/// An open review request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReviewRequestView {
    /// The requested user, for a user request.
    pub user: Option<IssueUser>,
    /// The requested team, for a team request.
    pub team: Option<RequestedTeam>,
    /// When it was made.
    pub requested_at: Timestamp,
}

fn view(row: RequestRow) -> ReviewRequestView {
    ReviewRequestView {
        user: IssueUser::of(row.user_id, row.user_name, row.user_display_name),
        team: row.team_id.map(|id| RequestedTeam {
            id,
            name: row.team_name.unwrap_or_default(),
        }),
        requested_at: row.created_at,
    }
}

/// The open requests of a pull request, oldest first.
pub(crate) fn requests_of(rows: Vec<RequestRow>) -> Vec<ReviewRequestView> {
    rows.into_iter().map(view).collect()
}

/// Input of [`request_reviews`] and [`remove_review_requests`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReviewRequestChange {
    /// The pull request.
    pub pull: IssueRef,
    /// Users, by id or name.
    #[serde(default)]
    pub users: Vec<UserRef>,
    /// Teams of the organization that owns the repository, by name.
    #[serde(default)]
    pub teams: Vec<String>,
}

fn check_counts(input: &ReviewRequestChange) -> Result<(), Error> {
    if input.users.len() > REQUESTS_MAX {
        return Err(Error::invalid("users", codes::TOO_LONG));
    }
    if input.teams.len() > REQUESTS_MAX {
        return Err(Error::invalid("teams", codes::TOO_LONG));
    }
    if input.users.is_empty() && input.teams.is_empty() {
        return Err(Error::invalid("users", codes::REQUIRED));
    }
    Ok(())
}

async fn load_user(uow: &mut UnitOfWork, user: &UserRef) -> Result<user_store::UserRow, Error> {
    let row = match user {
        UserRef::Id(id) => user_store::get(uow.tx(), *id).await?,
        UserRef::Name(name) => user_store::get_by_lower_name(uow.tx(), &name.to_ascii_lowercase()).await?,
    };
    row.ok_or_else(|| Error::invalid("users", codes::UNKNOWN))
}

async fn team_of(uow: &mut UnitOfWork, owner: UserId, name: &str) -> Result<team_store::TeamRow, Error> {
    team_store::get_by_lower_name(uow.tx(), owner, &name.trim().to_lowercase())
        .await?
        .ok_or_else(|| Error::invalid("teams", codes::UNKNOWN))
}

/// Asks users and teams to review. Returns the open requests now.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_open`;
/// `Invalid` on `users` and `teams` (see the module documentation; `required` when both are empty,
/// `too_long` for more than 20). Nothing is stored when any entry is invalid.
pub async fn request_reviews(
    ctx: &Ctx,
    actor: &Actor,
    input: ReviewRequestChange,
) -> Result<Vec<ReviewRequestView>, Error> {
    check_counts(&input)?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    policy::change(actor, &granted, UNIT, row.author_id)?;
    require_open(&row, &pull)?;
    let by = actor.user_id();
    let change = IssueChange::new(row.repository_id, row.id, row.number);

    // Check everything first.
    let mut users = Vec::new();
    for user in &input.users {
        let found = load_user(&mut uow, user).await?;
        if UserState::from_db(&found.state)? == UserState::Disabled {
            return Err(Error::invalid("users", codes::DISABLED));
        }
        if row.author_id == Some(found.id) {
            return Err(Error::invalid("users", pull_codes::OWN_PULL_REQUEST));
        }
        if !access::user_may(
            Db::Tx(uow.tx()),
            granted.row(),
            found.id,
            found.is_admin,
            Wanted::read(UNIT),
        )
        .await?
        {
            return Err(Error::invalid("users", pull_codes::NOT_REQUESTABLE));
        }
        users.push(found);
    }
    let mut teams = Vec::new();
    for name in &input.teams {
        let team = team_of(&mut uow, granted.row().owner_id, name).await?;
        if !store::team_reads_pulls(uow.tx(), team.id, granted.row().owner_id, granted.row().id).await? {
            return Err(Error::invalid("teams", pull_codes::NOT_REQUESTABLE));
        }
        teams.push(team);
    }

    let now = uow.now();
    for found in users {
        if store::add_user_request(uow.tx(), row.id, found.id, by, now).await? {
            entry(
                &mut uow,
                row.id,
                kinds::REVIEW_REQUESTED,
                by,
                Some(found.id),
                None,
                None,
            )
            .await?;
            if by != Some(found.id) {
                uow.publish(Event::PullReviewRequested(PullReviewRequest::new(
                    change.clone(),
                    found.id,
                    None,
                )));
            }
        }
    }
    for team in teams {
        if store::add_team_request(uow.tx(), row.id, team.id, by, now).await? {
            entry(
                &mut uow,
                row.id,
                kinds::REVIEW_REQUESTED,
                by,
                None,
                Some(team.id),
                Some(&team.name),
            )
            .await?;
            let members = team_store::list_members(uow.tx(), team.id, None, TEAM_MEMBERS_NOTIFIED).await?;
            for member in members {
                if by != Some(member.id) && row.author_id != Some(member.id) {
                    uow.publish(Event::PullReviewRequested(PullReviewRequest::new(
                        change.clone(),
                        member.id,
                        Some(team.id),
                    )));
                }
            }
        }
    }
    cove_store::issues::touch(uow.tx(), row.id, 0, now).await?;
    let open = requests_of(store::list_requests(uow.tx(), row.id).await?);
    uow.commit().await?;
    Ok(open)
}

/// Takes review requests back (the same people as [`request_reviews`]). Taking back one that does not
/// exist changes nothing. Returns the open requests now.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`; `Invalid` on
/// `users` and `teams` (`unknown`).
pub async fn remove_review_requests(
    ctx: &Ctx,
    actor: &Actor,
    input: ReviewRequestChange,
) -> Result<Vec<ReviewRequestView>, Error> {
    check_counts(&input)?;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, _pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    policy::change(actor, &granted, UNIT, row.author_id)?;
    let by = actor.user_id();
    let change = IssueChange::new(row.repository_id, row.id, row.number);
    let now = uow.now();
    for user in &input.users {
        let found = load_user(&mut uow, user).await?;
        if store::remove_user_request(uow.tx(), row.id, found.id).await? {
            entry(
                &mut uow,
                row.id,
                kinds::REVIEW_REQUEST_REMOVED,
                by,
                Some(found.id),
                None,
                None,
            )
            .await?;
            uow.publish(Event::PullReviewRequestRemoved(PullReviewRequest::new(
                change.clone(),
                found.id,
                None,
            )));
        }
    }
    for name in &input.teams {
        let team = team_of(&mut uow, granted.row().owner_id, name).await?;
        if store::remove_team_request(uow.tx(), row.id, team.id).await? {
            entry(
                &mut uow,
                row.id,
                kinds::REVIEW_REQUEST_REMOVED,
                by,
                None,
                Some(team.id),
                Some(&team.name),
            )
            .await?;
        }
    }
    cove_store::issues::touch(uow.tx(), row.id, 0, now).await?;
    let open = requests_of(store::list_requests(uow.tx(), row.id).await?);
    uow.commit().await?;
    Ok(open)
}

/// The open review requests of a pull request, oldest first.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_review_requests(
    ctx: &Ctx,
    actor: &Actor,
    pull: IssueRef,
) -> Result<Vec<ReviewRequestView>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _pull) = read_pull(ctx, &mut resolver, &pull).await?;
    Ok(requests_of(
        store::list_requests(ctx.store().reader(), row.id).await?,
    ))
}

async fn entry(
    uow: &mut UnitOfWork,
    issue: IssueId,
    kind: &str,
    by: Option<UserId>,
    user: Option<UserId>,
    team: Option<TeamId>,
    team_name: Option<&str>,
) -> Result<(), Error> {
    let now = uow.now();
    store::insert_entry(
        uow.tx(),
        &store::NewReviewEntry {
            issue_id: issue,
            kind,
            actor_id: by,
            body: "",
            new_value: team_name,
            review_id: None,
            thread_id: None,
            subject_user_id: user,
            team_id: team,
            now,
        },
    )
    .await?;
    Ok(())
}
