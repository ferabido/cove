# Projects: the service for boards

Kanban projects live in `cove_core::projects` (E21.1; the issue integration E21.4, the MCP tools E21.2). This page is
for whoever builds a board on them (the web boards, E21.3). The rules are documented in the module
(`crates/cove-core/src/projects/mod.rs`, `access.rs`, `order.rs`); this is the API in short.

## Model

- A **project** belongs to a repository, an organization or a user (`ProjectOwner`), has a title, a
  description, a state (open or closed) and a template: `none` (one column "Uncategorized") or
  `basic_kanban` (To Do, In Progress, Done). Every project has exactly one **default column**: where a card
  lands that is added without a column.
- A **column** has a title, a colour (`#rrggbb` or empty), a place and the default flag.
- A **card** puts an issue (or pull request: both are rows of `issues`, `CardIssue::kind` says which) in a
  column. An issue is on a project at most once and may be on several. A repository project holds issues of
  its repository; an organization or user project those of repositories that organization or user owns.
- Permissions: repository projects follow the issues unit (read: whoever reads it; change: writers, not when
  archived); organization projects: read whoever sees the organization, change owners, administrators and
  members of a team with write access to issues; user projects: that user (and administrators). Everything
  else answers `NotFound`. A token needs `read:issue` / `write:issue`. Cards of organization and user
  projects are filtered per viewer: an issue the viewer may not read is not on their board and not counted.

## What a board needs

| Need | Call |
|---|---|
| The whole board in one call | `get_board(ctx, actor, project, cards_per_column)`: the `Project` with its `version`, and every column in order with up to `cards_per_column` (1 to 100, default 50) cards in order and a `next_cursor` per column |
| More cards of a column | `list_cards(ctx, actor, project, column, page)` (cursor paged) |
| Move or reorder a card | `move_card(MoveCard { project, card, column, slot, if_version })` returns the moved `Card` |
| Quick add | `add_card(AddCard { project, issue, column, slot })` |
| Edit columns | `add_column`, `update_column` (title, colour, `is_default: Some(true)`), `move_column`, `delete_column` (the cards go to the default column; the default column cannot be deleted) |
| The project itself | `create_project`, `get_project`, `list_projects`, `update_project`, `close_project`, `reopen_project`, `delete_project` |
| The issue side | `issue_projects(issue)` (which projects and columns), `list_candidate_projects(issue)` (open projects it can be put on and the actor may change) |

### Moving with neighbours

`Slot` says where in the column: `Top`, `Bottom`, `After(card)`, `Before(card)`. A drop sees the cards above
and below the place it dropped on; `Slot::between(above, below)` turns that into a slot (after `above` if
there is one, else before `below`, else the bottom of an empty column). The slot names the card's neighbours,
not an index, so a concurrent change elsewhere in the column does not shift the drop.

### Version (etag) and optimistic updates

`Project::version` counts every change of the project, its columns and its cards (it starts at 1). A client
sends the version it holds as `if_version` with `move_card` or `move_column`: if anything changed since,
the call fails with `Conflict` `stale_board` and changes nothing; the client reloads the board and applies
the move again. Without `if_version` the move applies to the board as it is; a slot that names a card that
is no longer in the target column is `stale_board` as well. Every move returns the card; read the new
version with `get_project` or `get_board`. A move to the place the card already holds changes nothing and
does not count the version.

An optimistic UI therefore: moves the card locally, calls `move_card` with the last known `version`,
on success keeps its picture and takes the next board version from the next read (or sends no
`if_version` for rapid successive drops), on `stale_board` fetches `get_board` and redraws. The events
`project.card_moved` etc. (`cove_core::events`) say what changed for live updates.

### Ordering

Columns and cards have integer positions with large gaps; a move writes one position (the middle between
the neighbours) and, when no room is left, renumbers the column in the same transaction. Write
transactions run one after the other, so concurrent moves are applied in some order, each relative to its
neighbours at that moment, and never lose, duplicate or interleave cards. Tested in
`crates/cove-core/src/tests/projects.rs` (`concurrent_moves_lose_nothing_and_keep_one_order`).

### Limits

At most 50 columns per project; titles 255 (project) and 100 (column) characters; `get_board` at most 100
cards per column; lists are cursor paged.

## Issue integration (E21.4)

- `IssueQuery::project` filters issue lists to the cards of a project, `no_project` to issues on no project.
- `bulk_update_issues` takes `add_to_project` and `remove_from_project`.
- The timeline of an issue records `project_added`, `project_moved` (another column) and `project_removed`
  with the title of the project and the columns as they were; the entries stay when the project is deleted.
