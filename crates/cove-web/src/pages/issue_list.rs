//! What the issue lists share (repository issues, milestone page, "your issues"): the filters as they live
//! in the URL, the query they make, and the rows. Every filter is a plain query parameter, so a filtered
//! view can be bookmarked and the filter form is a `GET` form that works without JavaScript.
//!
//! | Parameter | Meaning |
//! |---|---|
//! | `state` | `open` (default) or `closed` |
//! | `q` | text search (word prefixes) |
//! | `label` (repeated) | issues with all these labels |
//! | `milestone` | a title, or `!none` for issues without one |
//! | `assignee`, `author`, `mentioned` | user names; `no_assignee=1` for unassigned issues |
//! | `due` | `overdue` (open and past due) or `none` (no due date); `due_before`, `due_after`: dates `YYYY-MM-DD` |
//! | `sort` | `<updated\|created\|comments>-<asc\|desc>`, default `updated-desc` |
//! | `cursor` | the next page |

use cove_core::discovery::SortOrder;
use cove_core::issues::{DetailedIssue, IssueQuery, IssueSort, IssueState, StateFilter};
use cove_core::repos::RepoRef;

use super::label_css;
use crate::i18n;

/// Issues per page.
pub(crate) const PAGE_SIZE: u32 = 25;
/// The most labels or milestones the filter offers.
pub(crate) const OPTIONS_MAX: u32 = 100;
/// The milestone parameter's value for "no milestone".
pub(crate) const NO_MILESTONE: &str = "!none";
/// The project parameter's value for "on no project board".
pub(crate) const NO_PROJECT: &str = "!none";

/// The sort choices: the value in the URL and the catalogue key of its label.
pub(crate) const SORTS: [(&str, &str, IssueSort, SortOrder); 6] = [
    (
        "updated-desc",
        "issues.sort_updated_desc",
        IssueSort::Updated,
        SortOrder::Desc,
    ),
    (
        "updated-asc",
        "issues.sort_updated_asc",
        IssueSort::Updated,
        SortOrder::Asc,
    ),
    (
        "created-desc",
        "issues.sort_created_desc",
        IssueSort::Created,
        SortOrder::Desc,
    ),
    (
        "created-asc",
        "issues.sort_created_asc",
        IssueSort::Created,
        SortOrder::Asc,
    ),
    (
        "comments-desc",
        "issues.sort_comments_desc",
        IssueSort::Comments,
        SortOrder::Desc,
    ),
    (
        "comments-asc",
        "issues.sort_comments_asc",
        IssueSort::Comments,
        SortOrder::Asc,
    ),
];

/// One entry of the sort selector.
pub(crate) struct SortOption {
    pub(crate) value: &'static str,
    pub(crate) label: String,
    pub(crate) selected: bool,
}

/// The filters of a list, as in the URL.
#[derive(Clone, Debug, Default)]
pub(crate) struct Params {
    pub(crate) closed: bool,
    pub(crate) q: String,
    pub(crate) sort: String,
    pub(crate) labels: Vec<String>,
    pub(crate) milestone: String,
    /// A project id, `!none` for issues on no board, or empty (E21.4).
    pub(crate) project: String,
    pub(crate) assignee: String,
    pub(crate) no_assignee: bool,
    pub(crate) author: String,
    pub(crate) mentioned: String,
    /// `overdue`, `none` or empty.
    pub(crate) due: String,
    /// `YYYY-MM-DD` or empty.
    pub(crate) due_before: String,
    /// `YYYY-MM-DD` or empty.
    pub(crate) due_after: String,
    pub(crate) cursor: String,
    /// The tab of "your issues": `assigned` (default), `created` or `mentioned`.
    pub(crate) tab: String,
}

impl Params {
    /// The parameters of a raw query string; unknown parameters are ignored.
    pub(crate) fn parse(raw: Option<&str>) -> Params {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_str(raw.unwrap_or("")).unwrap_or_default();
        let mut params = Params::default();
        for (key, value) in pairs {
            let value = value.trim().to_owned();
            match key.as_str() {
                "state" => params.closed = value == "closed",
                "q" => params.q = value.chars().take(cove_core::issues::TEXT_MAX_LEN).collect(),
                "label" if !value.is_empty() && params.labels.len() < 20 => params.labels.push(value),
                "milestone" => params.milestone = value,
                "project" if value == NO_PROJECT || value.parse::<i64>().is_ok() => params.project = value,
                "assignee" => params.assignee = value,
                "no_assignee" => params.no_assignee = value == "1",
                "author" => params.author = value,
                "mentioned" => params.mentioned = value,
                "due" if matches!(value.as_str(), "overdue" | "none") => params.due = value,
                "due_before" if is_date(&value) => params.due_before = value,
                "due_after" if is_date(&value) => params.due_after = value,
                "sort" if SORTS.iter().any(|(v, ..)| *v == value) => params.sort = value,
                "cursor" => params.cursor = value,
                "tab" if matches!(value.as_str(), "assigned" | "created" | "mentioned") => params.tab = value,
                _ => {}
            }
        }
        params
    }

    /// The sort in effect (the default when none is given).
    pub(crate) fn sort_value(&self) -> &'static str {
        SORTS
            .iter()
            .find(|(value, ..)| *value == self.sort)
            .map_or(SORTS[0].0, |entry| entry.0)
    }

    /// The sort selector.
    pub(crate) fn sort_options(&self) -> Vec<SortOption> {
        let current = self.sort_value();
        SORTS
            .iter()
            .map(|(value, key, ..)| SortOption {
                value,
                label: i18n::t(key).into_owned(),
                selected: *value == current,
            })
            .collect()
    }

    /// Whether any filter besides the state is set.
    pub(crate) fn filtered(&self) -> bool {
        !self.q.is_empty()
            || !self.labels.is_empty()
            || !self.milestone.is_empty()
            || !self.project.is_empty()
            || !self.assignee.is_empty()
            || self.no_assignee
            || !self.author.is_empty()
            || !self.mentioned.is_empty()
            || !self.due.is_empty()
            || !self.due_before.is_empty()
            || !self.due_after.is_empty()
    }

    /// The URL of `base` with these parameters after `change` (which sees a copy). The cursor is dropped
    /// unless `change` sets it; defaults are left out.
    pub(crate) fn href(&self, base: &str, change: impl FnOnce(&mut Params)) -> String {
        let mut next = self.clone();
        next.cursor.clear();
        change(&mut next);
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        if !next.tab.is_empty() && next.tab != "assigned" {
            pairs.push(("tab", &next.tab));
        }
        if next.closed {
            pairs.push(("state", "closed"));
        }
        if !next.q.is_empty() {
            pairs.push(("q", &next.q));
        }
        for label in &next.labels {
            pairs.push(("label", label));
        }
        for (key, value) in [
            ("milestone", &next.milestone),
            ("project", &next.project),
            ("assignee", &next.assignee),
            ("author", &next.author),
            ("mentioned", &next.mentioned),
            ("due", &next.due),
            ("due_before", &next.due_before),
            ("due_after", &next.due_after),
        ] {
            if !value.is_empty() {
                pairs.push((key, value));
            }
        }
        if next.no_assignee {
            pairs.push(("no_assignee", "1"));
        }
        if next.sort_value() != SORTS[0].0 {
            pairs.push(("sort", next.sort_value()));
        }
        if !next.cursor.is_empty() {
            pairs.push(("cursor", &next.cursor));
        }
        if pairs.is_empty() {
            return base.to_owned();
        }
        format!(
            "{base}?{}",
            serde_urlencoded::to_string(&pairs).unwrap_or_default()
        )
    }

    /// The service query for these filters, in `repo` or (`None`) in every readable repository.
    pub(crate) fn query(&self, repo: Option<RepoRef>) -> IssueQuery {
        let mut query = IssueQuery::default();
        query.repo = repo;
        query.state = if self.closed {
            StateFilter::Closed
        } else {
            StateFilter::Open
        };
        let text = |value: &str| (!value.is_empty()).then(|| value.to_owned());
        query.text = text(&self.q);
        query.labels = self.labels.clone();
        if self.milestone == NO_MILESTONE {
            query.no_milestone = true;
        } else {
            query.milestone = text(&self.milestone);
        }
        if self.project == NO_PROJECT {
            query.no_project = true;
        } else {
            query.project = self.project.parse::<i64>().ok().map(cove_core::ProjectId::new);
        }
        query.assignee = text(&self.assignee);
        query.no_assignee = self.no_assignee;
        query.author = text(&self.author);
        query.mentioned = text(&self.mentioned);
        query.overdue = self.due == "overdue";
        query.no_due_date = self.due == "none";
        query.due_before = start_of_day(&self.due_before);
        query.due_after = start_of_day(&self.due_after);
        let (_, _, sort, order) = SORTS
            .iter()
            .find(|(value, ..)| *value == self.sort_value())
            .copied()
            .unwrap_or(SORTS[0]);
        query.sort = sort;
        query.order = Some(order);
        query
    }
}

/// Whether `text` is a date `YYYY-MM-DD` (the value of a date field).
fn is_date(text: &str) -> bool {
    start_of_day(text).is_some()
}

/// The start (UTC) of the day `YYYY-MM-DD`.
fn start_of_day(text: &str) -> Option<cove_core::Timestamp> {
    let bytes = text.as_bytes();
    let shaped = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
    if !shaped {
        return None;
    }
    format!("{text}T00:00:00Z").parse().ok()
}

/// A label chip.
pub(crate) struct Chip {
    pub(crate) name: String,
    /// The class that colours it (`lc-<hex>`, from `/-/labels.css`).
    pub(crate) class: String,
}

/// A user next to an issue.
pub(crate) struct Person {
    pub(crate) name: String,
}

/// A row of a list.
pub(crate) struct Row {
    pub(crate) url: String,
    /// `owner/name`, shown in lists across repositories.
    pub(crate) repository: String,
    pub(crate) number: i64,
    pub(crate) title: String,
    pub(crate) open: bool,
    pub(crate) state_label: String,
    pub(crate) meta: String,
    pub(crate) chips: Vec<Chip>,
    pub(crate) assignees: Vec<Person>,
    pub(crate) milestone: Option<String>,
    pub(crate) comments: i64,
    /// A checkbox for the bulk form of the list is shown.
    pub(crate) selectable: bool,
    pub(crate) pinned: bool,
    /// The due date in the viewer's language.
    pub(crate) due: Option<String>,
    pub(crate) overdue: bool,
}

/// The rows of a page and the stylesheet that colours their labels.
pub(crate) fn rows(items: &[DetailedIssue], now: cove_core::Timestamp) -> (Vec<Row>, Option<String>) {
    let css = label_css::stylesheet(
        items
            .iter()
            .flat_map(|item| item.labels.iter().map(|label| label.color.as_str())),
    );
    let rows = items
        .iter()
        .map(|item| {
            let issue = &item.listed.issue;
            let repository = &item.listed.repository;
            let open = issue.state == IssueState::Open;
            let by = issue
                .author
                .as_ref()
                .map_or_else(|| i18n::t("issues.ghost").into_owned(), |user| user.name.clone());
            let when = |time: cove_core::Timestamp| i18n::ago(time.as_unix_millis() / 1000);
            let meta = if open {
                i18n::tf2("issues.meta_opened", "when", &when(issue.created_at), "who", &by)
            } else {
                i18n::tf(
                    "issues.meta_closed",
                    "when",
                    &when(issue.closed_at.unwrap_or(issue.updated_at)),
                )
            };
            Row {
                url: format!(
                    "/{}/{}/issues/{}",
                    repository.owner, repository.name, issue.number
                ),
                repository: format!("{}/{}", repository.owner, repository.name),
                number: issue.number,
                title: issue.title.clone(),
                open,
                state_label: i18n::t(if open { "issues.open" } else { "issues.closed" }).into_owned(),
                meta,
                chips: item
                    .labels
                    .iter()
                    .map(|label| Chip {
                        name: label.name.clone(),
                        class: label_css::class(&label.color),
                    })
                    .collect(),
                assignees: item
                    .assignees
                    .iter()
                    .map(|user| Person {
                        name: user.name.clone(),
                    })
                    .collect(),
                milestone: item.milestone.clone(),
                comments: i64::try_from(issue.comment_count).unwrap_or(i64::MAX),
                selectable: false,
                pinned: issue.pin_position.is_some(),
                due: issue
                    .due_at
                    .map(|at| i18n::date(at.as_unix_millis().div_euclid(1000))),
                overdue: issue.is_overdue(now),
            }
        })
        .collect();
    (rows, css)
}
