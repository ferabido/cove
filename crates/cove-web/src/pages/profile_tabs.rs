//! The tabs of a profile (E17.6): the contribution heatmap and the profile README of the overview, the
//! activity tab and the starred tab. The services decide what the viewer may see.

use cove_auth_web::Viewer;
use cove_core::activity::{self, ActivityFilter, HeatmapDay};
use cove_core::stars;
use cove_core::users::UserRef;
use cove_core::{Ctx, Error};

use super::activity::{ActivityRow, next_link, request, row as activity_row};
use super::dashboard::{RepoRow, row as repo_row};
use super::markup;
use crate::i18n;

const DAY_SECONDS: i64 = 86_400;
const WEEKS: i64 = 53;
const STEP: i64 = 14;

/// One day of the heatmap.
pub(super) struct HeatCell {
    pub(super) x: i64,
    pub(super) y: i64,
    pub(super) level: u8,
    pub(super) title: String,
}

/// The heatmap as an SVG grid: weeks as columns, weekdays (Sunday first) as rows.
pub(super) struct Heatmap {
    pub(super) cells: Vec<HeatCell>,
    pub(super) width: i64,
    pub(super) height: i64,
    pub(super) summary: String,
}

fn level(count: u64, max: u64) -> u8 {
    if count == 0 || max == 0 {
        0
    } else {
        u8::try_from((count * 4).div_ceil(max).clamp(1, 4)).unwrap_or(4)
    }
}

/// Builds the grid of the last year ending at `today` (Unix seconds) from the days with actions.
pub(super) fn heatmap(days: &[HeatmapDay], today: i64) -> Heatmap {
    let today_day = today.div_euclid(DAY_SECONDS);
    // 1970-01-01 was a Thursday; weekday 0 is Sunday.
    let weekday = |day: i64| (day + 4).rem_euclid(7);
    let first_day = today_day - weekday(today_day) - (WEEKS - 1) * 7;
    let max = days.iter().map(|d| d.contributions).max().unwrap_or(0);
    let total: u64 = days.iter().map(|d| d.contributions).sum();
    let mut cells = Vec::new();
    for day in first_day..=today_day {
        let timestamp = day * DAY_SECONDS;
        let count = days
            .iter()
            .find(|d| d.timestamp == timestamp)
            .map_or(0, |d| d.contributions);
        let column = (day - first_day) / 7;
        cells.push(HeatCell {
            x: column * STEP,
            y: weekday(day) * STEP,
            level: level(count, max),
            title: i18n::tf2(
                "profile.heat_title",
                "count",
                &i18n::tn("profile.heat_count", i64::try_from(count).unwrap_or(i64::MAX)),
                "date",
                &i18n::date(timestamp),
            ),
        });
    }
    Heatmap {
        cells,
        width: WEEKS * STEP,
        height: 7 * STEP,
        summary: i18n::tn("profile.heat_total", i64::try_from(total).unwrap_or(i64::MAX)),
    }
}

/// The heatmap of a user as the viewer may see it; empty on a failure.
pub(super) async fn heatmap_of(ctx: &Ctx, viewer: &Viewer, user: &UserRef) -> Heatmap {
    let days = activity::contribution_heatmap(ctx, viewer.actor(), user.clone())
        .await
        .unwrap_or_default();
    heatmap(&days, ctx.now().as_unix_millis() / 1000)
}

/// The rendered profile README, when there is one.
pub(super) async fn readme_of(ctx: &Ctx, viewer: &Viewer, user: &UserRef, name: &str) -> Option<String> {
    let readme = activity::get_profile_readme(ctx, viewer.actor(), user.clone())
        .await
        .ok()
        .flatten()?;
    Some(
        markup::render(Some(&format!("profile:{name}")), &readme.text)
            .html()
            .to_owned(),
    )
}

/// A page of the user's activity.
pub(super) async fn activity_of(
    ctx: &Ctx,
    viewer: &Viewer,
    user: &UserRef,
    cursor: &str,
    base: &str,
) -> (Vec<ActivityRow>, Option<String>) {
    let list = |cursor: &str| {
        activity::list_user_activity(
            ctx,
            viewer.actor(),
            user.clone(),
            ActivityFilter::default(),
            request(cursor),
        )
    };
    let mut result = list(cursor).await;
    if matches!(result, Err(Error::Invalid { .. })) {
        result = list("").await;
    }
    match result {
        Ok(page) => (
            page.items.iter().map(activity_row).collect(),
            next_link(base, page.next_cursor),
        ),
        Err(error) => {
            tracing::warn!(%error, "a profile could not list activity");
            (Vec::new(), None)
        }
    }
}

/// A page of the repositories the user starred.
pub(super) async fn starred_of(
    ctx: &Ctx,
    viewer: &Viewer,
    user: &UserRef,
    cursor: &str,
    base: &str,
) -> (Vec<RepoRow>, Option<String>) {
    let list =
        |cursor: &str| stars::list_starred_repositories(ctx, viewer.actor(), user.clone(), request(cursor));
    let mut result = list(cursor).await;
    if matches!(result, Err(Error::Invalid { .. })) {
        result = list("").await;
    }
    match result {
        Ok(page) => (
            page.items.iter().map(|item| repo_row(&item.repository)).collect(),
            next_link(base, page.next_cursor),
        ),
        Err(error) => {
            tracing::warn!(%error, "a profile could not list starred repositories");
            (Vec::new(), None)
        }
    }
}
