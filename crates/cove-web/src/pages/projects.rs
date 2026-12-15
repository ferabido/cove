//! Projects and their boards (E21.3). Three owners share one set of pages: a repository
//! (`/{owner}/{repo}/projects`), an organization (`/org/{name}/projects`) and a user
//! (`/{user}/-/projects`; `-` is no repository name, so the pattern never collides with a repository).
//! The list has open and closed tabs and, for whoever may change, the forms to create, edit, close, reopen
//! and delete (deleting asks first on a page of its own). The board page shows the columns with their cards;
//! every change on it is a plain `POST` form that redirects back to the board, so it works without
//! JavaScript. `js/board.js` adds drag and drop with pointer and keyboard on top: it calls the move
//! endpoint with the neighbours and the version of the board it holds and reconciles with the answer.
//! The page only hides controls; the services decide.

use std::collections::HashMap;

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, OriginalUri, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{IssueKind, IssueRef, IssueState};
use cove_core::projects::{
    self, AddCard, AddColumn, Card, CardRef, CreateProject, MoveCard, MoveColumn, Project, ProjectOwner,
    ProjectScope, Slot, Template as ProjectTemplate, UpdateColumn, UpdateProject,
};
use cove_core::repos::RepoRef;
use cove_core::users::UserRef;
use cove_core::{Ctx, Cursor, Error, PageRequest, ProjectCardId, ProjectColumnId, ProjectId};
use serde::Deserialize;

use super::label_css;
use super::repo_header::{self, FormErrors, RepoHeader, unprocessable};
use super::shell::Shell;
use crate::i18n::{self, Locale};
use crate::render;

const LIST_PAGE_SIZE: u32 = 25;
const BOARD_CARDS: u32 = 100;
const MAX_BODY_BYTES: usize = 128 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    let mut router = Router::new();
    for prefix in [
        "/{owner}/{repo}/projects",
        "/org/{name}/projects",
        "/{owner}/-/projects",
    ] {
        let at = |rest: &str| format!("{prefix}{rest}");
        router = router
            .route(&at(""), get(list).post(create))
            .route(&at("/new"), get(new_page))
            .route(&at("/{id}"), get(show))
            .route(&at("/{id}/edit"), get(edit_page).post(edit))
            .route(&at("/{id}/toggle"), post(toggle))
            .route(&at("/{id}/delete"), get(delete_page).post(delete))
            .route(&at("/{id}/columns"), post(column_add))
            .route(&at("/{id}/columns/{column}/edit"), post(column_edit))
            .route(&at("/{id}/columns/{column}/move"), post(column_move))
            .route(
                &at("/{id}/columns/{column}/delete"),
                get(column_delete_page).post(column_delete),
            )
            .route(&at("/{id}/cards"), post(card_add))
            .route(&at("/{id}/cards/{card}/move"), post(card_move))
            .route(&at("/{id}/cards/{card}/remove"), post(card_remove));
    }
    router
}

// ---------------------------------------------------------------------------------------------------
// Which owner a URL names

#[derive(Clone)]
enum Target {
    Repo(String, String),
    Org(String),
    User(String),
}

impl Target {
    /// The URL of the project list.
    fn base(&self) -> String {
        match self {
            Target::Repo(owner, name) => format!("/{owner}/{name}/projects"),
            Target::Org(name) => format!("/org/{name}/projects"),
            Target::User(name) => format!("/{name}/-/projects"),
        }
    }

    fn owner(&self) -> ProjectOwner {
        match self {
            Target::Repo(owner, name) => ProjectOwner::Repository(RepoRef::name(owner.clone(), name.clone())),
            Target::Org(name) => ProjectOwner::Organization(cove_core::orgs::OrgRef::Name(name.clone())),
            Target::User(name) => ProjectOwner::User(UserRef::Name(name.clone())),
        }
    }

    /// Whether `project` belongs to what the URL names.
    fn matches(&self, project: &Project) -> bool {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        match self {
            Target::Repo(owner, name) => {
                project.scope == ProjectScope::Repository
                    && same(&project.owner_name, owner)
                    && project.repository.as_ref().is_some_and(|r| same(&r.name, name))
            }
            Target::Org(name) => {
                project.scope == ProjectScope::Organization && same(&project.owner_name, name)
            }
            Target::User(name) => project.scope == ProjectScope::User && same(&project.owner_name, name),
        }
    }
}

/// The path parameters of every route: the owner and the numbers.
struct Req {
    target: Target,
    id: i64,
    column: i64,
    card: i64,
}

impl<S: Send + Sync> FromRequestParts<S> for Req {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, StatusCode> {
        let Path(map) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| StatusCode::NOT_FOUND)?;
        let target = match (map.get("name"), map.get("owner"), map.get("repo")) {
            (Some(name), _, _) => Target::Org(name.clone()),
            (None, Some(owner), Some(repo)) => Target::Repo(owner.clone(), repo.clone()),
            (None, Some(owner), None) => Target::User(owner.clone()),
            _ => return Err(StatusCode::NOT_FOUND),
        };
        let number = |key: &str| map.get(key).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        Ok(Req {
            target,
            id: number("id"),
            column: number("column"),
            card: number("card"),
        })
    }
}

/// What a page knows of the owner: the repository header, the heading and whether the viewer changes.
struct Scope {
    target: Target,
    repo: Option<RepoHeader>,
    label: String,
    can_write: bool,
}

async fn scope(ctx: &Ctx, viewer: &Viewer, target: &Target, path: &str) -> Result<Scope, Response> {
    match target {
        Target::Repo(owner, name) => {
            let header = repo_header::load(ctx, viewer, owner, name, "projects", path).await?;
            Ok(Scope {
                target: target.clone(),
                label: format!("{}/{}", header.owner, header.name),
                can_write: header.can_write,
                repo: Some(header),
            })
        }
        Target::Org(name) | Target::User(name) => {
            let can_write = projects::can_change(ctx, viewer.actor(), &target.owner())
                .await
                .map_err(|error| repo_header::failure(&error, path))?;
            Ok(Scope {
                target: target.clone(),
                label: name.clone(),
                can_write: can_write && viewer.is_signed_in(),
                repo: None,
            })
        }
    }
}

async fn project_of(
    ctx: &Ctx,
    viewer: &Viewer,
    scope: &Scope,
    id: i64,
    path: &str,
) -> Result<Project, Response> {
    let project = projects::get_project(ctx, viewer.actor(), ProjectId::new(id))
        .await
        .map_err(|error| repo_header::failure(&error, path))?;
    if scope.target.matches(&project) {
        Ok(project)
    } else {
        Err(StatusCode::NOT_FOUND.into_response())
    }
}

fn path_of(uri: &axum::http::Uri) -> String {
    uri.path_and_query().map_or("/", |p| p.as_str()).to_owned()
}

fn cursor_request(cursor: &str, limit: u32) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(limit),
        _ => PageRequest::first().with_limit(limit),
    }
}

/// A parsed `application/x-www-form-urlencoded` body.
struct Form(Vec<(String, String)>);

impl Form {
    fn parse(raw: &[u8]) -> Option<Form> {
        (raw.len() <= MAX_BODY_BYTES)
            .then(|| serde_urlencoded::from_bytes(raw).ok().map(Form))
            .flatten()
    }

    fn get(&self, key: &str) -> &str {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map_or("", |(_, value)| value.as_str())
    }

    /// A positive number; `None` when absent or not one.
    fn id(&self, key: &str) -> Option<i64> {
        self.get(key).trim().parse::<i64>().ok().filter(|n| *n > 0)
    }
}

/// The text of the code a refused change redirects with.
fn notice_code(error: &Error) -> &str {
    match error {
        Error::Conflict { code } => code,
        Error::Invalid { fields } if fields.len() == 1 => fields[0].code,
        other => other.code(),
    }
}

struct ProjectView {
    id: i64,
    title: String,
    description: String,
    is_open: bool,
    open: i64,
    closed: i64,
    url: String,
    edit_url: String,
    toggle_url: String,
    delete_url: String,
}

fn view(base: &str, project: &Project) -> ProjectView {
    let id = project.id.get();
    ProjectView {
        id,
        title: project.title.clone(),
        description: project.description.clone(),
        is_open: project.state == IssueState::Open,
        open: i64::try_from(project.open_issues).unwrap_or(i64::MAX),
        closed: i64::try_from(project.closed_issues).unwrap_or(i64::MAX),
        url: format!("{base}/{id}"),
        edit_url: format!("{base}/{id}/edit"),
        toggle_url: format!("{base}/{id}/toggle"),
        delete_url: format!("{base}/{id}/delete"),
    }
}

fn done_text(done: &str) -> Option<String> {
    matches!(done, "created" | "updated" | "deleted" | "closed" | "reopened")
        .then(|| i18n::t(&format!("projects.done_{done}")).into_owned())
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
    #[serde(default)]
    q: String,
}

#[derive(Template)]
#[template(path = "pages/projects/index.html")]
struct IndexPage {
    shell: Shell,
    repo: Option<RepoHeader>,
    label: String,
    can_write: bool,
    done: Option<String>,
    closed: bool,
    q: String,
    open_url: String,
    closed_url: String,
    new_url: String,
    list_url: String,
    projects: Vec<ProjectView>,
    next_url: Option<String>,
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    req: Req,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = path_of(&uri);
    let scope = match scope(&ctx, &viewer, &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let closed = query.state == "closed";
    let page = match projects::list_projects(
        &ctx,
        viewer.actor(),
        req.target.owner(),
        Some(if closed {
            IssueState::Closed
        } else {
            IssueState::Open
        }),
        Some(query.q.as_str()),
        cursor_request(&query.cursor, LIST_PAGE_SIZE),
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let base = req.target.base();
    let with = |extra: &[(&str, &str)]| {
        let mut pairs: Vec<(&str, &str)> = extra.to_vec();
        if !query.q.is_empty() {
            pairs.push(("q", &query.q));
        }
        if pairs.is_empty() {
            base.clone()
        } else {
            format!(
                "{base}?{}",
                serde_urlencoded::to_string(&pairs).unwrap_or_default()
            )
        }
    };
    let next_url = page.next_cursor.as_ref().map(|cursor| {
        let mut extra = vec![("cursor", cursor.as_str())];
        if closed {
            extra.push(("state", "closed"));
        }
        with(&extra)
    });
    render(&IndexPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        label: scope.label.clone(),
        can_write: scope.can_write,
        done: done_text(&query.done),
        closed,
        q: query.q.clone(),
        open_url: with(&[]),
        closed_url: with(&[("state", "closed")]),
        new_url: format!("{base}/new"),
        list_url: base.clone(),
        projects: page.items.iter().map(|p| view(&base, p)).collect(),
        next_url,
        repo: scope.repo,
    })
}

// ---------------------------------------------------------------------------------------------------
// Create and edit

struct ProjectForm {
    id: &'static str,
    action: String,
    submit: String,
    cancel_url: String,
    title: String,
    description: String,
    template: String,
    /// The template can be chosen (new project only).
    choose_template: bool,
    errors: FormErrors,
}

#[derive(Template)]
#[template(path = "pages/projects/form.html")]
struct FormPage {
    shell: Shell,
    repo: Option<RepoHeader>,
    label: String,
    heading: String,
    form: ProjectForm,
}

#[derive(Default)]
struct Fields {
    title: String,
    description: String,
    template: String,
}

impl Fields {
    fn parse(raw: &[u8]) -> Option<Fields> {
        let form = Form::parse(raw)?;
        Some(Fields {
            title: form.get("title").to_owned(),
            description: form.get("description").to_owned(),
            template: form.get("template").to_owned(),
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn form_view(
    ctx: &Ctx,
    viewer: &Viewer,
    scope: Scope,
    path: &str,
    edit: Option<i64>,
    fields: Fields,
    errors: FormErrors,
) -> Response {
    let base = scope.target.base();
    let (id, action, heading, submit, cancel_url) = match edit {
        Some(id) => (
            "edit-project-form",
            format!("{base}/{id}/edit"),
            i18n::t("projects.edit").into_owned(),
            i18n::t("labels.save").into_owned(),
            format!("{base}/{id}"),
        ),
        None => (
            "new-project-form",
            base.clone(),
            i18n::t("projects.new").into_owned(),
            i18n::t("projects.create").into_owned(),
            base.clone(),
        ),
    };
    let refused = errors.any();
    unprocessable(
        render(&FormPage {
            shell: Shell::new(ctx, viewer, path, "").await,
            label: scope.label,
            heading,
            form: ProjectForm {
                id,
                action,
                submit,
                cancel_url,
                title: fields.title,
                description: fields.description,
                template: if fields.template.is_empty() {
                    "basic_kanban".to_owned()
                } else {
                    fields.template
                },
                choose_template: edit.is_none(),
                errors,
            },
            repo: scope.repo,
        }),
        refused,
    )
}

async fn new_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    req: Req,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = path_of(&uri);
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if !scope.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    form_view(
        &ctx,
        user.viewer(),
        scope,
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
    req: Req,
    body: Bytes,
) -> Response {
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("{}/new", req.target.base());
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let template = match fields.template.as_str() {
        "none" => ProjectTemplate::None,
        _ => ProjectTemplate::BasicKanban,
    };
    let result = projects::create_project(
        &ctx,
        user.actor(),
        CreateProject {
            owner: req.target.owner(),
            title: fields.title.clone(),
            description: fields.description.clone(),
            template,
        },
    )
    .await;
    match result {
        Ok(project) => Redirect::to(&format!(
            "{}/{}?done=created",
            req.target.base(),
            project.id.get()
        ))
        .into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(Locale::for_request(&headers), &error, "title");
            form_view(&ctx, user.viewer(), scope, &path, None, fields, errors).await
        }
    }
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    req: Req,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = path_of(&uri);
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if !scope.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let project = match project_of(&ctx, user.viewer(), &scope, req.id, &path).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let fields = Fields {
        title: project.title,
        description: project.description,
        template: String::new(),
    };
    form_view(
        &ctx,
        user.viewer(),
        scope,
        &path,
        Some(req.id),
        fields,
        FormErrors::default(),
    )
    .await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    req: Req,
    body: Bytes,
) -> Response {
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let base = req.target.base();
    let path = format!("{base}/{}/edit", req.id);
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if let Err(response) = project_of(&ctx, user.viewer(), &scope, req.id, &path).await {
        return response;
    }
    let result = projects::update_project(
        &ctx,
        user.actor(),
        UpdateProject {
            project: ProjectId::new(req.id),
            title: Some(fields.title.clone()),
            description: Some(fields.description.clone()),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("{base}/{}?done=updated", req.id)).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(Locale::for_request(&headers), &error, "title");
            form_view(&ctx, user.viewer(), scope, &path, Some(req.id), fields, errors).await
        }
    }
}

/// Closes an open project, reopens a closed one; then back to the list or the board (`back=board`).
async fn toggle(State(ctx): State<Ctx>, user: SignedInUser, req: Req, body: Bytes) -> Response {
    let base = req.target.base();
    let path = format!("{base}/{}/toggle", req.id);
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let project = match project_of(&ctx, user.viewer(), &scope, req.id, &path).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let id = ProjectId::new(req.id);
    let (result, done) = if project.state == IssueState::Open {
        (projects::close_project(&ctx, user.actor(), id).await, "closed")
    } else {
        (projects::reopen_project(&ctx, user.actor(), id).await, "reopened")
    };
    match result {
        Ok(_) => {
            let to_board = Form::parse(&body).is_some_and(|form| form.get("back") == "board");
            if to_board {
                Redirect::to(&format!("{base}/{}?done={done}", req.id)).into_response()
            } else {
                let tab = if done == "closed" { "" } else { "&state=closed" };
                Redirect::to(&format!("{base}?done={done}{tab}")).into_response()
            }
        }
        Err(error) => repo_header::failure(&error, &path),
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete (a project, a column)

#[derive(Template)]
#[template(path = "pages/projects/confirm.html")]
struct ConfirmPage {
    shell: Shell,
    repo: Option<RepoHeader>,
    label: String,
    heading: String,
    text: String,
    action: String,
    cancel_url: String,
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    req: Req,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = path_of(&uri);
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if !scope.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let project = match project_of(&ctx, user.viewer(), &scope, req.id, &path).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let cards = i64::try_from(project.open_issues + project.closed_issues).unwrap_or(i64::MAX);
    render(&ConfirmPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        label: scope.label,
        heading: i18n::tf("projects.delete_heading", "title", &project.title),
        text: i18n::tn("projects.delete_text", cards),
        action: path.clone(),
        cancel_url: format!("{}/{}", req.target.base(), req.id),
        repo: scope.repo,
    })
}

async fn delete(State(ctx): State<Ctx>, user: SignedInUser, req: Req) -> Response {
    let base = req.target.base();
    let path = format!("{base}/{}/delete", req.id);
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if let Err(response) = project_of(&ctx, user.viewer(), &scope, req.id, &path).await {
        return response;
    }
    match projects::delete_project(&ctx, user.actor(), ProjectId::new(req.id)).await {
        Ok(()) => Redirect::to(&format!("{base}?done=deleted")).into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}

async fn column_delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    req: Req,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = path_of(&uri);
    let scope = match scope(&ctx, user.viewer(), &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if !scope.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let board = match projects::get_board(&ctx, user.actor(), ProjectId::new(req.id), Some(1)).await {
        Ok(board) if scope.target.matches(&board.project) => board,
        Ok(_) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, &path),
    };
    let Some(column) = board.columns.iter().find(|c| c.column.id.get() == req.column) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if column.column.is_default {
        return Redirect::to(&format!("{}/{}?notice=default_column", req.target.base(), req.id))
            .into_response();
    }
    render(&ConfirmPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        label: scope.label,
        heading: i18n::tf("projects.column_delete_heading", "title", &column.column.title),
        text: i18n::t("projects.column_delete_text").into_owned(),
        action: path.clone(),
        cancel_url: format!("{}/{}", req.target.base(), req.id),
        repo: scope.repo,
    })
}

// ---------------------------------------------------------------------------------------------------
// The board

struct CardView {
    id: i64,
    number: i64,
    title: String,
    url: String,
    closed: bool,
    is_pr: bool,
    /// `owner/repo` on the boards of organizations and users.
    repo: Option<String>,
    /// Lower-cased text the client-side filter searches.
    text: String,
    /// The neighbours in the column (0: none), for the buttons without JavaScript.
    prev: i64,
    next: i64,
    move_url: String,
    remove_url: String,
}

struct ColumnView {
    id: i64,
    title: String,
    class: Option<String>,
    color: String,
    is_default: bool,
    count: i64,
    more: bool,
    cards: Vec<CardView>,
    prev: i64,
    next: i64,
    edit_url: String,
    move_url: String,
    delete_url: String,
}

struct ColumnOption {
    id: i64,
    title: String,
}

struct Notice {
    ok: bool,
    text: String,
}

#[derive(Template)]
#[template(path = "pages/projects/board.html")]
struct BoardPage {
    shell: Shell,
    repo: Option<RepoHeader>,
    label: String,
    can_write: bool,
    project: ProjectView,
    description_html: String,
    css: Option<String>,
    notice: Option<Notice>,
    version: i64,
    columns: Vec<ColumnView>,
    options: Vec<ColumnOption>,
    cards_url: String,
    columns_url: String,
    list_url: String,
    q: String,
    state: String,
    quick_hint: String,
}

#[derive(Default, Deserialize)]
struct BoardQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    done: String,
    #[serde(default)]
    notice: String,
}

fn matches_filter(card: &Card, q: &str, state: &str) -> bool {
    let state_ok = match state {
        "open" => card.issue.state == IssueState::Open,
        "closed" => card.issue.state == IssueState::Closed,
        _ => true,
    };
    let q = q.trim().to_lowercase();
    state_ok
        && (q.is_empty()
            || card.issue.title.to_lowercase().contains(&q)
            || format!("#{}", card.issue.number).contains(&q))
}

async fn show(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    headers: HeaderMap,
    req: Req,
    Query(query): Query<BoardQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = path_of(&uri);
    let scope = match scope(&ctx, &viewer, &req.target, &path).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let board =
        match projects::get_board(&ctx, viewer.actor(), ProjectId::new(req.id), Some(BOARD_CARDS)).await {
            Ok(board) if scope.target.matches(&board.project) => board,
            Ok(_) => return StatusCode::NOT_FOUND.into_response(),
            Err(error) => return repo_header::failure(&error, &path),
        };
    let base = req.target.base();
    let project = view(&base, &board.project);
    let state = match query.state.as_str() {
        "open" | "closed" => query.state.clone(),
        _ => String::new(),
    };
    let ids: Vec<i64> = board.columns.iter().map(|c| c.column.id.get()).collect();
    let mut columns = Vec::new();
    for (index, column) in board.columns.iter().enumerate() {
        let id = column.column.id.get();
        let all: Vec<i64> = column.cards.iter().map(|c| c.id.get()).collect();
        let mut cards = Vec::new();
        for (at, card) in column.cards.iter().enumerate() {
            if !matches_filter(card, &query.q, &state) {
                continue;
            }
            let card_id = card.id.get();
            cards.push(CardView {
                id: card_id,
                number: card.issue.number,
                title: card.issue.title.clone(),
                url: format!(
                    "/{}/{}/issues/{}",
                    card.issue.repository.owner, card.issue.repository.name, card.issue.number
                ),
                closed: card.issue.state == IssueState::Closed,
                is_pr: card.issue.kind == IssueKind::PullRequest,
                repo: (scope.repo.is_none())
                    .then(|| format!("{}/{}", card.issue.repository.owner, card.issue.repository.name)),
                text: format!("#{} {}", card.issue.number, card.issue.title).to_lowercase(),
                prev: if at > 0 { all[at - 1] } else { 0 },
                next: all.get(at + 1).copied().unwrap_or(0),
                move_url: format!("{base}/{}/cards/{card_id}/move", req.id),
                remove_url: format!("{base}/{}/cards/{card_id}/remove", req.id),
            });
        }
        columns.push(ColumnView {
            id,
            title: column.column.title.clone(),
            class: label_css::hex(&column.column.color).map(|_| label_css::class(&column.column.color)),
            color: column.column.color.clone(),
            is_default: column.column.is_default,
            count: i64::try_from(column.cards.len()).unwrap_or(i64::MAX),
            more: column.next_cursor.is_some(),
            cards,
            prev: if index > 0 { ids[index - 1] } else { 0 },
            next: ids.get(index + 1).copied().unwrap_or(0),
            edit_url: format!("{base}/{}/columns/{id}/edit", req.id),
            move_url: format!("{base}/{}/columns/{id}/move", req.id),
            delete_url: format!("{base}/{}/columns/{id}/delete", req.id),
        });
    }
    let locale = Locale::for_request(&headers);
    let notice = if !query.notice.is_empty() {
        Some(Notice {
            ok: false,
            text: i18n::error_text(locale, &query.notice),
        })
    } else {
        done_text(&query.done).map(|text| Notice { ok: true, text })
    };
    let css = label_css::stylesheet(board.columns.iter().map(|c| c.column.color.as_str()));
    render(&BoardPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        label: scope.label.clone(),
        can_write: scope.can_write,
        description_html: super::markup::render(
            Some(&format!("project:{}", project.id)),
            &board.project.description,
        )
        .html()
        .to_owned(),
        project,
        css,
        notice,
        version: board.project.version,
        options: board
            .columns
            .iter()
            .map(|c| ColumnOption {
                id: c.column.id.get(),
                title: c.column.title.clone(),
            })
            .collect(),
        columns,
        cards_url: format!("{base}/{}/cards", req.id),
        columns_url: format!("{base}/{}/columns", req.id),
        list_url: base,
        q: query.q,
        state,
        quick_hint: i18n::t(if scope.repo.is_some() {
            "projects.quick_hint_repo"
        } else {
            "projects.quick_hint_owner"
        })
        .into_owned(),
        repo: scope.repo,
    })
}

// ---------------------------------------------------------------------------------------------------
// Changes on the board: forms that redirect back (JSON for the move of the script)

/// Back to the board; a refused change says why in `notice`.
fn back(req: &Req, result: Result<(), Error>) -> Response {
    let board = format!("{}/{}", req.target.base(), req.id);
    match result {
        Ok(()) => Redirect::to(&board).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            let query = serde_urlencoded::to_string([("notice", notice_code(&error))]).unwrap_or_default();
            Redirect::to(&format!("{board}?{query}")).into_response()
        }
    }
}

async fn column_add(State(ctx): State<Ctx>, user: SignedInUser, req: Req, body: Bytes) -> Response {
    let Some(form) = Form::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = projects::add_column(
        &ctx,
        user.actor(),
        AddColumn {
            project: ProjectId::new(req.id),
            title: form.get("title").to_owned(),
            color: form.get("color").to_owned(),
            slot: Slot::Bottom,
        },
    )
    .await
    .map(|_| ());
    back(&req, result)
}

async fn column_edit(State(ctx): State<Ctx>, user: SignedInUser, req: Req, body: Bytes) -> Response {
    let Some(form) = Form::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = projects::update_column(
        &ctx,
        user.actor(),
        UpdateColumn {
            project: ProjectId::new(req.id),
            column: ProjectColumnId::new(req.column),
            title: Some(form.get("title").to_owned()),
            color: Some(form.get("color").to_owned()),
            is_default: (form.get("default") == "1").then_some(true),
        },
    )
    .await
    .map(|_| ());
    back(&req, result)
}

/// Moves a column one place left or right (`place=left|right` with the neighbours `prev` and `next`).
async fn column_move(State(ctx): State<Ctx>, user: SignedInUser, req: Req, body: Bytes) -> Response {
    let Some(form) = Form::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let slot = match (form.get("place"), form.id("prev"), form.id("next")) {
        ("left", Some(prev), _) => Slot::Before(ProjectColumnId::new(prev)),
        ("right", _, Some(next)) => Slot::After(ProjectColumnId::new(next)),
        _ => return back(&req, Err(Error::invalid("place", cove_core::codes::INVALID))),
    };
    let result = projects::move_column(
        &ctx,
        user.actor(),
        MoveColumn {
            project: ProjectId::new(req.id),
            column: ProjectColumnId::new(req.column),
            slot,
            if_version: form.id("if_version"),
        },
    )
    .await
    .map(|_| ());
    back(&req, result)
}

async fn column_delete(State(ctx): State<Ctx>, user: SignedInUser, req: Req) -> Response {
    let result = projects::delete_column(
        &ctx,
        user.actor(),
        ProjectId::new(req.id),
        ProjectColumnId::new(req.column),
    )
    .await;
    back(&req, result)
}

/// `12`, `#12`, `repo#12` or `owner/repo#12`; a bare number needs a repository project.
fn parse_issue(target: &Target, text: &str) -> Option<IssueRef> {
    let text = text.trim();
    let (repo, number) = match text.rsplit_once('#') {
        Some((repo, number)) => (repo.trim(), number),
        None => ("", text),
    };
    let number: i64 = number.trim().parse().ok().filter(|n| *n > 0)?;
    let repo = if repo.is_empty() {
        match target {
            Target::Repo(owner, name) => RepoRef::name(owner.clone(), name.clone()),
            _ => return None,
        }
    } else if let Some((owner, name)) = repo.split_once('/') {
        RepoRef::name(owner, name)
    } else {
        match target {
            Target::Repo(owner, _) | Target::Org(owner) | Target::User(owner) => {
                RepoRef::name(owner.clone(), repo)
            }
        }
    };
    Some(IssueRef::new(repo, number))
}

async fn card_add(State(ctx): State<Ctx>, user: SignedInUser, req: Req, body: Bytes) -> Response {
    let Some(form) = Form::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(issue) = parse_issue(&req.target, form.get("issue")) else {
        return back(&req, Err(Error::invalid("issue", cove_core::codes::INVALID)));
    };
    let result = projects::add_card(
        &ctx,
        user.actor(),
        AddCard {
            project: ProjectId::new(req.id),
            issue,
            column: form.id("column").map(ProjectColumnId::new),
            slot: Slot::Bottom,
        },
    )
    .await
    .map(|_| ());
    back(&req, result)
}

async fn card_remove(State(ctx): State<Ctx>, user: SignedInUser, req: Req) -> Response {
    let result = projects::remove_card(
        &ctx,
        user.actor(),
        ProjectId::new(req.id),
        CardRef::Id(ProjectCardId::new(req.card)),
    )
    .await;
    back(&req, result)
}

fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("application/json"))
}

fn json(status: StatusCode, body: String) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

/// Moves a card. The script sends `column`, the neighbours `above` and `below` it saw at the drop and the
/// `if_version` of its board and gets JSON; the forms send `place` (`top`, `bottom`, `up`, `down`) and
/// get a redirect.
async fn card_move(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    req: Req,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let card = |key: &str| form.id(key).map(ProjectCardId::new);
    let current = form.id("current").or(form.id("column"));
    let (column, slot) = match form.get("place") {
        "top" => (form.id("column"), Slot::Top),
        "bottom" => (form.id("column"), Slot::Bottom),
        "up" => (current, card("prev").map_or(Slot::Top, Slot::Before)),
        "down" => (current, card("next").map_or(Slot::Bottom, Slot::After)),
        _ => (form.id("column"), Slot::between(card("above"), card("below"))),
    };
    let result = match column {
        Some(column) => projects::move_card(
            &ctx,
            user.actor(),
            MoveCard {
                project: ProjectId::new(req.id),
                card: CardRef::Id(ProjectCardId::new(req.card)),
                column: ProjectColumnId::new(column),
                slot,
                if_version: form.id("if_version"),
            },
        )
        .await
        .map(|_| ()),
        None => Err(Error::invalid("column", cove_core::codes::INVALID)),
    };
    if !wants_json(&headers) {
        return back(&req, result);
    }
    match result {
        Ok(()) => {
            let version = projects::get_project(&ctx, user.actor(), ProjectId::new(req.id))
                .await
                .map(|project| project.version)
                .unwrap_or(0);
            json(StatusCode::OK, format!(r#"{{"ok":true,"version":{version}}}"#))
        }
        Err(error) => {
            let status = match &error {
                Error::Conflict { .. } => StatusCode::CONFLICT,
                Error::NotFound => StatusCode::NOT_FOUND,
                Error::Forbidden | Error::Unauthenticated => StatusCode::FORBIDDEN,
                Error::Invalid { .. } => StatusCode::UNPROCESSABLE_ENTITY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            json(
                status,
                format!(r#"{{"ok":false,"error":"{}"}}"#, notice_code(&error)),
            )
        }
    }
}
