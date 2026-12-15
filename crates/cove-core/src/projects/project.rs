//! Managing projects: create, read, list, change, close and reopen, delete (E21.1).

use cove_store::ids::{ProjectId, RepoId, UserId};
use cove_store::projects::{self as store, NewColumn, NewProject, Owner, ProjectRow, ProjectUpdate};
use cove_store::{Timestamp, WriteTx};
use serde::{Deserialize, Serialize};

use super::access::{self, Access, ProjectOwner, ProjectScope, Viewer};
use super::{PROJECT_DESCRIPTION_MAX_LEN, PROJECT_TITLE_MAX_LEN};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, ProjectChange};
use crate::issues::IssueState;
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::Db;
use crate::uow::UnitOfWork;

const PROJECTS_LIST: &str = "projects";

/// The columns a new project starts with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Template {
    /// One column, "Uncategorized".
    #[default]
    None,
    /// To Do, In Progress and Done.
    BasicKanban,
}

impl Template {
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::BasicKanban => "basic_kanban",
        }
    }

    fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "none" => Ok(Self::None),
            "basic_kanban" => Ok(Self::BasicKanban),
            other => {
                tracing::error!(template = other, "unknown project template in the database");
                Err(Error::Internal)
            }
        }
    }

    /// The titles of the columns, the first of which is the default.
    fn columns(self) -> &'static [&'static str] {
        match self {
            Self::None => &["Uncategorized"],
            Self::BasicKanban => &["To Do", "In Progress", "Done"],
        }
    }
}

/// The repository of a repository project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProjectRepository {
    /// The id.
    pub id: RepoId,
    /// The name.
    pub name: String,
}

/// A project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Project {
    /// The id.
    pub id: ProjectId,
    /// Whose it is.
    pub scope: ProjectScope,
    /// The repository of a repository project.
    pub repository: Option<ProjectRepository>,
    /// The id of the user or organization that owns it (for a repository project: the owner of the
    /// repository).
    pub owner: UserId,
    /// Their name.
    pub owner_name: String,
    /// The title (user content).
    pub title: String,
    /// The description (user content); empty when not given.
    pub description: String,
    /// The template it was created with.
    pub template: Template,
    /// Open or closed.
    pub state: IssueState,
    /// While closed: when.
    pub closed_at: Option<Timestamp>,
    /// Who created it; `None`: the server, or an account that is gone.
    pub creator: Option<UserId>,
    /// The version of the board: counts every change of the project, its columns and its cards.
    pub version: i64,
    /// The open issues (and pull requests) on the board that the viewer may read.
    pub open_issues: u64,
    /// The closed ones.
    pub closed_issues: u64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

/// Input of [`create_project`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateProject {
    /// What the project belongs to.
    pub owner: ProjectOwner,
    /// The title: 1 to 255 characters after trimming, on one line.
    pub title: String,
    /// The description: at most 65,536 characters.
    #[serde(default)]
    pub description: String,
    /// The columns to start with; `none` by default.
    #[serde(default)]
    pub template: Template,
}

/// Input of [`update_project`]: the fields to change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateProject {
    /// The project.
    pub project: ProjectId,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new description (empty removes it).
    #[serde(default)]
    pub description: Option<String>,
}

pub(crate) fn check_title(title: &str, max: usize) -> Result<(), &'static str> {
    if title.is_empty() {
        Err(codes::REQUIRED)
    } else if title.chars().count() > max {
        Err(codes::TOO_LONG)
    } else if title.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn check_description(description: &str) -> Result<(), &'static str> {
    if description.chars().count() > PROJECT_DESCRIPTION_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if description.contains('\0') {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

pub(crate) fn change_of(row: &ProjectRow) -> ProjectChange {
    let owner = row.repository_owner_id.or(row.owner_id).unwrap_or(UserId::new(0));
    ProjectChange::new(row.id, row.repository_id, owner)
}

/// The projects with their counts as `viewer` sees them.
pub(crate) fn build(rows: Vec<ProjectRow>, counts: &[(ProjectId, bool, i64)]) -> Result<Vec<Project>, Error> {
    rows.into_iter()
        .map(|row| {
            let count = |closed: bool| {
                counts
                    .iter()
                    .filter(|(id, is_closed, _)| *id == row.id && *is_closed == closed)
                    .map(|(_, _, n)| u64::try_from(*n).unwrap_or(0))
                    .sum()
            };
            let (open_issues, closed_issues) = (count(false), count(true));
            let scope = ProjectScope::from_db(&row.scope)?;
            let (owner, owner_name) = match scope {
                ProjectScope::Repository => (
                    row.repository_owner_id.ok_or(Error::Internal)?,
                    row.repository_owner_name.clone().unwrap_or_default(),
                ),
                _ => (
                    row.owner_id.ok_or(Error::Internal)?,
                    row.owner_name.clone().unwrap_or_default(),
                ),
            };
            Ok(Project {
                id: row.id,
                scope,
                repository: row.repository_id.map(|id| ProjectRepository {
                    id,
                    name: row.repository_name.clone().unwrap_or_default(),
                }),
                owner,
                owner_name,
                title: row.title,
                description: row.description,
                template: Template::from_db(&row.template)?,
                state: if row.is_closed {
                    IssueState::Closed
                } else {
                    IssueState::Open
                },
                closed_at: row.closed_at,
                creator: row.creator_id,
                version: row.version,
                open_issues,
                closed_issues,
                created_at: row.created_at,
                updated_at: row.updated_at,
            })
        })
        .collect()
}

/// Rows as projects, counted on the reader pool.
pub(crate) async fn present_reader(
    ctx: &Ctx,
    rows: Vec<ProjectRow>,
    viewer: &Viewer,
) -> Result<Vec<Project>, Error> {
    let ids: Vec<ProjectId> = rows.iter().map(|row| row.id).collect();
    let counts = store::counts(ctx.store().reader(), &ids, viewer.filter()).await?;
    build(rows, &counts)
}

/// Rows as projects, counted inside a command.
pub(crate) async fn present_tx(
    tx: &mut WriteTx,
    rows: Vec<ProjectRow>,
    viewer: &Viewer,
) -> Result<Vec<Project>, Error> {
    let ids: Vec<ProjectId> = rows.iter().map(|row| row.id).collect();
    let counts = store::counts(tx, &ids, viewer.filter()).await?;
    build(rows, &counts)
}

/// The project as stored now, inside a command.
pub(crate) async fn reload(
    ctx: &Ctx,
    actor: &Actor,
    uow: &mut UnitOfWork,
    id: ProjectId,
    access: &Access,
) -> Result<Project, Error> {
    let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    let viewer = access::viewer(ctx, actor, access)?;
    present_tx(uow.tx(), vec![row], &viewer)
        .await?
        .pop()
        .ok_or(Error::Internal)
}

/// Creates a project with the columns of its template. Whoever may change the owner's projects
/// (see `access.rs`).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`]; `Invalid`
/// on `title` (`required`, `too_long`, `invalid`) and `description` (`too_long`, `invalid`). Publishes
/// [`Event::ProjectCreated`].
pub async fn create_project(ctx: &Ctx, actor: &Actor, input: CreateProject) -> Result<Project, Error> {
    let title = input.title.trim();
    let mut v = Validation::new();
    v.check("title", check_title(title, PROJECT_TITLE_MAX_LEN));
    v.check("description", check_description(&input.description));
    let mut uow = ctx.write(actor).await?;
    let access = access::owner_access(ctx, actor, Db::Tx(uow.tx()), &input.owner).await?;
    access.may_write()?;
    v.finish()?;
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &NewProject {
            scope: access.scope.as_db(),
            repository_id: access.repository,
            owner_id: (access.scope != ProjectScope::Repository).then_some(access.owner),
            title,
            description: &input.description,
            template: input.template.as_db(),
            creator_id: actor.user_id(),
            now,
        },
    )
    .await?;
    for (index, column) in input.template.columns().iter().enumerate() {
        store::insert_column(
            uow.tx(),
            &NewColumn {
                project_id: id,
                title: column,
                color: "",
                position: cove_store::projects::POSITION_GAP * (i64::try_from(index).unwrap_or(0) + 1),
                is_default: index == 0,
                now,
            },
        )
        .await?;
    }
    let project = reload(ctx, actor, &mut uow, id, &access).await?;
    uow.publish(Event::ProjectCreated(ProjectChange::new(
        id,
        access.repository,
        access.owner,
    )));
    uow.commit().await?;
    Ok(project)
}

/// Whether the actor may change the projects of `owner` (create, edit, move cards): what the pages of a
/// board use to show or hide their controls. The services of the changes decide again.
///
/// Errors: `NotFound` (also an owner the actor may not see), `Unauthenticated`, `Forbidden` (a token
/// without the scope to read).
pub async fn can_change(ctx: &Ctx, actor: &Actor, owner: &ProjectOwner) -> Result<bool, Error> {
    let access = access::owner_access(ctx, actor, Db::Reader(ctx.store()), owner).await?;
    Ok(access.may_write().is_ok())
}

/// A project. Whoever may read its owner's projects.
///
/// Errors: `NotFound` (also a project the actor may not see), `Unauthenticated`, `Forbidden`.
pub async fn get_project(ctx: &Ctx, actor: &Actor, project: ProjectId) -> Result<Project, Error> {
    let (row, access) = access::open(ctx, actor, Db::Reader(ctx.store()), project).await?;
    let viewer = access::viewer(ctx, actor, &access)?;
    present_reader(ctx, vec![row], &viewer)
        .await?
        .pop()
        .ok_or(Error::Internal)
}

/// The projects of an owner, newest first, optionally only the open or only the closed ones and only those
/// whose title contains `text` (without regard to case). Whoever may read the owner's projects.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_projects(
    ctx: &Ctx,
    actor: &Actor,
    owner: ProjectOwner,
    state: Option<IssueState>,
    text: Option<&str>,
    page: PageRequest,
) -> Result<Page<Project>, Error> {
    let before: Option<ProjectId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(PROJECTS_LIST))
        .transpose()?;
    let access = access::owner_access(ctx, actor, Db::Reader(ctx.store()), &owner).await?;
    let viewer = access::viewer(ctx, actor, &access)?;
    let limit = page.limit();
    let text = text
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase);
    let rows = store::list(
        ctx.store().reader(),
        &store::ListProjects {
            owner: match access.repository {
                Some(repo) => Owner::Repository(repo),
                None => Owner::Account(access.owner),
            },
            closed: state.map(|state| state == IssueState::Closed),
            text: text.as_deref(),
            before,
            limit: limit + 1,
        },
    )
    .await?;
    let ids: Vec<ProjectId> = rows.iter().take(limit as usize).map(|row| row.id).collect();
    let counts = store::counts(ctx.store().reader(), &ids, viewer.filter()).await?;
    let more = rows.len() > limit as usize;
    let rows: Vec<ProjectRow> = rows.into_iter().take(limit as usize).collect();
    let last = rows.last().map(|row| row.id);
    let items = build(rows, &counts)?;
    let next_cursor = if more {
        last.map(|id| Cursor::encode(PROJECTS_LIST, &id))
    } else {
        None
    };
    Ok(Page { items, next_cursor })
}

/// Changes the title or description of a project. Whoever may change the owner's projects.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `title` and `description`. Publishes [`Event::ProjectUpdated`] when something changed.
pub async fn update_project(ctx: &Ctx, actor: &Actor, input: UpdateProject) -> Result<Project, Error> {
    let mut uow = ctx.write(actor).await?;
    let (row, access) = access::open(ctx, actor, Db::Tx(uow.tx()), input.project).await?;
    access.may_write()?;
    let title = input.title.as_deref().map_or(row.title.as_str(), str::trim);
    let description = input.description.as_deref().unwrap_or(&row.description);
    let mut v = Validation::new();
    v.check("title", check_title(title, PROJECT_TITLE_MAX_LEN));
    v.check("description", check_description(description));
    v.finish()?;
    if title == row.title && description == row.description {
        return reload(ctx, actor, &mut uow, row.id, &access).await;
    }
    let now = uow.now();
    store::update(
        uow.tx(),
        row.id,
        &ProjectUpdate {
            title,
            description,
            now,
        },
    )
    .await?;
    let project = reload(ctx, actor, &mut uow, row.id, &access).await?;
    uow.publish(Event::ProjectUpdated(change_of(&row)));
    uow.commit().await?;
    Ok(project)
}

/// Closes a project; its cards stay. Closing a closed project changes nothing.
///
/// Errors: as for [`update_project`].
pub async fn close_project(ctx: &Ctx, actor: &Actor, project: ProjectId) -> Result<Project, Error> {
    set_closed(ctx, actor, project, true).await
}

/// Reopens a closed project. Reopening an open project changes nothing.
///
/// Errors: as for [`update_project`].
pub async fn reopen_project(ctx: &Ctx, actor: &Actor, project: ProjectId) -> Result<Project, Error> {
    set_closed(ctx, actor, project, false).await
}

async fn set_closed(ctx: &Ctx, actor: &Actor, project: ProjectId, closed: bool) -> Result<Project, Error> {
    let mut uow = ctx.write(actor).await?;
    let (row, access) = access::open(ctx, actor, Db::Tx(uow.tx()), project).await?;
    access.may_write()?;
    if row.is_closed == closed {
        return reload(ctx, actor, &mut uow, row.id, &access).await;
    }
    let now = uow.now();
    store::set_closed(uow.tx(), row.id, closed, now).await?;
    let project = reload(ctx, actor, &mut uow, row.id, &access).await?;
    uow.publish(Event::ProjectUpdated(change_of(&row)));
    uow.commit().await?;
    Ok(project)
}

/// Deletes a project with its columns and cards. The issues stay; their timelines keep the entries with the
/// project's title. Whoever may change the owner's projects.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes [`Event::ProjectDeleted`].
pub async fn delete_project(ctx: &Ctx, actor: &Actor, project: ProjectId) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let (row, access) = access::open(ctx, actor, Db::Tx(uow.tx()), project).await?;
    access.may_write()?;
    store::delete(uow.tx(), row.id).await?;
    uow.publish(Event::ProjectDeleted(change_of(&row)));
    uow.commit().await?;
    Ok(())
}
