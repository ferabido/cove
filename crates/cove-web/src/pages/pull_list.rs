//! The pull request lists (E11.27): `/{owner}/{repo}/pulls` of a repository and `/pulls` ("your pull requests":
//! created by me, assigned to me, review requested from me, across the readable repositories).
//!
//! The filters are the issue list's (text, labels, author, assignee, milestone, sort; `issue_list::Params`) plus
//! the pull request ones, all in the URL: `state` (`open` default, `merged`, `closed`, `all`), `draft`
//! (`yes`/`no`) and `review` (`approved`, `changes_requested`, `required`). Counters (open / finished) follow
//! the other filters. A list costs the issue list's queries plus one for the pull request columns and one for the
//! counters (`pages.pulls` in `crates/cove-test/budgets.toml`).

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, RawQuery, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::pulls::{self, ListPullRequests, ListedPullRequest, PullState, PullStateFilter, ReviewFilter};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Cursor, Error, PageRequest};

use super::issue_list::{PAGE_SIZE, Params, SortOption};
use super::issues::{LabelOption, MilestoneOption, label_options, merge_css, milestone_options};
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/pulls", get(repo_list))
        .route("/pulls", get(mine))
}

/// The filters of a pull request list as the URL has them.
#[derive(Clone, Debug, Default)]
pub(crate) struct PullParams {
    pub(crate) base: Params,
    /// `open` (default), `merged`, `closed` or `all`.
    pub(crate) state: String,
    /// `yes`, `no` or empty.
    pub(crate) draft: String,
    /// `approved`, `changes_requested`, `required` or empty.
    pub(crate) review: String,
    /// The tab of "your pull requests": `created` (default), `assigned` or `review`.
    pub(crate) tab: String,
}

impl PullParams {
    fn parse(raw: Option<&str>) -> PullParams {
        let mut p = PullParams {
            base: Params::parse(raw),
            ..PullParams::default()
        };
        let pairs: Vec<(String, String)> = serde_urlencoded::from_str(raw.unwrap_or("")).unwrap_or_default();
        for (key, value) in pairs {
            let value = value.trim().to_owned();
            match (key.as_str(), value.as_str()) {
                ("state", "merged" | "closed" | "all") => p.state = value,
                ("draft", "yes" | "no") => p.draft = value,
                ("review", "approved" | "changes_requested" | "required") => p.review = value,
                ("tab", "assigned" | "review") => p.tab = value,
                _ => {}
            }
        }
        // The state is ours, not the issue list's open/closed.
        p.base.closed = false;
        p.base.tab.clear();
        p
    }

    fn state_value(&self) -> &str {
        if self.state.is_empty() {
            "open"
        } else {
            &self.state
        }
    }

    fn filtered(&self) -> bool {
        self.base.filtered() || !self.draft.is_empty() || !self.review.is_empty()
    }

    fn href(&self, base: &str, change: impl FnOnce(&mut PullParams)) -> String {
        let mut next = self.clone();
        next.base.cursor.clear();
        change(&mut next);
        let plain = next.base.href(base, |_| {});
        let mut extra: Vec<(&str, &str)> = Vec::new();
        if !next.tab.is_empty() && next.tab != "created" {
            extra.push(("tab", &next.tab));
        }
        if next.state_value() != "open" {
            extra.push(("state", next.state_value()));
        }
        if !next.draft.is_empty() {
            extra.push(("draft", &next.draft));
        }
        if !next.review.is_empty() {
            extra.push(("review", &next.review));
        }
        let cursor = (!next.base.cursor.is_empty()).then(|| next.base.cursor.clone());
        if let Some(cursor) = &cursor {
            extra.push(("cursor", cursor));
        }
        if extra.is_empty() {
            return plain;
        }
        let tail = serde_urlencoded::to_string(&extra).unwrap_or_default();
        if plain.contains('?') {
            format!("{plain}&{tail}")
        } else {
            format!("{plain}?{tail}")
        }
    }

    fn query(&self, repo: Option<RepoRef>) -> ListPullRequests {
        let mut query = ListPullRequests::default();
        query.filters = self.base.query(repo);
        query.state = match self.state_value() {
            "merged" => PullStateFilter::Merged,
            "closed" => PullStateFilter::Closed,
            "all" => PullStateFilter::All,
            _ => PullStateFilter::Open,
        };
        query.draft = match self.draft.as_str() {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        };
        query.review = match self.review.as_str() {
            "approved" => Some(ReviewFilter::Approved),
            "changes_requested" => Some(ReviewFilter::ChangesRequested),
            "required" => Some(ReviewFilter::ReviewRequired),
            _ => None,
        };
        query
    }
}

/// A row of the list.
pub(crate) struct PullRow {
    url: String,
    repository: String,
    number: i64,
    title: String,
    /// `open`, `draft`, `merged` or `closed`.
    state: &'static str,
    state_label: String,
    meta: String,
    head: String,
    base: String,
    comments: i64,
}

fn rows(items: &[ListedPullRequest]) -> Vec<PullRow> {
    items
        .iter()
        .map(|item| {
            let issue = &item.listed.issue;
            let repo = &item.listed.repository;
            let (state, label) = match (item.pull_state, item.draft) {
                (PullState::Merged, _) => ("merged", "pulls.state_merged"),
                (PullState::Closed, _) => ("closed", "pulls.state_closed"),
                (PullState::Open, true) => ("draft", "pulls.state_draft"),
                (PullState::Open, false) => ("open", "pulls.state_open"),
            };
            let ago = |t: cove_core::Timestamp| i18n::ago(t.as_unix_millis() / 1000);
            let by = issue
                .author
                .as_ref()
                .map_or_else(|| i18n::t("issues.ghost").into_owned(), |u| u.name.clone());
            let meta = match item.pull_state {
                PullState::Merged => i18n::tf(
                    "pulls.list_merged",
                    "when",
                    &ago(item.merged_at.unwrap_or(issue.updated_at)),
                ),
                PullState::Closed => i18n::tf(
                    "issues.meta_closed",
                    "when",
                    &ago(issue.closed_at.unwrap_or(issue.updated_at)),
                ),
                PullState::Open => {
                    i18n::tf2("issues.meta_opened", "when", &ago(issue.created_at), "who", &by)
                }
            };
            PullRow {
                url: format!("/{}/{}/pulls/{}", repo.owner, repo.name, issue.number),
                repository: format!("{}/{}", repo.owner, repo.name),
                number: issue.number,
                title: issue.title.clone(),
                state,
                state_label: i18n::t(label).into_owned(),
                meta,
                head: item.head_branch.clone(),
                base: item.base_branch.clone(),
                comments: i64::try_from(issue.comment_count).unwrap_or(i64::MAX),
            }
        })
        .collect()
}

/// The choices of a select of the filter form.
pub(crate) struct Choice {
    value: &'static str,
    label: String,
    selected: bool,
}

fn choices(current: &str, list: &[(&'static str, &str)]) -> Vec<Choice> {
    list.iter()
        .map(|(value, key)| Choice {
            value,
            label: i18n::t(key).into_owned(),
            selected: *value == current,
        })
        .collect()
}

fn request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

const STATES: [(&str, &str); 4] = [
    ("open", "pulls.filter_open"),
    ("merged", "pulls.filter_merged"),
    ("closed", "pulls.filter_closed"),
    ("all", "pulls.filter_all"),
];
const DRAFTS: [(&str, &str); 3] = [
    ("", "pulls.filter_any"),
    ("yes", "pulls.filter_drafts"),
    ("no", "pulls.filter_ready"),
];
const REVIEWS: [(&str, &str); 4] = [
    ("", "pulls.filter_any"),
    ("approved", "pulls.filter_approved"),
    ("changes_requested", "pulls.filter_changes"),
    ("required", "pulls.filter_required"),
];

#[derive(Template)]
#[template(path = "pages/pulls/list.html")]
struct ListPage {
    shell: Shell,
    repo: RepoHeader,
    p: PullParams,
    base: String,
    rows: Vec<PullRow>,
    show_repo: bool,
    css: Option<String>,
    open_count: u64,
    closed_count: u64,
    states: Vec<Choice>,
    drafts: Vec<Choice>,
    reviews: Vec<Choice>,
    sorts: Vec<SortOption>,
    label_opts: Vec<LabelOption>,
    milestone_opts: Vec<MilestoneOption>,
    filtered: bool,
    clear_url: String,
    open_url: String,
    finished_url: String,
    new_url: String,
    can_open: bool,
    next_url: Option<String>,
    first_url: Option<String>,
}

async fn page_of(
    ctx: &Ctx,
    viewer: &Viewer,
    p: &mut PullParams,
    query: &ListPullRequests,
) -> Result<(cove_core::Page<ListedPullRequest>, cove_core::issues::IssueCounts), Error> {
    let mut found =
        pulls::list_pull_requests(ctx, viewer.actor(), query.clone(), request(&p.base.cursor)).await;
    if matches!(found, Err(Error::Invalid { .. })) && !p.base.cursor.is_empty() {
        p.base.cursor.clear();
        found = pulls::list_pull_requests(ctx, viewer.actor(), query.clone(), request("")).await;
    }
    let page = found?;
    let counts = pulls::count_pull_requests(ctx, viewer.actor(), query.clone()).await?;
    Ok((page, counts))
}

async fn repo_list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "pulls", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let mut p = PullParams::parse(raw.as_deref());
    let query = p.query(Some(header.repo_ref()));
    let (page, counts) = match page_of(&ctx, &viewer, &mut p, &query).await {
        Ok(found) => found,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let base = header.path("/pulls");
    let (label_opts, css) = label_options(&ctx, &viewer, &header, &p.base.labels).await;
    let milestone_opts = milestone_options(&ctx, &viewer, &header, &p.base.milestone, false).await;
    let shell = Shell::new(&ctx, &viewer, &path, "").await;
    render(&ListPage {
        rows: rows(&page.items),
        show_repo: false,
        css: merge_css(None, css),
        open_count: counts.open,
        closed_count: counts.closed,
        states: choices(p.state_value(), &STATES),
        drafts: choices(&p.draft, &DRAFTS),
        reviews: choices(&p.review, &REVIEWS),
        sorts: p.base.sort_options(),
        label_opts,
        milestone_opts,
        filtered: p.filtered(),
        clear_url: PullParams {
            state: p.state.clone(),
            ..PullParams::default()
        }
        .href(&base, |_| {}),
        open_url: p.href(&base, |q| q.state.clear()),
        finished_url: p.href(&base, |q| q.state = "closed".to_owned()),
        new_url: header.path("/branches"),
        can_open: viewer.is_signed_in() && header.can_write && !header.archived,
        next_url: page
            .next_cursor
            .map(|c| p.href(&base, |q| q.base.cursor = c.as_str().to_owned())),
        first_url: (!p.base.cursor.is_empty()).then(|| p.href(&base, |_| {})),
        shell,
        repo: header,
        base,
        p,
    })
}

#[derive(Template)]
#[template(path = "pages/pulls/mine.html")]
struct MinePage {
    shell: Shell,
    p: PullParams,
    tab: &'static str,
    rows: Vec<PullRow>,
    show_repo: bool,
    open_count: u64,
    closed_count: u64,
    states: Vec<Choice>,
    drafts: Vec<Choice>,
    reviews: Vec<Choice>,
    created_url: String,
    assigned_url: String,
    review_url: String,
    open_url: String,
    closed_url: String,
    filtered: bool,
    clear_url: String,
    next_url: Option<String>,
    first_url: Option<String>,
}

async fn mine(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/pulls", |p| p.as_str()).to_owned();
    let shell = Shell::new(&ctx, user.viewer(), &path, "pulls").await;
    let Some(me) = shell.user.as_ref().map(|u| u.name.clone()) else {
        return repo_header::failure(&Error::Unauthenticated, &path);
    };
    let mut p = PullParams::parse(raw.as_deref());
    let tab: &'static str = match p.tab.as_str() {
        "assigned" => "assigned",
        "review" => "review",
        _ => "created",
    };
    // The tab decides who; the other people filters do not apply here.
    p.base.assignee.clear();
    p.base.author.clear();
    p.base.mentioned.clear();
    p.base.no_assignee = false;
    p.tab = tab.to_owned();
    let mut query = p.query(None);
    match tab {
        "assigned" => query.filters.assignee = Some(me),
        "review" => query.review_requested_from_me = true,
        _ => query.filters.author = Some(me),
    }
    let (page, counts) = match page_of(&ctx, user.viewer(), &mut p, &query).await {
        Ok(found) => found,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let base = "/pulls";
    render(&MinePage {
        tab,
        rows: rows(&page.items),
        show_repo: true,
        open_count: counts.open,
        closed_count: counts.closed,
        states: choices(p.state_value(), &STATES),
        drafts: choices(&p.draft, &DRAFTS),
        reviews: choices(&p.review, &REVIEWS),
        created_url: p.href(base, |q| q.tab = "created".to_owned()),
        assigned_url: p.href(base, |q| q.tab = "assigned".to_owned()),
        review_url: p.href(base, |q| q.tab = "review".to_owned()),
        open_url: p.href(base, |q| q.state.clear()),
        closed_url: p.href(base, |q| q.state = "closed".to_owned()),
        filtered: p.filtered(),
        clear_url: PullParams {
            tab: p.tab.clone(),
            state: p.state.clone(),
            ..PullParams::default()
        }
        .href(base, |_| {}),
        next_url: page
            .next_cursor
            .map(|c| p.href(base, |q| q.base.cursor = c.as_str().to_owned())),
        first_url: (!p.base.cursor.is_empty()).then(|| p.href(base, |_| {})),
        shell,
        p,
    })
}
