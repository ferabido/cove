//! The contribution heatmap (E17.6): how many actions a user did on each day of the last year.

use cove_store::Timestamp;
use cove_store::activity::{self as store, Read, Scope};
use serde::Serialize;

use super::access;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::users::UserRef;

/// How many days back the heatmap looks.
pub const DAYS: i64 = 365;
const DAY_MILLIS: i64 = 24 * 3600 * 1000;

/// A day with actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct HeatmapDay {
    /// The start of the day (UTC), in Unix seconds.
    pub timestamp: i64,
    /// How many actions the user did that day.
    pub contributions: u64,
}

/// The days of the last [`DAYS`] days on which a user did something the actor may see, oldest first. Days
/// without actions are left out. Actions in repositories the actor may not read, and all actions of a user
/// who keeps their activity private (unless the actor is that user or an administrator), are not counted.
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without `read:repository`), `NotFound` (no such user).
pub async fn contribution_heatmap(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<Vec<HeatmapDay>, Error> {
    let resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let target = crate::users::visible_user_id(ctx, actor, &user).await?;
    let today = ctx.now().as_unix_millis() / DAY_MILLIS * DAY_MILLIS;
    let since = Timestamp::from_unix_millis(today - (DAYS - 1) * DAY_MILLIS);
    let rows = store::heatmap(
        ctx.store().reader(),
        &Read {
            visible: listing.visible,
            only: listing.only.as_deref(),
            viewer: access::acting_user(actor),
            scope: Scope::Actor(target),
            since: Some(since),
            until: None,
            before: None,
            kinds: &[],
            limit: 0,
        },
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| HeatmapDay {
            timestamp: row.day,
            contributions: u64::try_from(row.contributions).unwrap_or(0),
        })
        .collect())
}
