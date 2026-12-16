//! The activity of a repository over a period (E17.5): what was opened, closed, merged and pushed, and who
//! was active.

use cove_store::Timestamp;
use cove_store::activity::{self as store, Read, Scope};
use serde::Serialize;

use super::{ActivityKind, ActivityUser, access};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::RepoRef;
use crate::repos::access::{Db, Wanted};

const DAY_MILLIS: i64 = 24 * 3600 * 1000;
/// The most active users a summary names.
pub const ACTIVE_USERS: u32 = 10;

/// How far back a summary looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    /// 24 hours.
    Day,
    /// 7 days.
    Week,
    /// 30 days.
    Month,
    /// 90 days.
    Quarter,
    /// 180 days.
    HalfYear,
    /// 365 days.
    Year,
}

impl Period {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::HalfYear => "half_year",
            Self::Year => "year",
        }
    }

    /// The period of a name.
    pub fn parse(text: &str) -> Option<Self> {
        [
            Self::Day,
            Self::Week,
            Self::Month,
            Self::Quarter,
            Self::HalfYear,
            Self::Year,
        ]
        .into_iter()
        .find(|period| period.as_str() == text)
    }

    /// The length in days.
    pub fn days(self) -> i64 {
        match self {
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 30,
            Self::Quarter => 90,
            Self::HalfYear => 180,
            Self::Year => 365,
        }
    }
}

/// A user and how many actions they did in the period.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ActiveUser {
    /// The user.
    pub user: ActivityUser,
    /// Their actions in the period.
    pub actions: u64,
}

/// What happened in a repository in a period.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ActivitySummary {
    /// The period.
    pub period: Period,
    /// The start of the period.
    pub since: Timestamp,
    /// Issues opened.
    pub issues_opened: u64,
    /// Issues closed.
    pub issues_closed: u64,
    /// Pull requests opened.
    pub pulls_opened: u64,
    /// Pull requests merged.
    pub pulls_merged: u64,
    /// Pull requests closed without being merged.
    pub pulls_closed: u64,
    /// Pushes (one per branch or tag changed).
    pub pushes: u64,
    /// Every recorded action in the period.
    pub total: u64,
    /// The most active users, most active first (at most [`ACTIVE_USERS`]).
    pub active_users: Vec<ActiveUser>,
}

/// The activity of a repository over a period. Needs read access to the repository; the actions of users
/// who keep their activity private are left out for everyone but them and administrators.
///
/// Errors: `NotFound` (not readable), `Unauthenticated`, `Forbidden`.
pub async fn repository_activity_summary(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    period: Period,
) -> Result<ActivitySummary, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    let id = granted.row().id;
    let since = Timestamp::from_unix_millis(ctx.now().as_unix_millis() - period.days() * DAY_MILLIS);
    let read = Read {
        visible: listing.visible,
        only: listing.only.as_deref(),
        viewer: access::acting_user(actor),
        scope: Scope::Repository(id),
        since: Some(since),
        until: None,
        before: None,
        kinds: &[],
        limit: ACTIVE_USERS,
    };
    let counts = store::count_by_kind(ctx.store().reader(), &read).await?;
    let users = store::top_actors(ctx.store().reader(), &read).await?;
    let count = |kind: ActivityKind| {
        counts
            .iter()
            .find(|c| c.kind == kind.as_str())
            .map_or(0, |c| u64::try_from(c.count).unwrap_or(0))
    };
    Ok(ActivitySummary {
        period,
        since,
        issues_opened: count(ActivityKind::IssueOpened),
        issues_closed: count(ActivityKind::IssueClosed),
        pulls_opened: count(ActivityKind::PullOpened),
        pulls_merged: count(ActivityKind::PullMerged),
        pulls_closed: count(ActivityKind::PullClosed),
        pushes: count(ActivityKind::Push)
            + count(ActivityKind::BranchCreated)
            + count(ActivityKind::TagCreated),
        total: counts.iter().map(|c| u64::try_from(c.count).unwrap_or(0)).sum(),
        active_users: users
            .into_iter()
            .map(|u| ActiveUser {
                user: ActivityUser {
                    id: u.user_id,
                    name: u.name,
                    display_name: String::new(),
                },
                actions: u64::try_from(u.count).unwrap_or(0),
            })
            .collect(),
    })
}
