//! The issues of a repository (E10.10): the list `/{owner}/{repo}/issues` with open/closed tabs and
//! counters, filters, sort, text search and cursor pages (every filter in the URL, see `issue_list`), and
//! the form `/{owner}/{repo}/issues/new`, which creates an issue (and, for writers, sets labels, milestone
//! and assignees) through the services and leads to the issue's URL. The page of one issue comes with the
//! Markdown work of this milestone.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{self, AssigneeChange, CreateIssue, IssueRef, LabelRef, MilestoneRef};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error, PageRequest};

use super::issue_list::{self, NO_MILESTONE, NO_PROJECT, OPTIONS_MAX, PAGE_SIZE, Params, SortOption};
use super::issue_templates::{self, Opened};
use super::label_css;
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n;
use crate::render;

const MAX_BODY_BYTES: usize = 256 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/issues", get(list))
        .route("/{owner}/{repo}/issues/new", get(new_page).post(create))
}

pub(crate) struct LabelOption {
    pub(crate) name: String,
    /// The form value: the name in the filter and the new-issue form, `r<id>` or `o<id>` (repository or
    /// organization label) in the sidebar of an issue.
    pub(crate) value: String,
    /// A label of the organization that owns the repository (E10.21).
    pub(crate) org: bool,
    pub(crate) class: String,
    pub(crate) checked: bool,
}

/// A project of the repository as a filter or bulk option.
pub(crate) struct ProjectOption {
    pub(crate) id: i64,
    pub(crate) title: String,
    pub(crate) selected: bool,
}

/// The repository's projects as options; empty when none or not readable.
async fn project_options(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    selected: &str,
) -> Vec<ProjectOption> {
    cove_core::projects::list_projects(
        ctx,
        viewer.actor(),
        cove_core::projects::ProjectOwner::Repository(header.repo_ref()),
        None,
        None,
        PageRequest::first().with_limit(OPTIONS_MAX),
    )
    .await
    .map(|page| {
        page.items
            .into_iter()
            .map(|project| ProjectOption {
                id: project.id.get(),
                selected: selected == project.id.get().to_string(),
                title: project.title,
            })
            .collect()
    })
    .unwrap_or_default()
}

pub(crate) struct MilestoneOption {
    pub(crate) title: String,
    pub(crate) selected: bool,
}

/// The labels of a repository as filter or form options, and the stylesheet of their colours.
pub(crate) async fn label_options(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    checked: &[String],
) -> (Vec<LabelOption>, Option<String>) {
    let page = issues::list_labels(
        ctx,
        viewer.actor(),
        header.repo_ref(),
        PageRequest::first().with_limit(OPTIONS_MAX),
    )
    .await
    .map(|page| page.items)
    .unwrap_or_default();
    let css = label_css::stylesheet(page.iter().map(|label| label.color.as_str()));
    // By name: a repository label and an organization label of the same name stand once.
    let mut seen = std::collections::BTreeSet::new();
    let options = page
        .into_iter()
        .filter(|label| seen.insert(label.name.to_lowercase()))
        .map(|label| LabelOption {
            checked: checked.iter().any(|name| name.eq_ignore_ascii_case(&label.name)),
            class: label_css::class(&label.color),
            value: label.name.clone(),
            org: label.origin == issues::LabelOrigin::Organization,
            name: label.name,
        })
        .collect();
    (options, css)
}

/// The milestones of a repository as options (open ones first is not needed: creation order).
pub(crate) async fn milestone_options(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    selected: &str,
    only_open: bool,
) -> Vec<MilestoneOption> {
    let state = only_open.then_some(issues::IssueState::Open);
    issues::list_milestones(
        ctx,
        viewer.actor(),
        header.repo_ref(),
        state,
        PageRequest::first().with_limit(OPTIONS_MAX),
    )
    .await
    .map(|page| page.items)
    .unwrap_or_default()
    .into_iter()
    .map(|milestone| MilestoneOption {
        selected: milestone.title.eq_ignore_ascii_case(selected),
        title: milestone.title,
    })
    .collect()
}

// ---------------------------------------------------------------------------------------------------
// The list

/// A pinned issue shown above the list.
struct PinnedRow {
    url: String,
    number: i64,
    title: String,
    open: bool,
}

#[derive(Template)]
#[template(path = "pages/issues/list.html")]
struct ListPage {
    shell: Shell,
    repo: RepoHeader,
    signed_in: bool,
    p: Params,
    base: String,
    rows: Vec<issue_list::Row>,
    pinned: Vec<PinnedRow>,
    show_repo: bool,
    css: Option<String>,
    open_count: u64,
    closed_count: u64,
    open_url: String,
    closed_url: String,
    new_url: String,
    clear_url: String,
    filtered: bool,
    label_opts: Vec<LabelOption>,
    milestone_opts: Vec<MilestoneOption>,
    no_milestone_selected: bool,
    project_opts: Vec<ProjectOption>,
    no_project_selected: bool,
    sorts: Vec<SortOption>,
    next_url: Option<String>,
    first_url: Option<String>,
    can_bulk: bool,
    bulk_notice: Option<BulkNotice>,
}

/// The result of a bulk change, shown above the list.
struct BulkNotice {
    ok: bool,
    text: String,
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let p = Params::parse(raw.as_deref());
    let query = p.query(Some(header.repo_ref()));
    let request = |cursor: &str| match cursor.parse::<cove_core::Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let mut found =
        issues::list_issues_detailed(&ctx, viewer.actor(), query.clone(), request(&p.cursor)).await;
    let mut p = p;
    if matches!(found, Err(Error::Invalid { .. })) && !p.cursor.is_empty() {
        // A cursor that is not (or no longer) valid: the first page.
        p.cursor.clear();
        found = issues::list_issues_detailed(&ctx, viewer.actor(), query.clone(), request("")).await;
    }
    let page = match found {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let counts = match issues::count_issues(&ctx, viewer.actor(), query).await {
        Ok(counts) => counts,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let base = header.path("/issues");
    let (mut rows, rows_css) = issue_list::rows(&page.items, ctx.now());
    let can_bulk = viewer.is_signed_in() && header.can_write && !header.archived;
    if can_bulk {
        for row in &mut rows {
            row.selectable = true;
        }
    }
    let notice_pairs: Vec<(String, String)> =
        serde_urlencoded::from_str(raw.as_deref().unwrap_or("")).unwrap_or_default();
    let bulk_notice =
        super::issue_planning::bulk_notice(&notice_pairs).map(|(ok, text)| BulkNotice { ok, text });
    let (label_opts, labels_css) = label_options(&ctx, &viewer, &header, &p.labels).await;
    let milestone_opts = milestone_options(&ctx, &viewer, &header, &p.milestone, false).await;
    let project_opts = project_options(&ctx, &viewer, &header, &p.project).await;
    let css = merge_css(rows_css, labels_css);
    // The pinned issues stand above the first page of the unfiltered open list (E10.16).
    let pinned: Vec<PinnedRow> = if !p.closed && !p.filtered() && p.cursor.is_empty() {
        issues::list_pinned_issues(&ctx, viewer.actor(), header.repo_ref())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|issue| PinnedRow {
                url: header.path(&format!("/issues/{}", issue.number)),
                number: issue.number,
                title: issue.title,
                open: issue.state == issues::IssueState::Open,
            })
            .collect()
    } else {
        Vec::new()
    };
    let shell = Shell::new(&ctx, &viewer, &path, "").await;
    render(&ListPage {
        pinned,
        signed_in: shell.user.is_some(),
        shell,
        repo: header,
        rows,
        show_repo: false,
        css,
        open_count: counts.open,
        closed_count: counts.closed,
        open_url: p.href(&base, |q| q.closed = false),
        closed_url: p.href(&base, |q| q.closed = true),
        new_url: format!("{base}/new/choose"),
        clear_url: if p.closed {
            format!("{base}?state=closed")
        } else {
            base.clone()
        },
        filtered: p.filtered(),
        no_milestone_selected: p.milestone == NO_MILESTONE,
        label_opts,
        milestone_opts,
        project_opts,
        no_project_selected: p.project == NO_PROJECT,
        sorts: p.sort_options(),
        next_url: page
            .next_cursor
            .map(|cursor| p.href(&base, |q| q.cursor = cursor.as_str().to_owned())),
        first_url: (!p.cursor.is_empty()).then(|| p.href(&base, |_| {})),
        can_bulk,
        bulk_notice,
        base,
        p,
    })
}

/// One stylesheet for the colours of the rows and of the filter options: the filter's colours are
/// requested together with the rows' (a single `/-/labels.css` link).
pub(crate) fn merge_css(rows_css: Option<String>, options_css: Option<String>) -> Option<String> {
    let colours = |css: &Option<String>| -> Vec<String> {
        css.as_deref()
            .and_then(|link| link.split_once('?'))
            .map(|(_, query)| {
                query
                    .split('&')
                    .filter_map(|pair| pair.strip_prefix("c="))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut all = colours(&rows_css);
    all.extend(colours(&options_css));
    label_css::stylesheet(all.iter().map(String::as_str))
}

// ---------------------------------------------------------------------------------------------------
// The new issue form

#[derive(Default)]
struct Errors {
    title: Option<String>,
    body: Option<String>,
    assignees: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/issues/new.html")]
struct NewPage {
    shell: Shell,
    repo: RepoHeader,
    css: Option<String>,
    action: String,
    repo_path: String,
    cancel_url: String,
    title: String,
    body: String,
    assignees: String,
    label_opts: Vec<LabelOption>,
    milestone_opts: Vec<MilestoneOption>,
    errors: Errors,
    general_error: Option<String>,
}

#[derive(Default)]
struct NewForm {
    title: String,
    body: String,
    labels: Vec<String>,
    milestone: String,
    assignees: String,
    attachments: String,
}

impl NewForm {
    fn parse(raw: &[u8]) -> Option<NewForm> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(raw).ok()?;
        let mut form = NewForm::default();
        for (key, value) in pairs {
            match key.as_str() {
                "title" => form.title = value,
                "body" => form.body = value,
                "label" => form.labels.push(value),
                "milestone" => form.milestone = value,
                "assignees" => form.assignees = value,
                "attachments" => form.attachments = value,
                _ => {}
            }
        }
        Some(form)
    }
}

async fn new_view(
    ctx: &Ctx,
    user: &SignedInUser,
    header: RepoHeader,
    path: &str,
    form: NewForm,
    errors: Errors,
    general_error: Option<String>,
) -> Response {
    let viewer = user.viewer();
    let (label_opts, css) = if header.can_write {
        label_options(ctx, viewer, &header, &form.labels).await
    } else {
        (Vec::new(), None)
    };
    let milestone_opts = if header.can_write {
        milestone_options(ctx, viewer, &header, &form.milestone, true).await
    } else {
        Vec::new()
    };
    let failed = errors.title.is_some()
        || errors.body.is_some()
        || errors.assignees.is_some()
        || general_error.is_some();
    let response = render(&NewPage {
        shell: Shell::new(ctx, viewer, path, "").await,
        action: header.path("/issues/new"),
        repo_path: format!("{}/{}", header.owner, header.name),
        cancel_url: header.path("/issues"),
        repo: header,
        css,
        title: form.title,
        body: form.body,
        assignees: form.assignees,
        label_opts,
        milestone_opts,
        errors,
        general_error,
    });
    if failed {
        let mut response = response;
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        response
    } else {
        response
    }
}

async fn new_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    // The unit may be switched off: the list answers "not found" for that, so ask it.
    if let Err(error) = issues::list_issues(
        &ctx,
        user.actor(),
        {
            let mut query = issues::IssueQuery::default();
            query.repo = Some(header.repo_ref());
            query
        },
        PageRequest::first().with_limit(1),
    )
    .await
    {
        return repo_header::failure(&error, &path);
    }
    // `?template=` (E10.14): a Markdown template pre-fills the form, a YAML form has a page of its own.
    let form = match issue_templates::open(&ctx, &user, &header, &path, raw.as_deref()).await {
        Opened::Blank => NewForm::default(),
        Opened::Prefill(prefill) => NewForm {
            title: prefill.title,
            body: prefill.body,
            labels: prefill.labels,
            milestone: String::new(),
            assignees: prefill.assignees,
            attachments: String::new(),
        },
        Opened::Page(response) => return response,
    };
    new_view(&ctx, &user, header, &path, form, Errors::default(), None).await
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    // A YAML issue form (E10.14) has its own fields.
    if let Some(response) = issue_templates::submit(&ctx, &user, &owner, &name, &body).await {
        return response;
    }
    let Some(form) = NewForm::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let locale = crate::i18n::current();
    let path = format!("/{owner}/{name}/issues/new");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let created = issues::create_issue(
        &ctx,
        user.actor(),
        CreateIssue {
            repo: header.repo_ref(),
            title: form.title.clone(),
            body: form.body.clone(),
        },
    )
    .await;
    let mut errors = Errors::default();
    let mut general = None;
    match created {
        Ok(issue) => {
            let reference = IssueRef::new(header.repo_ref(), issue.number);
            super::attachments::attach_from_form(
                &ctx,
                user.actor(),
                reference.clone(),
                None,
                &form.attachments,
            )
            .await;
            // Writers may also organize the new issue; a failure here leaves the issue as it is.
            if header.can_write {
                organize(&ctx, &user, &reference, &form).await;
            }
            return Redirect::to(&format!(
                "/{}/{}/issues/{}",
                header.owner, header.name, issue.number
            ))
            .into_response();
        }
        Err(Error::Invalid { fields }) => {
            for field in fields {
                let text = Some(i18n::error_text(locale, field.code));
                match field.field.as_ref() {
                    "title" => errors.title = text,
                    "body" => errors.body = text,
                    _ => general = text,
                }
            }
        }
        Err(Error::NotFound) => return StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => return StatusCode::FORBIDDEN.into_response(),
        Err(other) => general = Some(i18n::error_message(locale, &other)),
    }
    new_view(&ctx, &user, header, &path, form, errors, general).await
}

/// Labels, milestone and assignees of a just opened issue; each failure is logged and skipped.
async fn organize(ctx: &Ctx, user: &SignedInUser, issue: &IssueRef, form: &NewForm) {
    for label in &form.labels {
        let result =
            issues::add_issue_label(ctx, user.actor(), issue.clone(), LabelRef::Name(label.clone())).await;
        if let Err(error) = result {
            tracing::warn!(%error, "a label of a new issue could not be set");
        }
    }
    let milestone = form.milestone.trim();
    if !milestone.is_empty() {
        let result = issues::set_issue_milestone(
            ctx,
            user.actor(),
            issue.clone(),
            Some(MilestoneRef::Title(milestone.to_owned())),
        )
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "the milestone of a new issue could not be set");
        }
    }
    for assignee in form.assignees.split([',', ' ']).filter(|name| !name.is_empty()) {
        let change = AssigneeChange {
            issue: issue.clone(),
            user: UserRef::Name(assignee.to_owned()),
        };
        if let Err(error) = issues::add_assignee(ctx, user.actor(), change).await {
            tracing::warn!(%error, "an assignee of a new issue could not be set");
        }
    }
}
