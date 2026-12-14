//! The milestones of a repository (E10.12): `/{owner}/{repo}/milestones` (open or closed, with progress
//! bars), `/milestones/{id}` (one milestone with its issues) and, for writers, the forms to create, edit,
//! close, reopen and delete (deleting asks first on a page of its own). Everyone else only reads.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{self, CreateMilestone, IssueState, Milestone, MilestoneRef, UpdateMilestone};
use cove_core::{Ctx, Cursor, MilestoneId, PageRequest, Timestamp};
use serde::Deserialize;

use super::issue_list::{self, PAGE_SIZE, Params};
use super::label_css;
use super::repo_header::{self, FormErrors, RepoHeader, unprocessable};
use super::shell::Shell;
use crate::i18n::{self, Locale};
use crate::render;

const LIST_PAGE_SIZE: u32 = 25;
const MAX_BODY_BYTES: usize = 128 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/milestones", get(list).post(create))
        .route("/{owner}/{repo}/milestones/new", get(new_page))
        .route("/{owner}/{repo}/milestones/{id}", get(show))
        .route("/{owner}/{repo}/milestones/{id}/edit", get(edit_page).post(edit))
        .route("/{owner}/{repo}/milestones/{id}/toggle", post(toggle))
        .route(
            "/{owner}/{repo}/milestones/{id}/delete",
            get(delete_page).post(delete),
        )
}

fn reference(id: i64) -> MilestoneRef {
    MilestoneRef::Id(MilestoneId::new(id))
}

/// `2026-12-13` of a timestamp (for a date input).
fn iso_date(time: Timestamp) -> String {
    time.to_string().chars().take(10).collect()
}

fn date_text(time: Timestamp) -> String {
    i18n::date(time.as_unix_millis() / 1000)
}

struct MilestoneView {
    title: String,
    description: String,
    due: Option<String>,
    overdue: bool,
    is_open: bool,
    percent: String,
    open: i64,
    closed: i64,
    url: String,
    edit_url: String,
    delete_url: String,
    toggle_url: String,
    /// The time spent and estimated, when time tracking is on.
    time: Option<String>,
}

/// The time text of a milestone (`None` when tracking is off or nothing was tracked or estimated).
async fn time_text(ctx: &Ctx, viewer: &Viewer, header: &RepoHeader, id: i64) -> Option<String> {
    let totals = issues::milestone_time(ctx, viewer.actor(), header.repo_ref(), reference(id))
        .await
        .ok()?;
    if !totals.enabled || (totals.spent_seconds == 0 && totals.estimate_seconds == 0) {
        return None;
    }
    let spent = super::issue_planning::format_duration(totals.spent_seconds);
    Some(if totals.estimate_seconds > 0 {
        i18n::tf2(
            "planning.milestone_time",
            "spent",
            &spent,
            "estimate",
            &super::issue_planning::format_duration(totals.estimate_seconds),
        )
    } else {
        i18n::tf("planning.milestone_spent", "spent", &spent)
    })
}

fn view(header: &RepoHeader, milestone: &Milestone) -> MilestoneView {
    let id = milestone.id.get();
    MilestoneView {
        title: milestone.title.clone(),
        description: milestone.description.clone(),
        due: milestone.due_at.map(date_text),
        overdue: milestone.overdue,
        is_open: milestone.state == IssueState::Open,
        percent: milestone.progress_percent.to_string(),
        open: i64::try_from(milestone.open_issues).unwrap_or(i64::MAX),
        closed: i64::try_from(milestone.closed_issues).unwrap_or(i64::MAX),
        url: header.path(&format!("/milestones/{id}")),
        edit_url: header.path(&format!("/milestones/{id}/edit")),
        delete_url: header.path(&format!("/milestones/{id}/delete")),
        toggle_url: header.path(&format!("/milestones/{id}/toggle")),
        time: None,
    }
}

fn done_text(done: &str) -> Option<String> {
    matches!(done, "created" | "updated" | "deleted" | "closed" | "reopened")
        .then(|| i18n::t(&format!("milestones.done_{done}")).into_owned())
}

fn cursor_request(cursor: &str, limit: u32) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(limit),
        _ => PageRequest::first().with_limit(limit),
    }
}

// ---------------------------------------------------------------------------------------------------
// The list

#[derive(Default, Deserialize)]
struct ListQuery {
    #[serde(default)]
    state: String,
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    done: String,
}

#[derive(Template)]
#[template(path = "pages/milestones/index.html")]
struct IndexPage {
    shell: Shell,
    repo: RepoHeader,
    done: Option<String>,
    closed: bool,
    open_url: String,
    closed_url: String,
    new_url: String,
    milestones: Vec<MilestoneView>,
    next_url: Option<String>,
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let closed = query.state == "closed";
    let state = if closed {
        IssueState::Closed
    } else {
        IssueState::Open
    };
    let page = match issues::list_milestones(
        &ctx,
        viewer.actor(),
        header.repo_ref(),
        Some(state),
        cursor_request(&query.cursor, LIST_PAGE_SIZE),
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let base = header.path("/milestones");
    let next_url = page.next_cursor.map(|cursor| {
        let mut pairs = vec![("cursor", cursor.as_str())];
        if closed {
            pairs.push(("state", "closed"));
        }
        format!(
            "{base}?{}",
            serde_urlencoded::to_string(&pairs).unwrap_or_default()
        )
    });
    let mut milestones: Vec<MilestoneView> = page.items.iter().map(|m| view(&header, m)).collect();
    for (item, milestone) in milestones.iter_mut().zip(&page.items) {
        item.time = time_text(&ctx, &viewer, &header, milestone.id.get()).await;
    }
    render(&IndexPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        done: done_text(&query.done),
        closed,
        open_url: base.clone(),
        closed_url: format!("{base}?state=closed"),
        new_url: format!("{base}/new"),
        milestones,
        next_url,
        repo: header,
    })
}

// ---------------------------------------------------------------------------------------------------
// One milestone

#[derive(Template)]
#[template(path = "pages/milestones/show.html")]
struct ShowPage {
    shell: Shell,
    repo: RepoHeader,
    milestone: MilestoneView,
    description_html: String,
    css: Option<String>,
    done: Option<String>,
    general_error: Option<String>,
    closed: bool,
    open_url: String,
    closed_url: String,
    rows: Vec<issue_list::Row>,
    show_repo: bool,
    next_url: Option<String>,
}

async fn show(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, id)): Path<(String, String, i64)>,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let milestone = match issues::get_milestone(&ctx, viewer.actor(), header.repo_ref(), reference(id)).await
    {
        Ok(milestone) => milestone,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let done = Params::parse(raw.as_deref());
    let raw_done: Vec<(String, String)> =
        serde_urlencoded::from_str(raw.as_deref().unwrap_or("")).unwrap_or_default();
    let done_text = raw_done
        .iter()
        .find(|(key, _)| key == "done")
        .and_then(|(_, value)| done_text(value));
    let mut query = done.query(Some(header.repo_ref()));
    query.milestone = Some(milestone.title.clone());
    query.no_milestone = false;
    let mut found = issues::list_issues_detailed(
        &ctx,
        viewer.actor(),
        query.clone(),
        cursor_request(&done.cursor, PAGE_SIZE),
    )
    .await;
    if found.is_err() && !done.cursor.is_empty() {
        found =
            issues::list_issues_detailed(&ctx, viewer.actor(), query, cursor_request("", PAGE_SIZE)).await;
    }
    let page = match found {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let base = header.path(&format!("/milestones/{id}"));
    let (rows, css) = issue_list::rows(&page.items, ctx.now());
    render(&ShowPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        description_html: super::markup::render(
            Some(&format!("milestone:{}", milestone.id.get())),
            &milestone.description,
        )
        .html()
        .to_owned(),
        milestone: {
            let mut item = view(&header, &milestone);
            item.time = time_text(&ctx, &viewer, &header, id).await;
            item
        },
        css,
        done: done_text,
        general_error: None,
        closed: done.closed,
        open_url: done.href(&base, |p| p.closed = false),
        closed_url: done.href(&base, |p| p.closed = true),
        rows,
        show_repo: false,
        next_url: page
            .next_cursor
            .map(|cursor| done.href(&base, |p| p.cursor = cursor.as_str().to_owned())),
        repo: header,
    })
}

// ---------------------------------------------------------------------------------------------------
// Create and edit

struct MilestoneForm {
    id: &'static str,
    action: String,
    submit: String,
    cancel_url: String,
    title: String,
    due: String,
    description: String,
    errors: FormErrors,
}

#[derive(Default)]
struct Fields {
    title: String,
    due: String,
    description: String,
}

impl Fields {
    fn parse(raw: &[u8]) -> Option<Fields> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(raw).ok()?;
        let mut fields = Fields::default();
        for (key, value) in pairs {
            match key.as_str() {
                "title" => fields.title = value,
                "due" => fields.due = value,
                "description" => fields.description = value,
                _ => {}
            }
        }
        Some(fields)
    }

    /// The due date: the end of the given day (UTC); `Err` when it is no date.
    fn due_at(&self) -> Result<Option<Timestamp>, ()> {
        let due = self.due.trim();
        if due.is_empty() {
            return Ok(None);
        }
        format!("{due}T23:59:59Z")
            .parse::<Timestamp>()
            .map(Some)
            .map_err(|_| ())
    }
}

#[derive(Template)]
#[template(path = "pages/milestones/form.html")]
struct FormPage {
    shell: Shell,
    repo: RepoHeader,
    heading: String,
    form: MilestoneForm,
}

fn invalid_due(locale: Locale) -> FormErrors {
    FormErrors::from_error(
        locale,
        &cove_core::Error::invalid("due_at", cove_core::codes::INVALID),
        "title",
    )
}

async fn form_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    path: &str,
    edit: Option<i64>,
    fields: Fields,
    errors: FormErrors,
) -> Response {
    let (id, action, heading, submit) = match edit {
        Some(id) => (
            "edit-milestone-form",
            header.path(&format!("/milestones/{id}/edit")),
            i18n::t("milestones.edit").into_owned(),
            i18n::t("labels.save").into_owned(),
        ),
        None => (
            "new-milestone-form",
            header.path("/milestones"),
            i18n::t("milestones.new").into_owned(),
            i18n::t("milestones.create").into_owned(),
        ),
    };
    let refused = errors.any();
    let cancel_url = match edit {
        Some(id) => header.path(&format!("/milestones/{id}")),
        None => header.path("/milestones"),
    };
    unprocessable(
        render(&FormPage {
            shell: Shell::new(ctx, viewer, path, "").await,
            form: MilestoneForm {
                id,
                action,
                submit,
                cancel_url,
                title: fields.title,
                due: fields.due,
                description: fields.description,
                errors,
            },
            heading,
            repo: header,
        }),
        refused,
    )
}

async fn new_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    let path = format!("/{owner}/{name}/milestones/new");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    form_view(
        &ctx,
        user.viewer(),
        header,
        &path,
        None,
        Fields::default(),
        FormErrors::default(),
    )
    .await
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let locale = Locale::for_request(&headers);
    let path = format!("/{owner}/{name}/milestones/new");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let Ok(due_at) = fields.due_at() else {
        return form_view(
            &ctx,
            user.viewer(),
            header,
            &path,
            None,
            fields,
            invalid_due(locale),
        )
        .await;
    };
    let result = issues::create_milestone(
        &ctx,
        user.actor(),
        CreateMilestone {
            repo: header.repo_ref(),
            title: fields.title.clone(),
            description: fields.description.clone(),
            due_at,
        },
    )
    .await;
    match result {
        Ok(milestone) => {
            Redirect::to(&header.path(&format!("/milestones/{}?done=created", milestone.id.get())))
                .into_response()
        }
        Err(cove_core::Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(cove_core::Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(locale, &error, "title");
            form_view(&ctx, user.viewer(), header, &path, None, fields, errors).await
        }
    }
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/milestones/{id}/edit");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let milestone = match issues::get_milestone(&ctx, user.actor(), header.repo_ref(), reference(id)).await {
        Ok(milestone) => milestone,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let fields = Fields {
        title: milestone.title,
        due: milestone.due_at.map(iso_date).unwrap_or_default(),
        description: milestone.description,
    };
    form_view(
        &ctx,
        user.viewer(),
        header,
        &path,
        Some(id),
        fields,
        FormErrors::default(),
    )
    .await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let locale = Locale::for_request(&headers);
    let path = format!("/{owner}/{name}/milestones/{id}/edit");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let Ok(due_at) = fields.due_at() else {
        return form_view(
            &ctx,
            user.viewer(),
            header,
            &path,
            Some(id),
            fields,
            invalid_due(locale),
        )
        .await;
    };
    let result = issues::update_milestone(
        &ctx,
        user.actor(),
        UpdateMilestone {
            repo: header.repo_ref(),
            milestone: reference(id),
            title: Some(fields.title.clone()),
            description: Some(fields.description.clone()),
            due_at,
            clear_due_at: due_at.is_none(),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&header.path(&format!("/milestones/{id}?done=updated"))).into_response(),
        Err(cove_core::Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(cove_core::Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(locale, &error, "title");
            form_view(&ctx, user.viewer(), header, &path, Some(id), fields, errors).await
        }
    }
}

/// Closes an open milestone, reopens a closed one.
async fn toggle(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/milestones/{id}/toggle");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let current = match issues::get_milestone(&ctx, user.actor(), header.repo_ref(), reference(id)).await {
        Ok(current) => current,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let (result, done) = if current.state == IssueState::Open {
        (
            issues::close_milestone(&ctx, user.actor(), header.repo_ref(), reference(id)).await,
            "closed",
        )
    } else {
        (
            issues::reopen_milestone(&ctx, user.actor(), header.repo_ref(), reference(id)).await,
            "reopened",
        )
    };
    match result {
        Ok(_) => Redirect::to(&header.path(&format!("/milestones/{id}?done={done}"))).into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete

#[derive(Template)]
#[template(path = "pages/issues/confirm.html")]
struct ConfirmPage {
    shell: Shell,
    repo: RepoHeader,
    css: Option<String>,
    heading: String,
    text: String,
    chip: Option<issue_list::Chip>,
    action: String,
    cancel_url: String,
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/milestones/{id}/delete");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let milestone = match issues::get_milestone(&ctx, user.actor(), header.repo_ref(), reference(id)).await {
        Ok(milestone) => milestone,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let used = i64::try_from(milestone.open_issues + milestone.closed_issues).unwrap_or(i64::MAX);
    render(&ConfirmPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        css: label_css::stylesheet([]),
        heading: i18n::tf("milestones.delete_heading", "title", &milestone.title),
        text: i18n::tn("milestones.delete_text", used),
        chip: None,
        action: path,
        cancel_url: header.path(&format!("/milestones/{id}")),
        repo: header,
    })
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/milestones/{id}/delete");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "milestones", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    match issues::delete_milestone(&ctx, user.actor(), header.repo_ref(), reference(id)).await {
        Ok(()) => Redirect::to(&header.path("/milestones?done=deleted")).into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}
