//! Projects (migrations `0044_projects.sql`, `0045_project_cards.sql`, `0046_project_timeline.sql`): the
//! kanban boards of repositories, organizations and users, their columns and their cards.
//!
//! Rules (who may do what, templates, validation, which issue may be on which board) live in
//! `cove-core::projects`; this module stores and finds rows. The order of columns and cards is the order
//! of `(position, id)`: [`Ordered`] names the two tables that have it, and the functions that go with
//! it (neighbours, renumbering) work on both.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{AssertSqlSafe, Executor, QueryBuilder};

use crate::error::StoreError;
use crate::grants::TeamUnit;
use crate::ids::{IssueId, ProjectCardId, ProjectColumnId, ProjectId, RepoId, TimelineId, UserId};
use crate::issues::Where;
use crate::repos::push_visibility_for;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The spacing of positions: fresh and renumbered rows are this far apart.
pub const POSITION_GAP: i64 = 1 << 20;

/// The columns of [`ProjectRow`], for `FROM projects p`.
const PROJECT_FROM: &str = "SELECT p.id, p.scope, p.repository_id, p.owner_id, p.title, p.description, \
    p.template, p.is_closed, p.closed_at, p.creator_id, p.version, p.created_at, p.updated_at, \
    r.name AS repository_name, ro.name AS repository_owner_name, ro.id AS repository_owner_id, \
    o.name AS owner_name \
    FROM projects p LEFT JOIN repositories r ON r.id = p.repository_id \
    LEFT JOIN users ro ON ro.id = r.owner_id LEFT JOIN users o ON o.id = p.owner_id";

/// A project as stored, with the names of its owner.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ProjectRow {
    /// The id.
    pub id: ProjectId,
    /// `repository`, `organization` or `user`.
    pub scope: String,
    /// The repository of a repository project.
    pub repository_id: Option<RepoId>,
    /// The organization or user of an organization or user project.
    pub owner_id: Option<UserId>,
    /// The title.
    pub title: String,
    /// The description; empty when not given.
    pub description: String,
    /// `none` or `basic_kanban`.
    pub template: String,
    /// Closed.
    #[sqlx(try_from = "Flag")]
    pub is_closed: bool,
    /// When it was closed.
    pub closed_at: Option<Timestamp>,
    /// Who created it.
    pub creator_id: Option<UserId>,
    /// The version of the board: counts every change of the project, its columns and its cards.
    pub version: i64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// The name of the repository of a repository project.
    pub repository_name: Option<String>,
    /// The name of the owner of that repository.
    pub repository_owner_name: Option<String>,
    /// The owner of that repository.
    pub repository_owner_id: Option<UserId>,
    /// The name of the organization or user of the other projects.
    pub owner_name: Option<String>,
}

/// A new project for [`insert`].
#[derive(Clone, Copy, Debug)]
pub struct NewProject<'a> {
    /// `repository`, `organization` or `user`.
    pub scope: &'a str,
    /// The repository (repository scope).
    pub repository_id: Option<RepoId>,
    /// The organization or user (the other scopes).
    pub owner_id: Option<UserId>,
    /// The title.
    pub title: &'a str,
    /// The description.
    pub description: &'a str,
    /// `none` or `basic_kanban`.
    pub template: &'a str,
    /// Who creates it.
    pub creator_id: Option<UserId>,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts an open project at version 1.
pub async fn insert(tx: &mut WriteTx, project: &NewProject<'_>) -> Result<ProjectId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO projects (scope, repository_id, owner_id, title, description, template, is_closed, \
         creator_id, version, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, 0, $7, 1, $8, $8) \
         RETURNING id",
    )
    .bind(project.scope)
    .bind(project.repository_id)
    .bind(project.owner_id)
    .bind(project.title)
    .bind(project.description)
    .bind(project.template)
    .bind(project.creator_id)
    .bind(project.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The project with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ProjectId,
) -> Result<Option<ProjectRow>, StoreError> {
    let row = sqlx::query_as(AssertSqlSafe(format!("{PROJECT_FROM} WHERE p.id = $1")))
        .bind(id)
        .fetch_optional(executor)
        .await?;
    Ok(row)
}

/// Whose projects [`list`] shows.
#[derive(Clone, Copy, Debug)]
pub enum Owner {
    /// The projects of a repository.
    Repository(RepoId),
    /// The projects of an organization or user (`scope` `organization` or `user`).
    Account(UserId),
}

/// The filter and position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListProjects<'a> {
    /// Whose projects.
    pub owner: Owner,
    /// `Some(false)`: open ones, `Some(true)`: closed ones.
    pub closed: Option<bool>,
    /// Only titles that contain this lowercase text.
    pub text: Option<&'a str>,
    /// Only projects with an id below this (newest first).
    pub before: Option<ProjectId>,
    /// At most this many rows.
    pub limit: u32,
}

/// The projects of an owner, newest first (by id).
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListProjects<'_>,
) -> Result<Vec<ProjectRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(PROJECT_FROM);
    match filter.owner {
        Owner::Repository(repo) => {
            query.push(" WHERE p.repository_id = ").push_bind(repo);
        }
        Owner::Account(owner) => {
            query.push(" WHERE p.owner_id = ").push_bind(owner);
        }
    }
    push_project_filter(&mut query, filter.closed, filter.text, filter.before);
    query
        .push(" ORDER BY p.id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

fn push_project_filter(
    query: &mut QueryBuilder<Db>,
    closed: Option<bool>,
    text: Option<&str>,
    before: Option<ProjectId>,
) {
    if let Some(closed) = closed {
        query.push(" AND p.is_closed = ").push_bind(flag(closed));
    }
    if let Some(text) = text {
        query
            .push(" AND instr(lower(p.title), ")
            .push_bind(text.to_owned())
            .push(") > 0");
    }
    if let Some(before) = before {
        query.push(" AND p.id < ").push_bind(before);
    }
}

/// The projects an issue of `repository`, owned by `owner`, can be put on: the open projects of the
/// repository and of its owner (organization or user), newest first, at most `limit`.
pub async fn candidates<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    owner: UserId,
    limit: u32,
) -> Result<Vec<ProjectRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(PROJECT_FROM);
    query
        .push(" WHERE p.is_closed = 0 AND (p.repository_id = ")
        .push_bind(repository)
        .push(" OR (p.repository_id IS NULL AND p.owner_id = ")
        .push_bind(owner)
        .push(")) ORDER BY p.id DESC LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// What [`update`] writes.
#[derive(Clone, Copy, Debug)]
pub struct ProjectUpdate<'a> {
    /// The title.
    pub title: &'a str,
    /// The description.
    pub description: &'a str,
    /// The time of the change.
    pub now: Timestamp,
}

/// Changes title and description and counts a new version.
pub async fn update(tx: &mut WriteTx, id: ProjectId, project: &ProjectUpdate<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE projects SET title = $2, description = $3, version = version + 1, updated_at = $4 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(project.title)
    .bind(project.description)
    .bind(project.now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Closes or reopens a project and counts a new version.
pub async fn set_closed(
    tx: &mut WriteTx,
    id: ProjectId,
    closed: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE projects SET is_closed = $2, closed_at = CASE WHEN $2 = 1 THEN $3 ELSE NULL END, \
         version = version + 1, updated_at = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(flag(closed))
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Counts a new version of the board (a column or card changed).
pub async fn bump(tx: &mut WriteTx, id: ProjectId, now: Timestamp) -> Result<i64, StoreError> {
    let version = sqlx::query_scalar(
        "UPDATE projects SET version = version + 1, updated_at = $2 WHERE id = $1 RETURNING version",
    )
    .bind(id)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(version)
}

/// Deletes a project with its columns and cards (the timeline entries keep its title).
pub async fn delete(tx: &mut WriteTx, id: ProjectId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM projects WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Columns

/// A column as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ColumnRow {
    /// The id.
    pub id: ProjectColumnId,
    /// The project.
    pub project_id: ProjectId,
    /// The title.
    pub title: String,
    /// The colour, `#rrggbb`, or empty.
    pub color: String,
    /// The sort key inside the project.
    pub position: i64,
    /// The default column.
    #[sqlx(try_from = "Flag")]
    pub is_default: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

const COLUMN_SELECT: &str = "SELECT c.id, c.project_id, c.title, c.color, c.position, c.is_default, \
    c.created_at, c.updated_at FROM project_columns c";

/// A new column for [`insert_column`].
#[derive(Clone, Copy, Debug)]
pub struct NewColumn<'a> {
    /// The project.
    pub project_id: ProjectId,
    /// The title.
    pub title: &'a str,
    /// The colour.
    pub color: &'a str,
    /// The sort key.
    pub position: i64,
    /// The default column.
    pub is_default: bool,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a column.
pub async fn insert_column(tx: &mut WriteTx, column: &NewColumn<'_>) -> Result<ProjectColumnId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO project_columns (project_id, title, color, position, is_default, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING id",
    )
    .bind(column.project_id)
    .bind(column.title)
    .bind(column.color)
    .bind(column.position)
    .bind(flag(column.is_default))
    .bind(column.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// A column of a project.
pub async fn get_column<'e>(
    executor: impl Executor<'e, Database = Db>,
    project: ProjectId,
    id: ProjectColumnId,
) -> Result<Option<ColumnRow>, StoreError> {
    let row = sqlx::query_as(AssertSqlSafe(format!(
        "{COLUMN_SELECT} WHERE c.project_id = $1 AND c.id = $2"
    )))
    .bind(project)
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The columns of a project in order.
pub async fn columns<'e>(
    executor: impl Executor<'e, Database = Db>,
    project: ProjectId,
) -> Result<Vec<ColumnRow>, StoreError> {
    let rows = sqlx::query_as(AssertSqlSafe(format!(
        "{COLUMN_SELECT} WHERE c.project_id = $1 ORDER BY c.position, c.id"
    )))
    .bind(project)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// The default column of a project.
pub async fn default_column<'e>(
    executor: impl Executor<'e, Database = Db>,
    project: ProjectId,
) -> Result<Option<ColumnRow>, StoreError> {
    let row = sqlx::query_as(AssertSqlSafe(format!(
        "{COLUMN_SELECT} WHERE c.project_id = $1 AND c.is_default = 1 ORDER BY c.position, c.id LIMIT 1"
    )))
    .bind(project)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// What [`update_column`] writes.
#[derive(Clone, Copy, Debug)]
pub struct ColumnUpdate<'a> {
    /// The title.
    pub title: &'a str,
    /// The colour.
    pub color: &'a str,
    /// The time of the change.
    pub now: Timestamp,
}

/// Changes title and colour of a column.
pub async fn update_column(
    tx: &mut WriteTx,
    id: ProjectColumnId,
    column: &ColumnUpdate<'_>,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE project_columns SET title = $2, color = $3, updated_at = $4 WHERE id = $1")
        .bind(id)
        .bind(column.title)
        .bind(column.color)
        .bind(column.now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Makes `id` the only default column of its project.
pub async fn set_default_column(
    tx: &mut WriteTx,
    project: ProjectId,
    id: ProjectColumnId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE project_columns SET is_default = CASE WHEN id = $2 THEN 1 ELSE 0 END, updated_at = $3 \
         WHERE project_id = $1 AND (is_default = 1 OR id = $2)",
    )
    .bind(project)
    .bind(id)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes a column; its cards go with it unless they were moved before.
pub async fn delete_column(tx: &mut WriteTx, id: ProjectColumnId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM project_columns WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Cards

/// A card with the issue it holds, as read for a board.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CardRow {
    /// The id.
    pub id: ProjectCardId,
    /// The project.
    pub project_id: ProjectId,
    /// The column.
    pub column_id: ProjectColumnId,
    /// The sort key inside the column.
    pub position: i64,
    /// Who put it there.
    pub created_by: Option<UserId>,
    /// Creation time.
    pub created_at: Timestamp,
    /// The issue (or pull request).
    pub issue_id: IssueId,
    /// Its repository.
    pub repository_id: RepoId,
    /// The name of the owner of that repository.
    pub owner_name: String,
    /// The name of that repository.
    pub repository_name: String,
    /// Its number.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub kind: String,
    /// Its title.
    pub title: String,
    /// Closed.
    #[sqlx(try_from = "Flag")]
    pub is_closed: bool,
}

const CARD_FROM: &str = "SELECT k.id, k.project_id, k.column_id, k.position, k.created_by, k.created_at, \
    k.issue_id, i.repository_id, u.name AS owner_name, r.name AS repository_name, i.number, i.kind, i.title, \
    i.is_closed FROM project_cards k JOIN issues i ON i.id = k.issue_id \
    JOIN repositories r ON r.id = i.repository_id JOIN users u ON u.id = r.owner_id WHERE 1 = 1";

/// A bare card row, for moving and removing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct BareCard {
    /// The id.
    pub id: ProjectCardId,
    /// The project.
    pub project_id: ProjectId,
    /// The column.
    pub column_id: ProjectColumnId,
    /// The issue.
    pub issue_id: IssueId,
    /// The sort key inside the column.
    pub position: i64,
}

/// A card of a project by id.
pub async fn get_card<'e>(
    executor: impl Executor<'e, Database = Db>,
    project: ProjectId,
    id: ProjectCardId,
) -> Result<Option<BareCard>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, project_id, column_id, issue_id, position FROM project_cards \
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The card of an issue in a project.
pub async fn card_of_issue<'e>(
    executor: impl Executor<'e, Database = Db>,
    project: ProjectId,
    issue: IssueId,
) -> Result<Option<BareCard>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, project_id, column_id, issue_id, position FROM project_cards \
         WHERE project_id = $1 AND issue_id = $2",
    )
    .bind(project)
    .bind(issue)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The cards of an issue (one per project it is in).
pub async fn cards_of_issue<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
) -> Result<Vec<BareCard>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT id, project_id, column_id, issue_id, position FROM project_cards WHERE issue_id = $1 \
         ORDER BY project_id",
    )
    .bind(issue)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Inserts a card.
pub async fn insert_card(
    tx: &mut WriteTx,
    project: ProjectId,
    column: ProjectColumnId,
    issue: IssueId,
    position: i64,
    created_by: Option<UserId>,
    now: Timestamp,
) -> Result<ProjectCardId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO project_cards (project_id, column_id, issue_id, position, created_by, created_at, \
         updated_at) VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING id",
    )
    .bind(project)
    .bind(column)
    .bind(issue)
    .bind(position)
    .bind(created_by)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Puts a card into a column at a position.
pub async fn place_card(
    tx: &mut WriteTx,
    id: ProjectCardId,
    column: ProjectColumnId,
    position: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE project_cards SET column_id = $2, position = $3, updated_at = $4 WHERE id = $1")
        .bind(id)
        .bind(column)
        .bind(position)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes a card.
pub async fn delete_card(tx: &mut WriteTx, id: ProjectCardId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM project_cards WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Moves every card of a column into another column, behind the cards already there, keeping their order.
pub async fn move_all_cards(
    tx: &mut WriteTx,
    from: ProjectColumnId,
    to: ProjectColumnId,
    now: Timestamp,
) -> Result<(), StoreError> {
    // Read the two bounds first: a subquery inside the UPDATE could see rows it moved already.
    let max_target: Option<i64> =
        sqlx::query_scalar("SELECT MAX(position) FROM project_cards WHERE column_id = $1")
            .bind(to)
            .fetch_one(&mut *tx)
            .await?;
    let min_source: Option<i64> =
        sqlx::query_scalar("SELECT MIN(position) FROM project_cards WHERE column_id = $1")
            .bind(from)
            .fetch_one(&mut *tx)
            .await?;
    let offset = max_target.unwrap_or(0).saturating_add(POSITION_GAP) - min_source.unwrap_or(0);
    sqlx::query("UPDATE project_cards SET position = position + $3, column_id = $2, updated_at = $4 WHERE column_id = $1")
        .bind(from)
        .bind(to)
        .bind(offset)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// How many cards a column holds (all of them, visible or not).
pub async fn card_count<'e>(
    executor: impl Executor<'e, Database = Db>,
    column: ProjectColumnId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar("SELECT count(*) FROM project_cards WHERE column_id = $1")
        .bind(column)
        .fetch_one(executor)
        .await?;
    Ok(n)
}

/// The cards of a column in order that `scope` shows, after the `(position, id)` of `after`.
pub async fn cards<'e>(
    executor: impl Executor<'e, Database = Db>,
    column: ProjectColumnId,
    scope: Where<'_>,
    after: Option<(i64, ProjectCardId)>,
    limit: u32,
) -> Result<Vec<CardRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(CARD_FROM);
    query.push(" AND k.column_id = ").push_bind(column);
    push_card_scope(&mut query, scope);
    if let Some((position, id)) = after {
        query
            .push(" AND (k.position, k.id) > (")
            .push_bind(position)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY k.position, k.id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// One card with its issue, if `scope` shows it.
pub async fn card<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ProjectCardId,
    scope: Where<'_>,
) -> Result<Option<CardRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(CARD_FROM);
    query.push(" AND k.id = ").push_bind(id);
    push_card_scope(&mut query, scope);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The conditions that limit cards to issues `scope` shows: one repository, or the repositories the actor
/// sees (issues by the issues unit, pull requests by the pull request unit).
fn push_card_scope(query: &mut QueryBuilder<Db>, scope: Where<'_>) {
    match scope {
        Where::Repository(repo) => {
            query.push(" AND i.repository_id = ").push_bind(repo);
        }
        Where::Visible { visible, only } => {
            query.push(" AND ((i.kind = 'issue' AND r.issues_enabled = 1");
            push_visibility_for(query, visible, only, TeamUnit::Issues);
            query.push(") OR (i.kind = 'pull_request' AND r.pull_requests_enabled = 1");
            push_visibility_for(query, visible, only, TeamUnit::PullRequests);
            query.push("))");
        }
    }
}

/// The open and closed issues of the cards of each given project that `scope` shows.
pub async fn counts<'e>(
    executor: impl Executor<'e, Database = Db>,
    projects: &[ProjectId],
    scope: Where<'_>,
) -> Result<Vec<(ProjectId, bool, i64)>, StoreError> {
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT k.project_id, i.is_closed, count(*) FROM project_cards k JOIN issues i ON i.id = k.issue_id \
         JOIN repositories r ON r.id = i.repository_id JOIN users u ON u.id = r.owner_id \
         WHERE k.project_id IN (",
    );
    let mut ids = query.separated(", ");
    for id in projects {
        ids.push_bind(*id);
    }
    query.push(")");
    push_card_scope(&mut query, scope);
    query.push(" GROUP BY k.project_id, i.is_closed");
    let rows: Vec<(ProjectId, Flag, i64)> = query.build_query_as().fetch_all(executor).await?;
    Ok(rows
        .into_iter()
        .map(|(project, closed, n)| (project, closed.0, n))
        .collect())
}

/// Whether the repository of the issue is owned by `owner`.
pub async fn issue_owned_by<'e>(
    executor: impl Executor<'e, Database = Db>,
    issue: IssueId,
    owner: UserId,
) -> Result<bool, StoreError> {
    let yes = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM issues i JOIN repositories r ON r.id = i.repository_id \
         WHERE i.id = $1 AND r.owner_id = $2)",
    )
    .bind(issue)
    .bind(owner)
    .fetch_one(executor)
    .await?;
    Ok(yes)
}

/// Whether a team of the organization that `user` is in has write access to the issues unit.
pub async fn team_writes_issues<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
    user: UserId,
) -> Result<bool, StoreError> {
    let yes = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM team_members m JOIN teams t ON t.id = m.team_id \
         WHERE t.organization_id = $1 AND m.user_id = $2 AND t.unit_issues >= 2)",
    )
    .bind(org)
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(yes)
}

// ---------------------------------------------------------------------------------------------------
// Order

/// A table whose rows are ordered by `(position, id)` inside a parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ordered {
    /// The columns of a project.
    Columns,
    /// The cards of a column.
    Cards,
}

impl Ordered {
    fn table(self) -> &'static str {
        match self {
            Self::Columns => "project_columns",
            Self::Cards => "project_cards",
        }
    }

    fn parent(self) -> &'static str {
        match self {
            Self::Columns => "project_id",
            Self::Cards => "column_id",
        }
    }
}

/// A row of an ordered table: its sort key and id.
pub type Spot = (i64, i64);

/// The `(position, id)` of a row, if it is in `parent`.
pub async fn spot_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    table: Ordered,
    parent: i64,
    id: i64,
) -> Result<Option<Spot>, StoreError> {
    let sql = format!(
        "SELECT position, id FROM {} WHERE {} = $1 AND id = $2",
        table.table(),
        table.parent()
    );
    Ok(sqlx::query_as(AssertSqlSafe(sql))
        .bind(parent)
        .bind(id)
        .fetch_optional(executor)
        .await?)
}

/// The first row of `parent` in order, leaving out the row `skip`.
pub async fn first_spot<'e>(
    executor: impl Executor<'e, Database = Db>,
    table: Ordered,
    parent: i64,
    skip: i64,
) -> Result<Option<Spot>, StoreError> {
    let sql = format!(
        "SELECT position, id FROM {} WHERE {} = $1 AND id <> $2 ORDER BY position, id LIMIT 1",
        table.table(),
        table.parent()
    );
    Ok(sqlx::query_as(AssertSqlSafe(sql))
        .bind(parent)
        .bind(skip)
        .fetch_optional(executor)
        .await?)
}

/// The last row of `parent` in order, leaving out the row `skip`.
pub async fn last_spot<'e>(
    executor: impl Executor<'e, Database = Db>,
    table: Ordered,
    parent: i64,
    skip: i64,
) -> Result<Option<Spot>, StoreError> {
    let sql = format!(
        "SELECT position, id FROM {} WHERE {} = $1 AND id <> $2 ORDER BY position DESC, id DESC LIMIT 1",
        table.table(),
        table.parent()
    );
    Ok(sqlx::query_as(AssertSqlSafe(sql))
        .bind(parent)
        .bind(skip)
        .fetch_optional(executor)
        .await?)
}

/// The row right after `spot` in order, leaving out the row `skip`.
pub async fn spot_after<'e>(
    executor: impl Executor<'e, Database = Db>,
    table: Ordered,
    parent: i64,
    spot: Spot,
    skip: i64,
) -> Result<Option<Spot>, StoreError> {
    let sql = format!(
        "SELECT position, id FROM {} WHERE {} = $1 AND id <> $4 AND (position, id) > ($2, $3) \
         ORDER BY position, id LIMIT 1",
        table.table(),
        table.parent()
    );
    Ok(sqlx::query_as(AssertSqlSafe(sql))
        .bind(parent)
        .bind(spot.0)
        .bind(spot.1)
        .bind(skip)
        .fetch_optional(executor)
        .await?)
}

/// The row right before `spot` in order, leaving out the row `skip`.
pub async fn spot_before<'e>(
    executor: impl Executor<'e, Database = Db>,
    table: Ordered,
    parent: i64,
    spot: Spot,
    skip: i64,
) -> Result<Option<Spot>, StoreError> {
    let sql = format!(
        "SELECT position, id FROM {} WHERE {} = $1 AND id <> $4 AND (position, id) < ($2, $3) \
         ORDER BY position DESC, id DESC LIMIT 1",
        table.table(),
        table.parent()
    );
    Ok(sqlx::query_as(AssertSqlSafe(sql))
        .bind(parent)
        .bind(spot.0)
        .bind(spot.1)
        .bind(skip)
        .fetch_optional(executor)
        .await?)
}

/// Renumbers the rows of `parent` in their order, [`POSITION_GAP`] apart, starting at one gap.
pub async fn renumber(tx: &mut WriteTx, table: Ordered, parent: i64) -> Result<(), StoreError> {
    let select = format!(
        "SELECT id FROM {} WHERE {} = $1 ORDER BY position, id",
        table.table(),
        table.parent()
    );
    let ids: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(select))
        .bind(parent)
        .fetch_all(&mut *tx)
        .await?;
    let update = format!("UPDATE {} SET position = $2 WHERE id = $1", table.table());
    let mut position = POSITION_GAP;
    for id in ids {
        sqlx::query(AssertSqlSafe(update.as_str()))
            .bind(id)
            .bind(position)
            .execute(&mut *tx)
            .await?;
        position += POSITION_GAP;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Timeline

/// A timeline entry about a project, for [`insert_entry`].
#[derive(Clone, Copy, Debug)]
pub struct NewProjectEntry<'a> {
    /// The issue.
    pub issue_id: IssueId,
    /// `project_added`, `project_moved` or `project_removed`.
    pub kind: &'a str,
    /// Who did it.
    pub actor_id: Option<UserId>,
    /// The project.
    pub project_id: ProjectId,
    /// Its title now.
    pub project_title: &'a str,
    /// The column before (moved, removed).
    pub from: Option<&'a str>,
    /// The column after (added, moved).
    pub to: Option<&'a str>,
    /// Creation time.
    pub now: Timestamp,
}

/// Appends an entry about a project to an issue's timeline.
pub async fn insert_entry(tx: &mut WriteTx, entry: &NewProjectEntry<'_>) -> Result<TimelineId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, old_value, new_value, project_id, \
         project_title, created_at, updated_at) VALUES ($1, $2, $3, '', $4, $5, $6, $7, $8, $8) RETURNING id",
    )
    .bind(entry.issue_id)
    .bind(entry.kind)
    .bind(entry.actor_id)
    .bind(entry.from)
    .bind(entry.to)
    .bind(entry.project_id)
    .bind(entry.project_title)
    .bind(entry.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Puts a column at a position.
pub async fn place_column(
    tx: &mut WriteTx,
    id: ProjectColumnId,
    position: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE project_columns SET position = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(position)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}
