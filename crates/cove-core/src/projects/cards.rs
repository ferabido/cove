//! The cards of a project (E21.1) and the project field of issues (E21.4): put an issue on a board, move
//! and remove its card, read a board and the projects of an issue.

use cove_store::ids::{IssueId, ProjectCardId, ProjectColumnId, ProjectId, RepoId};
use cove_store::projects::{self as store, BareCard, CardRow, ColumnRow, Ordered};
use cove_store::{Timestamp, WriteTx};
use serde::{Deserialize, Serialize};

use super::BOARD_CARDS_MAX;
use super::access::{self, Access, ProjectOwner, ProjectScope};
use super::columns::ProjectColumn;
use super::order::{Slot, position_for};
use super::project::{Project, ProjectRepository, build, change_of, present_reader};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Event, ProjectCardChange};
use crate::issues::{IssueKind, IssueRef, IssueRepository, IssueState, kinds, load_issue, read_issue};
use crate::orgs::OrgRef;
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{Db, Resolver};
use crate::uow::UnitOfWork;
use crate::users::UserRef;

const CARDS_LIST: &str = "project_cards";

/// A card named by its id or by the issue on it. In JSON a number, or `{"repo": ..., "number": ...}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum CardRef {
    /// By the id of the card.
    Id(ProjectCardId),
    /// By the issue (or pull request) on it.
    Issue(IssueRef),
}

/// The issue or pull request on a card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CardIssue {
    /// The id of the issue.
    pub id: IssueId,
    /// Its repository.
    pub repository: IssueRepository,
    /// Its number.
    pub number: i64,
    /// Issue or pull request.
    pub kind: IssueKind,
    /// The title (user content).
    pub title: String,
    /// Open or closed.
    pub state: IssueState,
}

/// A card: an issue in a column of a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Card {
    /// The id.
    pub id: ProjectCardId,
    /// The project.
    pub project: ProjectId,
    /// The column it is in.
    pub column: ProjectColumnId,
    /// The issue on it.
    pub issue: CardIssue,
    /// When it was put on the board.
    pub created_at: Timestamp,
}

fn card_from_row(row: CardRow) -> Result<Card, Error> {
    Ok(Card {
        id: row.id,
        project: row.project_id,
        column: row.column_id,
        issue: CardIssue {
            id: row.issue_id,
            repository: IssueRepository {
                id: row.repository_id,
                owner: row.owner_name,
                name: row.repository_name,
            },
            number: row.number,
            kind: IssueKind::from_db(&row.kind)?,
            title: row.title,
            state: if row.is_closed {
                IssueState::Closed
            } else {
                IssueState::Open
            },
        },
        created_at: row.created_at,
    })
}

/// A column of a board with its first cards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BoardColumn {
    /// The column.
    #[serde(flatten)]
    pub column: ProjectColumn,
    /// The cards in order that the viewer may see.
    pub cards: Vec<Card>,
    /// Continues with [`list_cards`]; `None`: these are all.
    pub next_cursor: Option<Cursor>,
}

/// A board: the project and its columns in order, each with its first cards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Board {
    /// The project, with its `version`.
    pub project: Project,
    /// The columns in order.
    pub columns: Vec<BoardColumn>,
}

/// Input of [`add_card`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddCard {
    /// The project.
    pub project: ProjectId,
    /// The issue or pull request.
    pub issue: IssueRef,
    /// The column; `None`: the default column of the project.
    pub column: Option<ProjectColumnId>,
    /// Where in the column; at the end by default.
    pub slot: Slot<ProjectCardId>,
}

/// Input of [`move_card`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveCard {
    /// The project.
    pub project: ProjectId,
    /// The card, by id or by its issue.
    pub card: CardRef,
    /// The column it goes to (the same one to reorder).
    pub column: ProjectColumnId,
    /// Where in the column.
    pub slot: Slot<ProjectCardId>,
    /// The `version` of the board the client holds; a newer board is `Conflict`
    /// [`codes::STALE_BOARD`].
    pub if_version: Option<i64>,
}

/// A project an issue is on, with its column there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueProject {
    /// The project.
    pub project: ProjectId,
    /// Its title (user content).
    pub title: String,
    /// Whose it is.
    pub scope: ProjectScope,
    /// The name of the user or organization that owns it (of the repository's owner for a repository
    /// project).
    pub owner_name: String,
    /// The repository of a repository project.
    pub repository: Option<ProjectRepository>,
    /// Open or closed.
    pub state: IssueState,
    /// The card.
    pub card: ProjectCardId,
    /// The column the issue is in.
    pub column: ProjectColumnId,
    /// The title of that column (user content).
    pub column_title: String,
    /// Its colour.
    pub column_color: String,
}

// ---------------------------------------------------------------------------------------------------

/// Whether an issue of `repository` with id `issue` may be on the project.
async fn eligible(
    tx: &mut WriteTx,
    project: &store::ProjectRow,
    issue: IssueId,
    repository: RepoId,
) -> Result<bool, Error> {
    Ok(match (project.repository_id, project.owner_id) {
        (Some(repo), _) => repo == repository,
        (None, Some(owner)) => store::issue_owned_by(tx, issue, owner).await?,
        (None, None) => false,
    })
}

async fn card_in_tx(
    uow: &mut UnitOfWork,
    ctx: &Ctx,
    actor: &Actor,
    project: &store::ProjectRow,
    card: &CardRef,
) -> Result<BareCard, Error> {
    let found = match card {
        CardRef::Id(id) => store::get_card(uow.tx(), project.id, *id).await?,
        CardRef::Issue(issue) => {
            let mut resolver = Resolver::new(ctx, actor);
            let (_granted, row, _kind) = load_issue(uow, &mut resolver, issue).await?;
            store::card_of_issue(uow.tx(), project.id, row.id).await?
        }
    };
    found.ok_or(Error::NotFound)
}

async fn reload_card(
    ctx: &Ctx,
    actor: &Actor,
    uow: &mut UnitOfWork,
    access: &Access,
    id: ProjectCardId,
) -> Result<Card, Error> {
    let viewer = access::viewer(ctx, actor, access)?;
    let row = store::card(uow.tx(), id, viewer.filter())
        .await?
        .ok_or(Error::Internal)?;
    card_from_row(row)
}

/// Writes the timeline entry of a card event and touches the issue.
#[allow(clippy::too_many_arguments)]
async fn record(
    uow: &mut UnitOfWork,
    kind: &str,
    actor: &Actor,
    issue: IssueId,
    project: &store::ProjectRow,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<(), Error> {
    let now = uow.now();
    store::insert_entry(
        uow.tx(),
        &store::NewProjectEntry {
            issue_id: issue,
            kind,
            actor_id: actor.user_id(),
            project_id: project.id,
            project_title: &project.title,
            from,
            to,
            now,
        },
    )
    .await?;
    cove_store::issues::touch(uow.tx(), issue, 0, now).await?;
    Ok(())
}

async fn column_of(
    uow: &mut UnitOfWork,
    project: ProjectId,
    column: ProjectColumnId,
) -> Result<ColumnRow, Error> {
    store::get_column(uow.tx(), project, column)
        .await?
        .ok_or_else(|| Error::invalid("column", codes::UNKNOWN))
}

/// Puts an issue or pull request on a project's board, in `column` (the default column when not given) at
/// the end or at `slot`. The issue must be one the project can hold: for a repository project, of its
/// repository; for an organization or user project, of a repository that organization or user owns. The
/// actor needs to read the issue and to change the project. An issue that is on the board already stays
/// where it is, unless `column` is given: then it moves there. A closed project takes no new cards.
///
/// Errors: `NotFound` (the project or the issue may not be seen), `Unauthenticated`, `Forbidden`;
/// `Conflict` [`codes::PROJECT_CLOSED`], [`codes::REPOSITORY_ARCHIVED`], [`codes::STALE_BOARD`]; `Invalid`
/// on `issue` ([`codes::NOT_ALLOWED`]: the project cannot hold it), `column` ([`codes::UNKNOWN`]).
/// Publishes [`Event::ProjectCardAdded`] (or `ProjectCardMoved`); the issue's timeline records
/// `project_added`.
pub async fn add_card(ctx: &Ctx, actor: &Actor, input: AddCard) -> Result<Card, Error> {
    let mut uow = ctx.write(actor).await?;
    let (project, access) = access::open(ctx, actor, Db::Tx(uow.tx()), input.project).await?;
    access.may_write()?;
    let mut resolver = Resolver::new(ctx, actor);
    let (_granted, issue, _kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    if !eligible(uow.tx(), &project, issue.id, issue.repository_id).await? {
        return Err(Error::invalid("issue", codes::NOT_ALLOWED));
    }
    if let Some(existing) = store::card_of_issue(uow.tx(), project.id, issue.id).await? {
        if let Some(column) = input.column {
            let target = column_of(&mut uow, project.id, column).await?;
            relocate(&mut uow, actor, &project, &existing, &target, input.slot).await?;
        }
        let card = reload_card(ctx, actor, &mut uow, &access, existing.id).await?;
        uow.commit().await?;
        return Ok(card);
    }
    if project.is_closed {
        return Err(Error::conflict(codes::PROJECT_CLOSED));
    }
    let column = match input.column {
        Some(column) => column_of(&mut uow, project.id, column).await?,
        None => store::default_column(uow.tx(), project.id)
            .await?
            .ok_or(Error::Internal)?,
    };
    let position = position_for(
        uow.tx(),
        Ordered::Cards,
        column.id.get(),
        0,
        input.slot.map(ProjectCardId::get),
    )
    .await?;
    let now = uow.now();
    let id = store::insert_card(
        uow.tx(),
        project.id,
        column.id,
        issue.id,
        position,
        actor.user_id(),
        now,
    )
    .await?;
    store::bump(uow.tx(), project.id, now).await?;
    record(
        &mut uow,
        kinds::PROJECT_ADDED,
        actor,
        issue.id,
        &project,
        None,
        Some(&column.title),
    )
    .await?;
    let card = reload_card(ctx, actor, &mut uow, &access, id).await?;
    uow.publish(Event::ProjectCardAdded(ProjectCardChange::new(
        change_of(&project),
        id,
        issue.id,
        column.id,
        None,
    )));
    uow.commit().await?;
    Ok(card)
}

/// Puts `card` into `target` at `slot`. Returns whether anything changed. Counts the version, publishes
/// the event and (another column) writes the timeline entry.
async fn relocate(
    uow: &mut UnitOfWork,
    actor: &Actor,
    project: &store::ProjectRow,
    card: &BareCard,
    target: &ColumnRow,
    slot: Slot<ProjectCardId>,
) -> Result<bool, Error> {
    let position = position_for(
        uow.tx(),
        Ordered::Cards,
        target.id.get(),
        card.id.get(),
        slot.map(ProjectCardId::get),
    )
    .await?;
    if card.column_id == target.id && card.position == position {
        return Ok(false);
    }
    let now = uow.now();
    store::place_card(uow.tx(), card.id, target.id, position, now).await?;
    store::bump(uow.tx(), project.id, now).await?;
    if card.column_id != target.id {
        let from = store::get_column(uow.tx(), project.id, card.column_id)
            .await?
            .map(|column| column.title)
            .unwrap_or_default();
        record(
            uow,
            kinds::PROJECT_MOVED,
            actor,
            card.issue_id,
            project,
            Some(&from),
            Some(&target.title),
        )
        .await?;
    }
    uow.publish(Event::ProjectCardMoved(ProjectCardChange::new(
        change_of(project),
        card.id,
        card.issue_id,
        target.id,
        Some(card.column_id),
    )));
    Ok(true)
}

/// Moves a card to a column and place of a project (also within its column). Whoever may change the
/// owner's projects; a card given by its issue needs the issue to be readable.
///
/// Errors: `NotFound` (also a card that is not on the project), `Unauthenticated`, `Forbidden`;
/// `Conflict` [`codes::STALE_BOARD`] (`if_version` is not the project's version any more, or the slot
/// names a card that is not in the column), [`codes::REPOSITORY_ARCHIVED`]; `Invalid` on `column`
/// ([`codes::UNKNOWN`]) and `position` (the slot names the card itself). Publishes
/// [`Event::ProjectCardMoved`] when the card moved; a move to the place it is at changes nothing.
pub async fn move_card(ctx: &Ctx, actor: &Actor, input: MoveCard) -> Result<Card, Error> {
    let mut uow = ctx.write(actor).await?;
    let (project, access) = access::open(ctx, actor, Db::Tx(uow.tx()), input.project).await?;
    access.may_write()?;
    super::columns::check_version(project.version, input.if_version)?;
    let card = card_in_tx(&mut uow, ctx, actor, &project, &input.card).await?;
    let target = column_of(&mut uow, project.id, input.column).await?;
    relocate(&mut uow, actor, &project, &card, &target, input.slot).await?;
    let moved = reload_card(ctx, actor, &mut uow, &access, card.id).await?;
    uow.commit().await?;
    Ok(moved)
}

/// Takes a card off the board; the issue stays. Whoever may change the owner's projects.
///
/// Errors: `NotFound` (also a card that is not on the project), `Unauthenticated`, `Forbidden`;
/// `Conflict` [`codes::REPOSITORY_ARCHIVED`]. Publishes [`Event::ProjectCardRemoved`]; the issue's
/// timeline records `project_removed`.
pub async fn remove_card(ctx: &Ctx, actor: &Actor, project: ProjectId, card: CardRef) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let (row, access) = access::open(ctx, actor, Db::Tx(uow.tx()), project).await?;
    access.may_write()?;
    let found = card_in_tx(&mut uow, ctx, actor, &row, &card).await?;
    let column = store::get_column(uow.tx(), row.id, found.column_id)
        .await?
        .map(|column| column.title)
        .unwrap_or_default();
    store::delete_card(uow.tx(), found.id).await?;
    let now = uow.now();
    store::bump(uow.tx(), row.id, now).await?;
    record(
        &mut uow,
        kinds::PROJECT_REMOVED,
        actor,
        found.issue_id,
        &row,
        Some(&column),
        None,
    )
    .await?;
    uow.publish(Event::ProjectCardRemoved(ProjectCardChange::new(
        change_of(&row),
        found.id,
        found.issue_id,
        found.column_id,
        None,
    )));
    uow.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Reading

/// The board of a project: the project with its version and every column in order with its first
/// `cards_per_column` cards (1 to [`BOARD_CARDS_MAX`], 50 when `None`) that the viewer may see. The version
/// is read first, so a client that sends it with its next move learns of every change after this read.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_board(
    ctx: &Ctx,
    actor: &Actor,
    project: ProjectId,
    cards_per_column: Option<u32>,
) -> Result<Board, Error> {
    let limit = cards_per_column.unwrap_or(50).clamp(1, BOARD_CARDS_MAX);
    let (row, access) = access::open(ctx, actor, Db::Reader(ctx.store()), project).await?;
    let viewer = access::viewer(ctx, actor, &access)?;
    let reader = ctx.store().reader();
    let columns = store::columns(reader, row.id).await?;
    let project = present_reader(ctx, vec![row], &viewer)
        .await?
        .pop()
        .ok_or(Error::Internal)?;
    let mut out = Vec::with_capacity(columns.len());
    for column in columns {
        let mut rows = store::cards(reader, column.id, viewer.filter(), None, limit + 1).await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_cursor = more
            .then(|| {
                rows.last()
                    .map(|row| Cursor::encode(CARDS_LIST, &(row.position, row.id)))
            })
            .flatten();
        let cards = rows
            .into_iter()
            .map(card_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        out.push(BoardColumn {
            column: column.into(),
            cards,
            next_cursor,
        });
    }
    Ok(Board {
        project,
        columns: out,
    })
}

/// The cards of one column in order, one page at a time, as far as the viewer may see them.
///
/// Errors: `NotFound` (also a column that is not in the project), `Unauthenticated`, `Forbidden`;
/// `Invalid` on `cursor`.
pub async fn list_cards(
    ctx: &Ctx,
    actor: &Actor,
    project: ProjectId,
    column: ProjectColumnId,
    page: PageRequest,
) -> Result<Page<Card>, Error> {
    let after: Option<(i64, ProjectCardId)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(CARDS_LIST))
        .transpose()?;
    let (row, access) = access::open(ctx, actor, Db::Reader(ctx.store()), project).await?;
    let viewer = access::viewer(ctx, actor, &access)?;
    let reader = ctx.store().reader();
    store::get_column(reader, row.id, column)
        .await?
        .ok_or(Error::NotFound)?;
    let limit = page.limit();
    let rows = store::cards(reader, column, viewer.filter(), after, limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(CARDS_LIST, &(row.position, row.id)),
        |row| card_from_row(row).expect("kinds in the database are known"),
    ))
}

/// The projects an issue is on, as far as the actor may see them, with its column in each. Whoever may
/// read the issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn issue_projects(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Vec<IssueProject>, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let cards = store::cards_of_issue(ctx.store().reader(), row.id).await?;
    let mut out = Vec::new();
    for card in cards {
        let opened = access::open(ctx, actor, Db::Reader(ctx.store()), card.project_id).await;
        let (project, _access) = match opened {
            Ok(found) => found,
            Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => continue,
            Err(error) => return Err(error),
        };
        let Some(column) = store::get_column(ctx.store().reader(), project.id, card.column_id).await? else {
            continue;
        };
        let scope = ProjectScope::from_db(&project.scope)?;
        out.push(IssueProject {
            project: project.id,
            title: project.title,
            scope,
            owner_name: match scope {
                ProjectScope::Repository => project.repository_owner_name.clone().unwrap_or_default(),
                _ => project.owner_name.clone().unwrap_or_default(),
            },
            repository: project.repository_id.map(|id| ProjectRepository {
                id,
                name: project.repository_name.clone().unwrap_or_default(),
            }),
            state: if project.is_closed {
                IssueState::Closed
            } else {
                IssueState::Open
            },
            card: card.id,
            column: card.column_id,
            column_title: column.title,
            column_color: column.color,
        });
    }
    Ok(out)
}

/// The open projects an issue can be put on and the actor may change: those of its repository and of the
/// owner of its repository (organization or user), newest first, at most 100.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_candidate_projects(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
) -> Result<Vec<Project>, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let owner = granted.row().owner_id;
    let rows = store::candidates(ctx.store().reader(), row.repository_id, owner, 100).await?;
    let mut allowed = Vec::new();
    for project in rows {
        let owner = match project.repository_id {
            Some(repo) => ProjectOwner::Repository(RepoRef::Id(repo)),
            None => match ProjectScope::from_db(&project.scope)? {
                ProjectScope::Organization => {
                    ProjectOwner::Organization(OrgRef::Id(project.owner_id.ok_or(Error::Internal)?))
                }
                _ => ProjectOwner::User(UserRef::Id(project.owner_id.ok_or(Error::Internal)?)),
            },
        };
        let access = match access::owner_access(ctx, actor, Db::Reader(ctx.store()), &owner).await {
            Ok(access) => access,
            Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => continue,
            Err(error) => return Err(error),
        };
        if access.may_write().is_ok() {
            allowed.push(project);
        }
    }
    build(allowed, &[])
}
