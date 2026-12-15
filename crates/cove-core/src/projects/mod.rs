//! Projects (E21.1): kanban boards for repositories, organizations and users, with columns and cards.
//! Ported in behaviour from Gitea's projects (MIT, models/project, routers/web/repo/projects.go,
//! routers/api/v1/...), see THIRD-PARTY-NOTICES.md: the three owners, the two templates, the default
//! column that takes cards without a column, and "deleting a column moves its cards to the default
//! column".
//!
//! # Model
//!
//! - A [`Project`] belongs to a repository, an organization or a user ([`ProjectOwner`]), has a title, a
//!   description, a state (open or closed) and a [`Template`]: `none` (one default column
//!   "Uncategorized") or `basic_kanban` (To Do, In Progress, Done; To Do is the default).
//! - A [`ProjectColumn`] has a title, a colour and a place; exactly one column is the default.
//! - A [`Card`] is an issue or pull request in a column. The card names its issue by id (issues and pull
//!   requests are rows of one table), so a pull request needs no other design: it is a card whose
//!   [`CardIssue::kind`] is `pull_request`. An issue is on a project at most once, and may be on several
//!   projects. A repository project takes the issues of its repository; an organization or user project
//!   those of repositories owned by that organization or user.
//! - Columns and cards are ordered by sortable positions (see `order.rs`): moving costs one transaction,
//!   concurrent moves are applied one after the other and never lose or duplicate a card.
//!
//! # For a board (web or other clients)
//!
//! - [`get_board`] returns the project, its `version` and every column with its first cards in order
//!   (`next_cursor` per column continues with [`list_cards`]).
//! - [`move_card`] takes the target column and a [`Slot`] (`After(card)`, `Before(card)`, `Top`, `Bottom`;
//!   [`Slot::between`] builds one from the neighbours a drop saw) and an optional `if_version`: the
//!   `version` of the board the client holds. A client that sends it gets `Conflict`
//!   [`codes::STALE_BOARD`](crate::codes::STALE_BOARD) when anything on the board changed since, and reloads. Without it the move
//!   applies to the board as it is now; a neighbour that is no longer in the target column is
//!   `STALE_BOARD` as well. Every change of the project, a column or a card counts the version up and
//!   every call returns the new one.
//! - Reads and writes of one project never see half a change: each service call is one transaction.
//!
//! # Permissions
//!
//! See `access.rs`. Cards of organization and user projects are shown to a viewer only for issues they may
//! read. A closed project takes no new cards ([`codes::PROJECT_CLOSED`](crate::codes::PROJECT_CLOSED)) but can still be rearranged.
//!
//! # Events and timeline
//!
//! [`Event::ProjectCreated`](crate::Event::ProjectCreated), `ProjectUpdated`, `ProjectDeleted`, `ProjectColumnCreated`,
//! `ProjectColumnUpdated`, `ProjectColumnDeleted`, `ProjectCardAdded`, `ProjectCardMoved`,
//! `ProjectCardRemoved`; a call that changes nothing publishes nothing. The timeline of the issue records
//! `project_added`, `project_moved` (another column) and `project_removed` (E21.4).

mod access;
mod cards;
mod columns;
mod order;
mod project;

pub use access::{ProjectOwner, ProjectScope};
pub use cards::{
    AddCard, Board, BoardColumn, Card, CardIssue, CardRef, IssueProject, MoveCard, add_card, get_board,
    issue_projects, list_candidate_projects, list_cards, move_card, remove_card,
};
pub use columns::{
    AddColumn, MoveColumn, ProjectColumn, UpdateColumn, add_column, delete_column, move_column, update_column,
};
pub use order::Slot;
pub use project::{
    CreateProject, Project, ProjectRepository, Template, UpdateProject, can_change, close_project,
    create_project, delete_project, get_project, list_projects, reopen_project, update_project,
};

/// The most columns a project has.
pub const MAX_COLUMNS: usize = 50;
/// The longest title of a project, in characters.
pub const PROJECT_TITLE_MAX_LEN: usize = 255;
/// The longest description of a project, in characters.
pub const PROJECT_DESCRIPTION_MAX_LEN: usize = 65_536;
/// The longest title of a column, in characters.
pub const COLUMN_TITLE_MAX_LEN: usize = 100;
/// The most cards [`get_board`] returns per column.
pub const BOARD_CARDS_MAX: u32 = 100;
