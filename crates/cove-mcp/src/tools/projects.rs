//! The `projects` toolset (E21.2): kanban projects of repositories, organizations and users, their
//! columns and their cards. The rules (who may, which issue can be on which board, the order of cards and
//! the board version) are in `cove_core::projects`; the tools translate. Titles and descriptions are
//! user content and returned as [`Untrusted`].

use cove_core::issues::{IssueRef, IssueState};
use cove_core::projects::{
    self, AddCard, AddColumn, Board, Card, CardRef, CreateProject, MoveCard, MoveColumn, Project,
    ProjectColumn, ProjectOwner, ProjectScope, Slot, Template, UpdateColumn, UpdateProject,
};
use cove_core::repos::RepoRef;
use cove_core::{Access, ProjectCardId, ProjectColumnId, ProjectId, Scope, ScopeCategory, codes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::issues::{IssueDeleted, StateArg};
use super::orgs::OrgArg;
use super::shared::{RepositoryArg, check_confirm};
use super::users::UserArg;
use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];

/// The most bytes of a title or description in a result.
const TEXT_BYTES: usize = 500;
/// The most cards `get_project` returns in all columns together.
const BOARD_CARDS_TOTAL: usize = 60;

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "projects",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    LIST_PROJECTS,
    "list_projects",
    "List projects",
    "List the projects of one owner, newest first, one page at a time: give exactly one of repository, organization or user. Optionally only open or closed ones, or whose title contains text. Use get_project for the columns and cards.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    GET_PROJECT,
    "get_project",
    "Get a project",
    "Show a project with its version and its columns in order, each with its first cards (cards_per_column, 5 by default; at most 60 cards in all). Use list_project_cards to page through the cards of one column. The version is what if_version of the move tools takes.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    LIST_PROJECT_CARDS,
    "list_project_cards",
    "List the cards of a column",
    "List the cards of one column of a project in order, one page at a time. Cards of organization and user projects show only issues you may read.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    CREATE_PROJECT,
    "create_project",
    "Create a project",
    "Create a kanban project for exactly one owner (repository, organization or user) with a title, an optional description and a template: none (one column, Uncategorized) or basic_kanban (To Do, In Progress, Done). Needs write access to the owner's projects.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    UPDATE_PROJECT,
    "update_project",
    "Update a project",
    "Change the title or description of a project, and close it or reopen it with state. Its columns and cards stay; a closed project takes no new cards.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    DELETE_PROJECT,
    "delete_project",
    "Delete a project",
    "Delete a project with its columns and cards; the issues stay. Give confirm with the project's title. Nothing restores it.",
    Effect::Destructive { idempotent: false },
    WRITE_SCOPES
);
spec!(
    ADD_PROJECT_COLUMN,
    "add_project_column",
    "Add a column",
    "Add a column to a project with a title and an optional colour (#rrggbb). It goes to the end unless position top, after_column or before_column says where. Returns the column.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    UPDATE_PROJECT_COLUMN,
    "update_project_column",
    "Update a column",
    "Change the title or colour of a column, or make it the default column (default: true), which takes cards added without a column. Returns the column.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    MOVE_PROJECT_COLUMN,
    "move_project_column",
    "Move a column",
    "Move a column: to the top or bottom, or directly after or before another column. Pass if_version (from get_project) to refuse the move when the board changed since you read it.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    DELETE_PROJECT_COLUMN,
    "delete_project_column",
    "Delete a column",
    "Delete a column; its cards go to the default column. The default column cannot be deleted. Give confirm with the column's title.",
    Effect::Destructive { idempotent: false },
    WRITE_SCOPES
);
spec!(
    ADD_PROJECT_CARD,
    "add_project_card",
    "Put an issue on a project",
    "Put an issue or pull request on a project's board, in column (the default column when omitted), at the bottom unless position, after_card or before_card says where. The project must be able to hold it: a repository project takes issues of its repository, an organization or user project those of repositories that owner has. An issue already on the board stays unless column is given. Returns the card.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    MOVE_PROJECT_CARD,
    "move_project_card",
    "Move a card",
    "Move a card, given by card id or by repository and number, to a column and a place in it: top or bottom, or directly after_card or before_card. Pass if_version (from get_project) to refuse the move when the board changed since you read it. Returns the card.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    REMOVE_PROJECT_CARD,
    "remove_project_card",
    "Take an issue off a project",
    "Take a card off a project's board, given by card id or by repository and number. The issue stays. Returns a message.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_PROJECTS, list_projects)
        .add(GET_PROJECT, get_project)
        .add(LIST_PROJECT_CARDS, list_project_cards)
        .add(CREATE_PROJECT, create_project)
        .add(UPDATE_PROJECT, update_project)
        .add(DELETE_PROJECT, delete_project)
        .add(ADD_PROJECT_COLUMN, add_project_column)
        .add(UPDATE_PROJECT_COLUMN, update_project_column)
        .add(MOVE_PROJECT_COLUMN, move_project_column)
        .add(DELETE_PROJECT_COLUMN, delete_project_column)
        .add(ADD_PROJECT_CARD, add_project_card)
        .add(MOVE_PROJECT_CARD, move_project_card)
        .add(REMOVE_PROJECT_CARD, remove_project_card);
}

// ---------------------------------------------------------------------------------------------------
// Arguments

/// Where a card goes inside its column, in words.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PositionArg {
    Top,
    Bottom,
}

fn owner_of(
    repository: Option<RepositoryArg>,
    organization: Option<OrgArg>,
    user: Option<UserArg>,
) -> Result<ProjectOwner, ToolError> {
    match (repository, organization, user) {
        (Some(repository), None, None) => Ok(ProjectOwner::Repository(RepoRef::from(repository))),
        (None, Some(organization), None) => Ok(ProjectOwner::Organization(organization.into())),
        (None, None, Some(user)) => Ok(ProjectOwner::User(user.into())),
        (None, None, None) => Err(ToolError::invalid("repository", codes::REQUIRED)
            .with_message("Give repository, organization or user: the owner of the projects.")),
        _ => Err(ToolError::invalid("repository", codes::INVALID)
            .with_message("Give exactly one of repository, organization or user.")),
    }
}

/// A place: at most one of the three.
fn slot<T: Copy>(
    position: Option<PositionArg>,
    after: Option<T>,
    before: Option<T>,
    after_name: &'static str,
) -> Result<Slot<T>, ToolError> {
    match (position, after, before) {
        (None, None, None) => Ok(Slot::Bottom),
        (Some(PositionArg::Top), None, None) => Ok(Slot::Top),
        (Some(PositionArg::Bottom), None, None) => Ok(Slot::Bottom),
        (None, Some(after), None) => Ok(Slot::After(after)),
        (None, None, Some(before)) => Ok(Slot::Before(before)),
        _ => Err(ToolError::invalid(after_name, codes::INVALID)
            .with_message("Give at most one of position, after and before.")),
    }
}

fn card_of(
    card: Option<i64>,
    repository: Option<RepositoryArg>,
    number: Option<i64>,
) -> Result<CardRef, ToolError> {
    match (card, repository, number) {
        (Some(card), None, None) => Ok(CardRef::Id(ProjectCardId::new(card))),
        (None, Some(repository), Some(number)) => {
            Ok(CardRef::Issue(IssueRef::new(RepoRef::from(repository), number)))
        }
        _ => Err(ToolError::invalid("card", codes::REQUIRED)
            .with_message("Give card (an id), or repository and number of the issue.")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Output

/// A project.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProjectView {
    /// The project's id.
    pub id: i64,
    /// `repository`, `organization` or `user`.
    pub scope: &'static str,
    /// The name of the owner: of the organization or user, or of the repository's owner.
    pub owner: String,
    /// `owner/name` of the repository of a repository project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The title (user content).
    pub title: Untrusted,
    /// The description (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// The template it was created with: `none` or `basic_kanban`.
    pub template: &'static str,
    /// `open` or `closed`.
    pub state: StateArg,
    /// The version of the board: it counts up with every change of the project, its columns and cards.
    pub version: i64,
    /// Open issues on the board that you may read.
    pub open_issues: u64,
    /// Closed issues on the board that you may read.
    pub closed_issues: u64,
    /// When it was created (RFC 3339, UTC).
    pub created_at: String,
    /// The last change (RFC 3339, UTC).
    pub updated_at: String,
}

impl ToolOutput for ProjectView {}

impl From<Project> for ProjectView {
    fn from(project: Project) -> ProjectView {
        ProjectView {
            id: project.id.get(),
            scope: match project.scope {
                ProjectScope::Repository => "repository",
                ProjectScope::Organization => "organization",
                ProjectScope::User => "user",
            },
            repository: project
                .repository
                .map(|repository| format!("{}/{}", project.owner_name, repository.name)),
            owner: project.owner_name,
            title: Untrusted::bounded(&project.title, TEXT_BYTES),
            description: Untrusted::non_empty(&project.description)
                .map(|_| Untrusted::bounded(&project.description, TEXT_BYTES)),
            template: match project.template {
                Template::None => "none",
                Template::BasicKanban => "basic_kanban",
            },
            state: project.state.into(),
            version: project.version,
            open_issues: project.open_issues,
            closed_issues: project.closed_issues,
            created_at: project.created_at.to_string(),
            updated_at: project.updated_at.to_string(),
        }
    }
}

/// A column of a project.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ColumnView {
    /// The column's id.
    pub id: i64,
    /// The project's id.
    pub project: i64,
    /// The title (user content).
    pub title: Untrusted,
    /// The colour, `#rrggbb`; absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// The default column takes cards added without a column.
    pub is_default: bool,
}

impl ToolOutput for ColumnView {}

impl From<ProjectColumn> for ColumnView {
    fn from(column: ProjectColumn) -> ColumnView {
        ColumnView {
            id: column.id.get(),
            project: column.project.get(),
            title: Untrusted::bounded(&column.title, TEXT_BYTES),
            color: (!column.color.is_empty()).then_some(column.color),
            is_default: column.is_default,
        }
    }
}

/// A card: an issue or pull request in a column.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CardView {
    /// The card's id.
    pub id: i64,
    /// The project's id.
    pub project: i64,
    /// The id of the column it is in.
    pub column: i64,
    /// `owner/name` of the issue's repository.
    pub repository: String,
    /// The issue's number in the repository.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub item: &'static str,
    /// The issue's title (user content).
    pub title: Untrusted,
    /// `open` or `closed`.
    pub state: StateArg,
}

impl ToolOutput for CardView {}

impl From<Card> for CardView {
    fn from(card: Card) -> CardView {
        CardView {
            id: card.id.get(),
            project: card.project.get(),
            column: card.column.get(),
            repository: format!("{}/{}", card.issue.repository.owner, card.issue.repository.name),
            number: card.issue.number,
            item: match card.issue.kind {
                cove_core::issues::IssueKind::PullRequest => "pull_request",
                _ => "issue",
            },
            title: Untrusted::bounded(&card.issue.title, TEXT_BYTES),
            state: card.issue.state.into(),
        }
    }
}

/// A column of a board with its first cards.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BoardColumnView {
    /// The column.
    #[serde(flatten)]
    pub column: ColumnView,
    /// The first cards in order.
    pub cards: Vec<CardView>,
    /// More cards: pass this as cursor to list_project_cards with this column.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// A project with its columns.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BoardView {
    /// The project.
    #[serde(flatten)]
    pub project: ProjectView,
    /// The columns in order.
    pub columns: Vec<BoardColumnView>,
    /// Present when fewer cards are shown than there are, to fit the result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

impl ToolOutput for BoardView {}

impl From<Board> for BoardView {
    fn from(board: Board) -> BoardView {
        let mut left = BOARD_CARDS_TOTAL;
        let mut cut = false;
        let columns = board
            .columns
            .into_iter()
            .map(|column| {
                let mut cards = column.cards;
                let mut next_cursor = column.next_cursor.map(|cursor| cursor.as_str().to_owned());
                if cards.len() > left {
                    cards.truncate(left);
                    cut = true;
                    // No cursor of the service fits a shorter prefix; the model pages with
                    // list_project_cards from the start of the column.
                    next_cursor = None;
                }
                left -= cards.len();
                BoardColumnView {
                    column: column.column.into(),
                    cards: cards.into_iter().map(CardView::from).collect(),
                    next_cursor,
                }
            })
            .collect();
        BoardView {
            project: board.project.into(),
            columns,
            note: cut.then_some(
                "Some columns show fewer cards than they hold; list_project_cards pages through one column.",
            ),
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Projects

/// Input of `list_projects`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListProjectsInput {
    /// The owner, one of three: a repository (its numeric id, or `{"owner": ..., "name": ...}`).
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// The owner, one of three: an organization, by name or id.
    #[serde(default)]
    pub organization: Option<OrgArg>,
    /// The owner, one of three: a user, by name or id (only you may see your own projects).
    #[serde(default)]
    pub user: Option<UserArg>,
    /// `open` or `closed`; omit for both.
    #[serde(default)]
    pub state: Option<StateArg>,
    /// Only projects whose title contains this text (case does not matter).
    #[serde(default)]
    pub text: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most projects on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_projects(call: ToolCall, input: ListProjectsInput) -> Result<Listing<ProjectView>, ToolError> {
    let owner = owner_of(input.repository, input.organization, input.user)?;
    let state = input.state.map(IssueState::from);
    let text = input.text;
    call.page(
        input.cursor,
        input.limit,
        |page| {
            projects::list_projects(
                call.ctx(),
                call.actor(),
                owner.clone(),
                state,
                text.as_deref(),
                page,
            )
        },
        ProjectView::from,
    )
    .await
}

/// Input of `get_project`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetProjectInput {
    /// The project's id.
    pub project: i64,
    /// The most cards per column, 0 to 20; 5 when omitted.
    #[serde(default)]
    #[schemars(range(min = 0, max = 20))]
    pub cards_per_column: Option<u32>,
}

async fn get_project(call: ToolCall, input: GetProjectInput) -> Result<BoardView, ToolError> {
    let per_column = input.cards_per_column.unwrap_or(5).min(20);
    let id = ProjectId::new(input.project);
    if per_column == 0 {
        // The service shows at least one card per column; without cards the board is the project and its
        // columns.
        let mut board = projects::get_board(call.ctx(), call.actor(), id, Some(1)).await?;
        for column in &mut board.columns {
            column.cards.clear();
            column.next_cursor = None;
        }
        return Ok(board.into());
    }
    let board = projects::get_board(call.ctx(), call.actor(), id, Some(per_column)).await?;
    Ok(board.into())
}

/// Input of `list_project_cards`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListCardsInput {
    /// The project's id.
    pub project: i64,
    /// The column's id.
    pub column: i64,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most cards on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_project_cards(call: ToolCall, input: ListCardsInput) -> Result<Listing<CardView>, ToolError> {
    let (project, column) = (ProjectId::new(input.project), ProjectColumnId::new(input.column));
    call.page(
        input.cursor,
        input.limit,
        |page| projects::list_cards(call.ctx(), call.actor(), project, column, page),
        CardView::from,
    )
    .await
}

/// The template of a new project.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemplateArg {
    None,
    BasicKanban,
}

/// Input of `create_project`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateProjectInput {
    /// The owner, one of three: a repository (its numeric id, or `{"owner": ..., "name": ...}`).
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// The owner, one of three: an organization, by name or id.
    #[serde(default)]
    pub organization: Option<OrgArg>,
    /// The owner, one of three: a user, by name or id (only you may see your own projects).
    #[serde(default)]
    pub user: Option<UserArg>,
    /// The title: 1 to 255 characters on one line.
    pub title: String,
    /// A description, at most 65,536 characters.
    #[serde(default)]
    pub description: Option<String>,
    /// `none` (one column, Uncategorized; the default) or `basic_kanban` (To Do, In Progress, Done).
    #[serde(default)]
    pub template: Option<TemplateArg>,
}

async fn create_project(call: ToolCall, input: CreateProjectInput) -> Result<ProjectView, ToolError> {
    let owner = owner_of(input.repository, input.organization, input.user)?;
    let project = projects::create_project(
        call.ctx(),
        call.actor(),
        CreateProject {
            owner,
            title: input.title,
            description: input.description.unwrap_or_default(),
            template: match input.template {
                None | Some(TemplateArg::None) => Template::None,
                Some(TemplateArg::BasicKanban) => Template::BasicKanban,
            },
        },
    )
    .await?;
    Ok(project.into())
}

/// Input of `update_project`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateProjectInput {
    /// The project's id.
    pub project: i64,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new description; an empty string removes it.
    #[serde(default)]
    pub description: Option<String>,
    /// `closed` closes the project, `open` reopens it.
    #[serde(default)]
    pub state: Option<StateArg>,
}

async fn update_project(call: ToolCall, input: UpdateProjectInput) -> Result<ProjectView, ToolError> {
    let id = ProjectId::new(input.project);
    let mut project = projects::update_project(
        call.ctx(),
        call.actor(),
        UpdateProject {
            project: id,
            title: input.title,
            description: input.description,
        },
    )
    .await?;
    match input.state {
        Some(StateArg::Closed) => project = projects::close_project(call.ctx(), call.actor(), id).await?,
        Some(StateArg::Open) => project = projects::reopen_project(call.ctx(), call.actor(), id).await?,
        None => {}
    }
    Ok(project.into())
}

/// Input of `delete_project`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteProjectInput {
    /// The project's id.
    pub project: i64,
    /// The project's title, to confirm which one goes. A wrong title changes nothing.
    pub confirm: String,
}

async fn delete_project(call: ToolCall, input: DeleteProjectInput) -> Result<IssueDeleted, ToolError> {
    let id = ProjectId::new(input.project);
    let project = projects::get_project(call.ctx(), call.actor(), id).await?;
    check_confirm(&input.confirm, &project.title)?;
    projects::delete_project(call.ctx(), call.actor(), id).await?;
    Ok(IssueDeleted {
        message: format!(
            "Project {} is deleted with its columns and cards; the issues stay. create_project makes a new one.",
            project.title
        ),
    })
}

// ---------------------------------------------------------------------------------------------------
// Columns

/// Input of `add_project_column`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddColumnInput {
    /// The project's id.
    pub project: i64,
    /// The title: 1 to 100 characters on one line.
    pub title: String,
    /// The colour, `#rrggbb` or `#rgb`.
    #[serde(default)]
    pub color: Option<String>,
    /// `top` or `bottom` (default).
    #[serde(default)]
    pub position: Option<PositionArg>,
    /// Put the column directly after this column (its id).
    #[serde(default)]
    pub after_column: Option<i64>,
    /// Put the column directly before this column (its id).
    #[serde(default)]
    pub before_column: Option<i64>,
}

async fn add_project_column(call: ToolCall, input: AddColumnInput) -> Result<ColumnView, ToolError> {
    let slot = slot(
        input.position,
        input.after_column.map(ProjectColumnId::new),
        input.before_column.map(ProjectColumnId::new),
        "after_column",
    )?;
    let column = projects::add_column(
        call.ctx(),
        call.actor(),
        AddColumn {
            project: ProjectId::new(input.project),
            title: input.title,
            color: input.color.unwrap_or_default(),
            slot,
        },
    )
    .await?;
    Ok(column.into())
}

/// Input of `update_project_column`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateColumnInput {
    /// The project's id.
    pub project: i64,
    /// The column's id.
    pub column: i64,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new colour (`#rrggbb`); an empty string removes it.
    #[serde(default)]
    pub color: Option<String>,
    /// `true` makes it the default column. To change the default, set it on another column.
    #[serde(default)]
    pub default: Option<bool>,
}

async fn update_project_column(call: ToolCall, input: UpdateColumnInput) -> Result<ColumnView, ToolError> {
    let column = projects::update_column(
        call.ctx(),
        call.actor(),
        UpdateColumn {
            project: ProjectId::new(input.project),
            column: ProjectColumnId::new(input.column),
            title: input.title,
            color: input.color,
            is_default: input.default,
        },
    )
    .await
    .map_err(|e| ToolError::from(e).rename_field("is_default", "default"))?;
    Ok(column.into())
}

/// Input of `move_project_column`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveColumnInput {
    /// The project's id.
    pub project: i64,
    /// The column's id.
    pub column: i64,
    /// `top` or `bottom`.
    #[serde(default)]
    pub position: Option<PositionArg>,
    /// Put the column directly after this column (its id).
    #[serde(default)]
    pub after_column: Option<i64>,
    /// Put the column directly before this column (its id).
    #[serde(default)]
    pub before_column: Option<i64>,
    /// The version of the board you read (get_project); a newer board refuses the move.
    #[serde(default)]
    pub if_version: Option<i64>,
}

async fn move_project_column(call: ToolCall, input: MoveColumnInput) -> Result<ColumnView, ToolError> {
    let slot = slot(
        input.position,
        input.after_column.map(ProjectColumnId::new),
        input.before_column.map(ProjectColumnId::new),
        "after_column",
    )?;
    let column = projects::move_column(
        call.ctx(),
        call.actor(),
        MoveColumn {
            project: ProjectId::new(input.project),
            column: ProjectColumnId::new(input.column),
            slot,
            if_version: input.if_version,
        },
    )
    .await
    .map_err(|e| ToolError::from(e).rename_field("position", "after_column or before_column"))?;
    Ok(column.into())
}

/// Input of `delete_project_column`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteColumnInput {
    /// The project's id.
    pub project: i64,
    /// The column's id.
    pub column: i64,
    /// The column's title, to confirm which one goes. A wrong title changes nothing.
    pub confirm: String,
}

async fn delete_project_column(call: ToolCall, input: DeleteColumnInput) -> Result<IssueDeleted, ToolError> {
    let (project, column) = (ProjectId::new(input.project), ProjectColumnId::new(input.column));
    let board = projects::get_board(call.ctx(), call.actor(), project, Some(1)).await?;
    let found = board
        .columns
        .into_iter()
        .find(|c| c.column.id == column)
        .ok_or(cove_core::Error::NotFound)?;
    check_confirm(&input.confirm, &found.column.title)?;
    projects::delete_column(call.ctx(), call.actor(), project, column).await?;
    Ok(IssueDeleted {
        message: format!(
            "Column {} is deleted; its cards moved to the default column.",
            found.column.title
        ),
    })
}

// ---------------------------------------------------------------------------------------------------
// Cards

/// Input of `add_project_card`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddCardInput {
    /// The project's id.
    pub project: i64,
    /// The repository of the issue: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's (or pull request's) number in the repository.
    pub number: i64,
    /// The column's id; the default column when omitted.
    #[serde(default)]
    pub column: Option<i64>,
    /// `top` or `bottom` (default).
    #[serde(default)]
    pub position: Option<PositionArg>,
    /// Put the card directly after this card (its id).
    #[serde(default)]
    pub after_card: Option<i64>,
    /// Put the card directly before this card (its id).
    #[serde(default)]
    pub before_card: Option<i64>,
}

async fn add_project_card(call: ToolCall, input: AddCardInput) -> Result<CardView, ToolError> {
    let slot = slot(
        input.position,
        input.after_card.map(ProjectCardId::new),
        input.before_card.map(ProjectCardId::new),
        "after_card",
    )?;
    let card = projects::add_card(
        call.ctx(),
        call.actor(),
        AddCard {
            project: ProjectId::new(input.project),
            issue: IssueRef::new(RepoRef::from(input.repository), input.number),
            column: input.column.map(ProjectColumnId::new),
            slot,
        },
    )
    .await?;
    Ok(card.into())
}

/// Input of `move_project_card`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveCardInput {
    /// The project's id.
    pub project: i64,
    /// The card's id (from an earlier result); or instead give repository and number.
    #[serde(default)]
    pub card: Option<i64>,
    /// Instead of card: the repository of the issue, its numeric id or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// Instead of card: the issue's number in the repository.
    #[serde(default)]
    pub number: Option<i64>,
    /// The id of the column it goes to (the same column to reorder).
    pub column: i64,
    /// `top` or `bottom` (default).
    #[serde(default)]
    pub position: Option<PositionArg>,
    /// Put the card directly after this card (its id).
    #[serde(default)]
    pub after_card: Option<i64>,
    /// Put the card directly before this card (its id).
    #[serde(default)]
    pub before_card: Option<i64>,
    /// The version of the board you read (get_project); a newer board refuses the move.
    #[serde(default)]
    pub if_version: Option<i64>,
}

async fn move_project_card(call: ToolCall, input: MoveCardInput) -> Result<CardView, ToolError> {
    let slot = slot(
        input.position,
        input.after_card.map(ProjectCardId::new),
        input.before_card.map(ProjectCardId::new),
        "after_card",
    )?;
    let card = projects::move_card(
        call.ctx(),
        call.actor(),
        MoveCard {
            project: ProjectId::new(input.project),
            card: card_of(input.card, input.repository, input.number)?,
            column: ProjectColumnId::new(input.column),
            slot,
            if_version: input.if_version,
        },
    )
    .await
    .map_err(|e| ToolError::from(e).rename_field("position", "after_card or before_card"))?;
    Ok(card.into())
}

/// Input of `remove_project_card`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveCardInput {
    /// The project's id.
    pub project: i64,
    /// The card's id (from an earlier result); or instead give repository and number.
    #[serde(default)]
    pub card: Option<i64>,
    /// Instead of card: the repository of the issue, its numeric id or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// Instead of card: the issue's number in the repository.
    #[serde(default)]
    pub number: Option<i64>,
}

async fn remove_project_card(call: ToolCall, input: RemoveCardInput) -> Result<IssueDeleted, ToolError> {
    projects::remove_card(
        call.ctx(),
        call.actor(),
        ProjectId::new(input.project),
        card_of(input.card, input.repository, input.number)?,
    )
    .await?;
    Ok(IssueDeleted {
        message: "The card is off the board; the issue stays. add_project_card puts it back.".to_owned(),
    })
}
