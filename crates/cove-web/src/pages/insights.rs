//! Repository insights (E17.8): `/{owner}/{repo}/insights` shows the contributors, the commits and the lines
//! per week and the commit graph of the default branch. The numbers come from `cove_core::insights` (a cached
//! job result); the page draws them as plain SVG, with classes instead of inline styles.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::Ctx;
use cove_core::insights::{self, GraphCommit, InsightsState, Week};
use cove_core::repos::RepoRef;

use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/insights", get(page))
}

const BAR: i64 = 6;
const CHART_HEIGHT: i64 = 80;
const LANE: i64 = 14;
const ROW: i64 = 28;

/// One bar of a chart.
struct Bar {
    x: i64,
    y: i64,
    height: i64,
    title: String,
}

struct Chart {
    width: i64,
    height: i64,
    bars: Vec<Bar>,
    /// The second series (removed lines), drawn below the axis.
    removed: Vec<Bar>,
}

/// Bars of a series, scaled to the largest value; a value above zero is at least one pixel high.
fn bars(weeks: &[Week], value: impl Fn(&Week) -> u64, label: &str) -> Vec<Bar> {
    let max = weeks.iter().map(&value).max().unwrap_or(0).max(1);
    weeks
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let v = value(w);
            let height = if v == 0 {
                0
            } else {
                ((v * CHART_HEIGHT as u64) / max).max(1) as i64
            };
            Bar {
                x: i as i64 * BAR,
                y: CHART_HEIGHT - height,
                height,
                title: format!("{}: {v} {label}", i18n::date(w.start)),
            }
        })
        .collect()
}

fn commit_chart(weeks: &[Week]) -> Chart {
    Chart {
        width: weeks.len() as i64 * BAR,
        height: CHART_HEIGHT,
        bars: bars(weeks, |w| w.commits, &i18n::t("insights.commits_unit")),
        removed: Vec::new(),
    }
}

fn line_chart(weeks: &[Week]) -> Chart {
    let max = weeks
        .iter()
        .map(|w| w.insertions.max(w.deletions))
        .max()
        .unwrap_or(0)
        .max(1);
    let scaled = |v: u64| {
        if v == 0 {
            0
        } else {
            ((v * (CHART_HEIGHT as u64 / 2)) / max).max(1) as i64
        }
    };
    let half = CHART_HEIGHT / 2;
    let mut chart = Chart {
        width: weeks.len() as i64 * BAR,
        height: CHART_HEIGHT,
        bars: Vec::new(),
        removed: Vec::new(),
    };
    for (i, w) in weeks.iter().enumerate() {
        let x = i as i64 * BAR;
        let added = scaled(w.insertions);
        let removed = scaled(w.deletions);
        chart.bars.push(Bar {
            x,
            y: half - added,
            height: added,
            title: format!("{}: +{}", i18n::date(w.start), w.insertions),
        });
        chart.removed.push(Bar {
            x,
            y: half,
            height: removed,
            title: format!("{}: -{}", i18n::date(w.start), w.deletions),
        });
    }
    chart
}

struct ContributorRow {
    name: String,
    commits: u64,
    insertions: u64,
    deletions: u64,
    last: String,
}

struct GraphRow {
    id: String,
    short: String,
    summary: String,
    author: String,
    when: String,
    width: i64,
    center: i64,
    from_above: bool,
    has_parent: bool,
    through: Vec<i64>,
    /// `(x of the parent column)` for parents in other columns.
    branches: Vec<i64>,
    lane: usize,
}

fn graph_rows(graph: &[GraphCommit]) -> Vec<GraphRow> {
    let lanes = graph
        .iter()
        .flat_map(|g| {
            std::iter::once(g.lane)
                .chain(g.through.iter().copied())
                .chain(g.parent_lanes.iter().copied())
        })
        .max()
        .map_or(1, |m| m + 1) as i64;
    graph
        .iter()
        .map(|g| GraphRow {
            id: g.id.clone(),
            short: g.id.chars().take(8).collect(),
            summary: g.summary.clone(),
            author: g.author.clone(),
            when: i18n::date(g.time),
            width: lanes * LANE,
            center: g.lane as i64 * LANE + LANE / 2,
            from_above: g.from_above,
            has_parent: !g.parents.is_empty(),
            through: g.through.iter().map(|l| *l as i64 * LANE + LANE / 2).collect(),
            branches: g
                .parent_lanes
                .iter()
                .filter(|l| **l != g.lane)
                .map(|l| *l as i64 * LANE + LANE / 2)
                .collect(),
            lane: g.lane % 6,
        })
        .collect()
}

#[derive(Template)]
#[template(path = "pages/insights/index.html")]
struct InsightsPage {
    shell: Shell,
    repo: RepoHeader,
    /// `current`, `stale`, `pending` or `empty`.
    state: &'static str,
    commits: u64,
    truncated: bool,
    contributors: Vec<ContributorRow>,
    has_weeks: bool,
    commit_chart: Chart,
    line_chart: Chart,
    graph: Vec<GraphRow>,
    row_height: i64,
}

async fn page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path().to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "insights", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let view =
        match insights::get_repository_insights(&ctx, viewer.actor(), RepoRef::name(&owner, &name)).await {
            Ok(view) => view,
            Err(error) => return repo_header::failure(&error, &path),
        };
    let state = match view.state {
        InsightsState::Current => "current",
        InsightsState::Stale => "stale",
        InsightsState::Pending => "pending",
        _ => "empty",
    };
    let data = view.insights;
    let weeks = data.as_ref().map(|d| d.weeks.clone()).unwrap_or_default();
    render(&InsightsPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        repo: header,
        state,
        commits: data.as_ref().map_or(0, |d| d.commits),
        truncated: data.as_ref().is_some_and(|d| d.truncated),
        contributors: data
            .as_ref()
            .map(|d| {
                d.contributors
                    .iter()
                    .map(|c| ContributorRow {
                        name: c.name.clone(),
                        commits: c.commits,
                        insertions: c.insertions,
                        deletions: c.deletions,
                        last: i18n::date(c.last),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        has_weeks: !weeks.is_empty(),
        commit_chart: commit_chart(&weeks),
        line_chart: line_chart(&weeks),
        graph: data.as_ref().map(|d| graph_rows(&d.graph)).unwrap_or_default(),
        row_height: ROW,
    })
}
