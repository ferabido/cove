//! The columns of a project (E21.1): add, change, move, delete.

use cove_store::Timestamp;
use cove_store::ids::{ProjectColumnId, ProjectId};
use cove_store::projects::{self as store, ColumnRow, NewColumn, Ordered};
use serde::{Deserialize, Serialize};

use super::access;
use super::order::{Slot, position_for};
use super::project::{change_of, check_title};
use super::{COLUMN_TITLE_MAX_LEN, MAX_COLUMNS};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, ProjectColumnChange};
use crate::repos::access::Db;

/// A column of a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProjectColumn {
    /// The id.
    pub id: ProjectColumnId,
    /// The project.
    pub project: ProjectId,
    /// The title (user content).
    pub title: String,
    /// The colour as `#rrggbb`; empty when it has none.
    pub color: String,
    /// The column that takes cards added without a column.
    pub is_default: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

impl From<ColumnRow> for ProjectColumn {
    fn from(row: ColumnRow) -> Self {
        Self {
            id: row.id,
            project: row.project_id,
            title: row.title,
            color: row.color,
            is_default: row.is_default,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// Input of [`add_column`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AddColumn {
    /// The project.
    pub project: ProjectId,
    /// The title: 1 to 100 characters after trimming, on one line.
    pub title: String,
    /// The colour: `#rrggbb` or `#rgb` (the `#` may be left out); empty for none.
    #[serde(default)]
    pub color: String,
    /// Where it goes; at the end by default.
    #[serde(skip)]
    pub slot: Slot<ProjectColumnId>,
}

/// Input of [`update_column`]: the fields to change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateColumn {
    /// The project.
    pub project: ProjectId,
    /// The column.
    pub column: ProjectColumnId,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new colour (empty removes it).
    #[serde(default)]
    pub color: Option<String>,
    /// `true`: make it the default column. `false` is refused: make another column the default instead.
    #[serde(default)]
    pub is_default: Option<bool>,
}

/// Input of [`move_column`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveColumn {
    /// The project.
    pub project: ProjectId,
    /// The column.
    pub column: ProjectColumnId,
    /// Where it goes.
    pub slot: Slot<ProjectColumnId>,
    /// The `version` of the board the client holds; a newer board is `Conflict`
    /// [`codes::STALE_BOARD`].
    pub if_version: Option<i64>,
}

/// A colour as `#rrggbb` in lowercase; empty stays empty.
fn normalize_color(color: &str) -> Result<String, &'static str> {
    let color = color.trim();
    if color.is_empty() {
        return Ok(String::new());
    }
    let digits = color.strip_prefix('#').unwrap_or(color);
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(codes::INVALID);
    }
    match digits.len() {
        6 => Ok(format!("#{}", digits.to_ascii_lowercase())),
        3 => {
            let mut full = String::from("#");
            for c in digits.chars() {
                full.push(c.to_ascii_lowercase());
                full.push(c.to_ascii_lowercase());
            }
            Ok(full)
        }
        _ => Err(codes::INVALID),
    }
}

pub(crate) fn check_version(current: i64, expected: Option<i64>) -> Result<(), Error> {
    match expected {
        Some(expected) if expected != current => Err(Error::conflict(codes::STALE_BOARD)),
        _ => Ok(()),
    }
}

/// Adds a column to a project. Whoever may change the owner's projects.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`],
/// [`codes::STALE_BOARD`] (the slot names a column that is not in the project); `Invalid` on `title`
/// (`required`, `too_long`, `invalid`), `color` and `column` (`too_long`: at most
/// [`MAX_COLUMNS`](super::MAX_COLUMNS) columns). Publishes [`Event::ProjectColumnCreated`].
pub async fn add_column(ctx: &Ctx, actor: &Actor, input: AddColumn) -> Result<ProjectColumn, Error> {
    let title = input.title.trim();
    let color = normalize_color(&input.color);
    let mut v = Validation::new();
    v.check("title", check_title(title, COLUMN_TITLE_MAX_LEN));
    v.check("color", color.as_ref().map(|_| ()).map_err(|code| *code));
    let mut uow = ctx.write(actor).await?;
    let (project, access) = access::open(ctx, actor, Db::Tx(uow.tx()), input.project).await?;
    access.may_write()?;
    v.finish()?;
    let color = color.map_err(|_| Error::Internal)?;
    let existing = store::columns(uow.tx(), project.id).await?;
    if existing.len() >= MAX_COLUMNS {
        return Err(Error::invalid("column", codes::TOO_LONG));
    }
    let position = position_for(
        uow.tx(),
        Ordered::Columns,
        project.id.get(),
        0,
        input.slot.map(ProjectColumnId::get),
    )
    .await?;
    let now = uow.now();
    let id = store::insert_column(
        uow.tx(),
        &NewColumn {
            project_id: project.id,
            title,
            color: &color,
            position,
            is_default: existing.is_empty(),
            now,
        },
    )
    .await?;
    store::bump(uow.tx(), project.id, now).await?;
    let column = store::get_column(uow.tx(), project.id, id)
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::ProjectColumnCreated(ProjectColumnChange::new(
        change_of(&project),
        id,
    )));
    uow.commit().await?;
    Ok(column.into())
}

/// Changes the title, colour or default flag of a column. Whoever may change the owner's projects.
///
/// Errors: as for [`add_column`]; `NotFound` also for a column that is not in the project; `Invalid` on
/// `is_default` (`invalid`: it is `false`). Publishes [`Event::ProjectColumnUpdated`] when something
/// changed.
pub async fn update_column(ctx: &Ctx, actor: &Actor, input: UpdateColumn) -> Result<ProjectColumn, Error> {
    let mut uow = ctx.write(actor).await?;
    let (project, access) = access::open(ctx, actor, Db::Tx(uow.tx()), input.project).await?;
    access.may_write()?;
    let current = store::get_column(uow.tx(), project.id, input.column)
        .await?
        .ok_or(Error::NotFound)?;
    let title = input.title.as_deref().map_or(current.title.as_str(), str::trim);
    let color = match &input.color {
        Some(color) => normalize_color(color),
        None => Ok(current.color.clone()),
    };
    let mut v = Validation::new();
    v.check("title", check_title(title, COLUMN_TITLE_MAX_LEN));
    v.check("color", color.as_ref().map(|_| ()).map_err(|code| *code));
    if input.is_default == Some(false) {
        v.check("is_default", Err(codes::INVALID));
    }
    v.finish()?;
    let color = color.map_err(|_| Error::Internal)?;
    let make_default = input.is_default == Some(true) && !current.is_default;
    let fields_changed = title != current.title || color != current.color;
    if !fields_changed && !make_default {
        return Ok(current.into());
    }
    let now = uow.now();
    if fields_changed {
        store::update_column(
            uow.tx(),
            current.id,
            &store::ColumnUpdate {
                title,
                color: &color,
                now,
            },
        )
        .await?;
    }
    if make_default {
        store::set_default_column(uow.tx(), project.id, current.id, now).await?;
    }
    store::bump(uow.tx(), project.id, now).await?;
    let column = store::get_column(uow.tx(), project.id, current.id)
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::ProjectColumnUpdated(ProjectColumnChange::new(
        change_of(&project),
        current.id,
    )));
    uow.commit().await?;
    Ok(column.into())
}

/// Moves a column to another place in the project. Whoever may change the owner's projects.
///
/// Errors: as for [`update_column`], and `Conflict` [`codes::STALE_BOARD`] when `if_version` is not the
/// project's version any more or the slot names a column that is not in the project; `Invalid` on
/// `position` (the slot names the column itself). Publishes [`Event::ProjectColumnUpdated`] when it moved.
pub async fn move_column(ctx: &Ctx, actor: &Actor, input: MoveColumn) -> Result<ProjectColumn, Error> {
    let mut uow = ctx.write(actor).await?;
    let (project, access) = access::open(ctx, actor, Db::Tx(uow.tx()), input.project).await?;
    access.may_write()?;
    check_version(project.version, input.if_version)?;
    let current = store::get_column(uow.tx(), project.id, input.column)
        .await?
        .ok_or(Error::NotFound)?;
    let position = position_for(
        uow.tx(),
        Ordered::Columns,
        project.id.get(),
        current.id.get(),
        input.slot.map(ProjectColumnId::get),
    )
    .await?;
    if position == current.position {
        return Ok(current.into());
    }
    let now = uow.now();
    store::place_column(uow.tx(), current.id, position, now).await?;
    store::bump(uow.tx(), project.id, now).await?;
    let column = store::get_column(uow.tx(), project.id, current.id)
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::ProjectColumnUpdated(ProjectColumnChange::new(
        change_of(&project),
        current.id,
    )));
    uow.commit().await?;
    Ok(column.into())
}

/// Deletes a column; its cards go to the default column, behind the cards there. The default column cannot
/// be deleted. Whoever may change the owner's projects.
///
/// Errors: as for [`update_column`]; `Conflict` [`codes::DEFAULT_COLUMN`]. Publishes
/// [`Event::ProjectColumnDeleted`].
pub async fn delete_column(
    ctx: &Ctx,
    actor: &Actor,
    project: ProjectId,
    column: ProjectColumnId,
) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let (row, access) = access::open(ctx, actor, Db::Tx(uow.tx()), project).await?;
    access.may_write()?;
    let found = store::get_column(uow.tx(), row.id, column)
        .await?
        .ok_or(Error::NotFound)?;
    if found.is_default {
        return Err(Error::conflict(codes::DEFAULT_COLUMN));
    }
    let default = store::default_column(uow.tx(), row.id)
        .await?
        .ok_or(Error::Internal)?;
    let now = uow.now();
    store::move_all_cards(uow.tx(), found.id, default.id, now).await?;
    store::renumber(uow.tx(), Ordered::Cards, default.id.get()).await?;
    store::delete_column(uow.tx(), found.id).await?;
    store::bump(uow.tx(), row.id, now).await?;
    uow.publish(Event::ProjectColumnDeleted(ProjectColumnChange::new(
        change_of(&row),
        found.id,
    )));
    uow.commit().await?;
    Ok(())
}
