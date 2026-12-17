//! The activity stream (E17.5): what people did, recorded from the events of the commands, for the feeds
//! of users, organizations and repositories, the dashboard, the contribution heatmap (`heatmap`) and the
//! activity of a repository over a period. Developer documentation: `docs/dev/activity.md`.
//!
//! # Recording
//!
//! `record` runs inside the transaction of the command that caused the event (`UnitOfWork::commit`, from
//! the outbox next to the event feed), so the stream holds exactly what committed. It is not the event feed
//! (`crate::feed`): that is a short-lived log for pollers (30 days, every event); this keeps one row per
//! *action of a person* for [`RETENTION`], long enough for a year of heatmap. Recorded: repositories
//! created and forked, pushes (one action per reference), branches and tags created or deleted, issues and
//! pull requests opened, closed, reopened, commented, pull requests merged and reviewed, releases
//! published and repositories starred. Only actions of a user (or a token of a user) are recorded.
//!
//! # Who sees what
//!
//! Every read applies the repository visibility of the actor in SQL (the same filter as the repository
//! lists), so an action in a private repository is as invisible as the repository, and an action in a
//! repository whose issues, pull requests or releases unit is off is hidden too. A user can keep their
//! activity private ([`set_activity_private`]): then only they and administrators see it, wherever it
//! happened. A token needs `read:repository` (`write:user` to change the setting).

use std::time::Duration;

use cove_store::activity::{self as store, ActivityRow, NewActivity, Read, Scope};
use cove_store::ids::{IssueId, RepoId, UserId};
use cove_store::{Timestamp, WriteTx};
use serde::Serialize;

use crate::actor::{Actor, ActorRef};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::Event;
use crate::orgs::{self, OrgRef};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};
use crate::users::UserRef;

mod heatmap;
mod profile;
mod summary;

pub use heatmap::{HeatmapDay, contribution_heatmap};
pub use profile::{PROFILE_REPOSITORY, ProfileReadme, get_profile_readme};
pub use summary::{ActivitySummary, Period, repository_activity_summary};

/// How long actions are kept: a year of heatmap and some margin. The maintenance task deletes older ones.
pub const RETENTION: Duration = Duration::from_secs(400 * 24 * 3600);

const LIST: &str = "activity";

/// What a person did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActivityKind {
    /// Created a repository.
    RepositoryCreated,
    /// Forked a repository.
    RepositoryForked,
    /// Pushed to a branch.
    Push,
    /// Created a branch.
    BranchCreated,
    /// Deleted a branch.
    BranchDeleted,
    /// Created or moved a tag.
    TagCreated,
    /// Deleted a tag.
    TagDeleted,
    /// Opened an issue.
    IssueOpened,
    /// Closed an issue.
    IssueClosed,
    /// Reopened an issue.
    IssueReopened,
    /// Commented on an issue.
    IssueCommented,
    /// Opened a pull request.
    PullOpened,
    /// Closed a pull request without merging.
    PullClosed,
    /// Reopened a pull request.
    PullReopened,
    /// Merged a pull request.
    PullMerged,
    /// Commented on a pull request.
    PullCommented,
    /// Reviewed a pull request.
    PullReviewed,
    /// Published a release.
    ReleasePublished,
    /// Starred a repository.
    RepositoryStarred,
}

impl ActivityKind {
    /// Every kind.
    pub const ALL: [ActivityKind; 19] = [
        Self::RepositoryCreated,
        Self::RepositoryForked,
        Self::Push,
        Self::BranchCreated,
        Self::BranchDeleted,
        Self::TagCreated,
        Self::TagDeleted,
        Self::IssueOpened,
        Self::IssueClosed,
        Self::IssueReopened,
        Self::IssueCommented,
        Self::PullOpened,
        Self::PullClosed,
        Self::PullReopened,
        Self::PullMerged,
        Self::PullCommented,
        Self::PullReviewed,
        Self::ReleasePublished,
        Self::RepositoryStarred,
    ];

    /// The stable name (what the table stores).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RepositoryCreated => "repository_created",
            Self::RepositoryForked => "repository_forked",
            Self::Push => "push",
            Self::BranchCreated => "branch_created",
            Self::BranchDeleted => "branch_deleted",
            Self::TagCreated => "tag_created",
            Self::TagDeleted => "tag_deleted",
            Self::IssueOpened => "issue_opened",
            Self::IssueClosed => "issue_closed",
            Self::IssueReopened => "issue_reopened",
            Self::IssueCommented => "issue_commented",
            Self::PullOpened => "pull_opened",
            Self::PullClosed => "pull_closed",
            Self::PullReopened => "pull_reopened",
            Self::PullMerged => "pull_merged",
            Self::PullCommented => "pull_commented",
            Self::PullReviewed => "pull_reviewed",
            Self::ReleasePublished => "release_published",
            Self::RepositoryStarred => "repository_starred",
        }
    }

    /// The kind of a name.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// An action to record: its kind (the pull request form is used when the thread is one) and where.
struct Draft {
    repository: RepoId,
    kind: ActivityKind,
    pull_kind: ActivityKind,
    thread: Option<(IssueId, i64)>,
    ref_name: String,
}

impl Draft {
    fn plain(repository: RepoId, kind: ActivityKind) -> Draft {
        Draft {
            repository,
            kind,
            pull_kind: kind,
            thread: None,
            ref_name: String::new(),
        }
    }

    fn thread(change: &crate::events::IssueChange, issue: ActivityKind, pull: ActivityKind) -> Draft {
        Draft {
            repository: change.repository,
            kind: issue,
            pull_kind: pull,
            thread: Some((change.issue, change.number)),
            ref_name: String::new(),
        }
    }
}

fn drafts(event: &Event) -> Vec<Draft> {
    use ActivityKind as K;
    match event {
        Event::RepositoryCreated(e) => vec![Draft::plain(e.repository, K::RepositoryCreated)],
        Event::RepositoryForked(e) => vec![Draft::plain(e.repository, K::RepositoryForked)],
        Event::RepositoryStarred(e) => vec![Draft::plain(e.repository, K::RepositoryStarred)],
        Event::ReleasePublished(e) => vec![Draft::plain(e.repository, K::ReleasePublished)],
        Event::RepositoryPushed(e) => e
            .refs
            .iter()
            .filter_map(|r| {
                let kind = if let Some(branch) = r.name.strip_prefix("refs/heads/") {
                    let _ = branch;
                    match (&r.old, &r.new) {
                        (None, Some(_)) => K::BranchCreated,
                        (Some(_), None) => K::BranchDeleted,
                        (Some(_), Some(_)) => K::Push,
                        (None, None) => return None,
                    }
                } else if r.name.starts_with("refs/tags/") {
                    match (&r.old, &r.new) {
                        (_, Some(_)) => K::TagCreated,
                        (Some(_), None) => K::TagDeleted,
                        (None, None) => return None,
                    }
                } else {
                    return None;
                };
                let mut draft = Draft::plain(e.repository, kind);
                draft.ref_name = r.name.clone();
                Some(draft)
            })
            .collect(),
        Event::IssueOpened(e) => vec![Draft::thread(e, K::IssueOpened, K::PullOpened)],
        Event::IssueClosed(e) => vec![Draft::thread(&e.issue, K::IssueClosed, K::PullClosed)],
        Event::IssueReopened(e) => vec![Draft::thread(e, K::IssueReopened, K::PullReopened)],
        Event::IssueCommentCreated(e) => {
            vec![Draft::thread(&e.issue, K::IssueCommented, K::PullCommented)]
        }
        Event::PullRequestMerged(e) => vec![Draft::thread(&e.issue, K::PullMerged, K::PullMerged)],
        Event::PullReviewSubmitted(e) => {
            vec![Draft::thread(&e.issue, K::PullReviewed, K::PullReviewed)]
        }
        _ => Vec::new(),
    }
}

/// Writes the actions an event stands for, in the transaction of the command (called by the outbox for
/// every event). Events of actors that are no user record nothing.
pub(crate) async fn record(
    tx: &mut WriteTx,
    actor: ActorRef,
    now: Timestamp,
    event: &Event,
) -> Result<(), cove_store::StoreError> {
    let user = match actor {
        ActorRef::User { user } | ActorRef::Token { user, .. } => user,
        _ => return Ok(()),
    };
    for draft in drafts(event) {
        store::insert(
            tx,
            &NewActivity {
                repository: draft.repository,
                actor: user,
                kind: draft.kind.as_str(),
                pull_kind: draft.pull_kind.as_str(),
                thread: draft.thread,
                ref_name: &draft.ref_name,
                now,
            },
        )
        .await?;
    }
    Ok(())
}

/// The repository of an action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ActivityRepository {
    /// The id.
    pub id: RepoId,
    /// The owner's name.
    pub owner: String,
    /// The repository's name (at the time of reading).
    pub name: String,
}

/// Who did it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ActivityUser {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
}

/// The issue or pull request an action is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ActivityThread {
    /// Its number.
    pub number: i64,
    /// Its title now (user content); empty when it is gone.
    pub title: String,
}

/// One action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Activity {
    /// The position in the stream (grows with time).
    pub id: i64,
    /// What happened.
    pub kind: ActivityKind,
    /// The repository.
    pub repository: ActivityRepository,
    /// Who did it.
    pub actor: ActivityUser,
    /// The issue or pull request, for the kinds about one.
    pub thread: Option<ActivityThread>,
    /// The reference of a push, a branch or a tag.
    pub ref_name: Option<String>,
    /// When.
    pub at: Timestamp,
}

impl Activity {
    fn from_row(row: ActivityRow) -> Option<Activity> {
        let kind = match ActivityKind::parse(&row.kind) {
            Some(kind) => kind,
            None => {
                tracing::error!(kind = row.kind, "the activity stream holds an unknown kind");
                return None;
            }
        };
        Some(Activity {
            id: row.id,
            kind,
            repository: ActivityRepository {
                id: row.repository_id,
                owner: row.owner_name,
                name: row.repository_name,
            },
            actor: ActivityUser {
                id: row.actor_user_id,
                name: row.actor_name,
                display_name: row.actor_display_name,
            },
            thread: row.thread_number.map(|number| ActivityThread {
                number,
                title: row.thread_title.unwrap_or_default(),
            }),
            ref_name: Some(row.ref_name).filter(|name| !name.is_empty()),
            at: row.created_at,
        })
    }
}

/// Filters of the feeds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityFilter {
    /// Only these kinds; empty: all.
    pub kinds: Vec<ActivityKind>,
    /// Only actions on or after this time.
    pub since: Option<Timestamp>,
    /// Only actions before this time.
    pub until: Option<Timestamp>,
}

async fn list(
    ctx: &Ctx,
    actor: &Actor,
    scope: Scope,
    filter: &ActivityFilter,
    page: PageRequest,
    listing: access::Listing,
) -> Result<Page<Activity>, Error> {
    let before = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode::<i64>(LIST))
        .transpose()?;
    let limit = page.limit();
    let kinds: Vec<&str> = filter.kinds.iter().map(|kind| kind.as_str()).collect();
    let rows = store::read(
        ctx.store().reader(),
        &Read {
            visible: listing.visible,
            only: listing.only.as_deref(),
            viewer: access::acting_user(actor),
            scope,
            since: filter.since,
            until: filter.until,
            before,
            kinds: &kinds,
            limit: limit + 1,
        },
    )
    .await?;
    let items = rows
        .into_iter()
        .filter_map(|row| Activity::from_row(row).map(|activity| (activity.id, activity)))
        .collect::<Vec<_>>();
    Ok(Page::from_probe(
        items,
        limit,
        |(id, _)| Cursor::encode(LIST, id),
        |(_, item)| item,
    ))
}

/// What a user did, newest first, in the repositories the actor may see.
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without `read:repository`), `NotFound` (no such user);
/// `Invalid` on `cursor`.
pub async fn list_user_activity(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    filter: ActivityFilter,
    page: PageRequest,
) -> Result<Page<Activity>, Error> {
    let resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let target = crate::users::visible_user_id(ctx, actor, &user).await?;
    list(ctx, actor, Scope::Actor(target), &filter, page, listing).await
}

/// What happened in the repositories of an organization, newest first.
///
/// Errors: as [`orgs::get_organization`] and [`list_user_activity`].
pub async fn list_organization_activity(
    ctx: &Ctx,
    actor: &Actor,
    org: OrgRef,
    filter: ActivityFilter,
    page: PageRequest,
) -> Result<Page<Activity>, Error> {
    let resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let org = orgs::get_organization(ctx, actor, org).await?;
    list(ctx, actor, Scope::Owner(org.id), &filter, page, listing).await
}

/// What happened in the repositories of a team, newest first.
///
/// Errors: as [`crate::teams::get_team`] and [`list_user_activity`].
pub async fn list_team_activity(
    ctx: &Ctx,
    actor: &Actor,
    team: crate::teams::TeamRef,
    filter: ActivityFilter,
    page: PageRequest,
) -> Result<Page<Activity>, Error> {
    let resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let team = crate::teams::get_team(ctx, actor, team).await?;
    list(ctx, actor, Scope::Team(team.id), &filter, page, listing).await
}

/// What happened in a repository, newest first.
///
/// Errors: `NotFound` (the repository is not readable), `Unauthenticated`, `Forbidden`; `Invalid` on
/// `cursor`.
pub async fn list_repository_activity(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    filter: ActivityFilter,
    page: PageRequest,
) -> Result<Page<Activity>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let id = granted.row().id;
    list(ctx, actor, Scope::Repository(id), &filter, page, listing).await
}

/// The dashboard of the acting user: their own actions, what happened in their repositories and in those
/// they watch (and, once they follow people, what those did), newest first.
///
/// Errors: `Unauthenticated` (not a user), `Forbidden`; `Invalid` on `cursor`.
pub async fn list_dashboard_activity(
    ctx: &Ctx,
    actor: &Actor,
    filter: ActivityFilter,
    page: PageRequest,
) -> Result<Page<Activity>, Error> {
    let resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let user = access::acting_user(actor).ok_or(Error::Unauthenticated)?;
    list(ctx, actor, Scope::Dashboard(user), &filter, page, listing).await
}

/// Whether a user keeps their activity private. The user themself and administrators.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn get_activity_private(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<bool, Error> {
    let id = settings_user(ctx, actor, &user).await?;
    Ok(store::is_private(ctx.store().reader(), id).await?)
}

/// Makes a user's activity private (only they and administrators see it) or public again. The user
/// themself and administrators; a token needs `write:user`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn set_activity_private(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    private: bool,
) -> Result<bool, Error> {
    let id = settings_user(ctx, actor, &user).await?;
    if let Actor::Token(_) = actor {
        actor.require_scope(crate::Scope::Category(
            crate::Access::Write,
            crate::ScopeCategory::User,
        ))?;
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::set_private(uow.tx(), id, private, now).await?;
    uow.commit().await?;
    Ok(private)
}

async fn settings_user(ctx: &Ctx, actor: &Actor, user: &UserRef) -> Result<UserId, Error> {
    let me = match actor {
        Actor::Anonymous => return Err(Error::Unauthenticated),
        Actor::DeployKey(_) => return Err(Error::Forbidden),
        _ => actor.user_id(),
    };
    let id = crate::users::visible_user_id(ctx, actor, user).await?;
    let admin = crate::users::policy::sees_all(actor);
    if me != Some(id) && !admin {
        // Another user's setting does not exist for the actor.
        return Err(Error::NotFound);
    }
    Ok(id)
}

/// Deletes the actions older than [`RETENTION`]; returns how many (called by the maintenance task).
pub async fn purge(ctx: &Ctx) -> Result<u64, Error> {
    let before = Timestamp::from_unix_millis(ctx.now().as_unix_millis() - RETENTION.as_millis() as i64);
    let mut tx = ctx.store().write().await?;
    let removed = store::purge(&mut tx, before).await?;
    tx.commit().await?;
    Ok(removed)
}
