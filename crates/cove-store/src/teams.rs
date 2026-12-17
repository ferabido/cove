//! Teams of organizations and their members and repositories (migration `0012_teams.sql`), and the
//! membership of organizations that follows from them (`organization_members`).
//!
//! A user is a member of an organization exactly while they are in one of its teams: [`add_member`]
//! and [`remove_member`] keep `organization_members` in step inside the same transaction, and
//! [`crate::orgs::remove_member`] takes a user out of every team of an organization at once. What a
//! team grants is read by the macros of `grants.rs`; the rules are in `cove_core::teams`.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{RepoId, TeamId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The name of the owners team every organization gets (Gitea's `Owners`).
pub const OWNERS_TEAM_NAME: &str = "Owners";

/// The columns of [`TeamRow`] for `FROM teams t`.
macro_rules! team_columns {
    () => {
        "t.id, t.organization_id, t.name, t.lower_name, t.description, t.role, t.unit_code, \
     t.unit_issues, t.unit_pull_requests, t.unit_releases, t.unit_wiki, t.includes_all_repositories, \
     t.can_create_repositories, t.created_at, t.updated_at"
    };
}

/// A team as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TeamRow {
    /// The id.
    pub id: TeamId,
    /// The organization it belongs to.
    pub organization_id: UserId,
    /// The name as given.
    pub name: String,
    /// The name in lowercase (unique within the organization).
    pub lower_name: String,
    /// The description, empty when not given.
    pub description: String,
    /// `read`, `write`, `admin` or `owner` (the owners team).
    pub role: String,
    /// The access to the code unit: 0 none, 1 read, 2 write.
    pub unit_code: i64,
    /// The access to the issues unit.
    pub unit_issues: i64,
    /// The access to the pull requests unit.
    pub unit_pull_requests: i64,
    /// The access to the releases unit.
    pub unit_releases: i64,
    /// The access to the wiki unit.
    pub unit_wiki: i64,
    /// It covers every repository of the organization (else those of its list).
    #[sqlx(try_from = "Flag")]
    pub includes_all_repositories: bool,
    /// Its members may create repositories owned by the organization.
    #[sqlx(try_from = "Flag")]
    pub can_create_repositories: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

/// The fields of a team written by [`insert`] and [`update`].
#[derive(Clone, Copy, Debug)]
pub struct TeamFields<'a> {
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The description.
    pub description: &'a str,
    /// `read`, `write` or `admin` (`owner` only for the owners team, made with the organization).
    pub role: &'a str,
    /// The access per content unit (0, 1, 2): code, issues, pull requests, releases, wiki.
    pub units: [i64; 5],
    /// It covers every repository of the organization.
    pub includes_all_repositories: bool,
    /// Its members may create repositories.
    pub can_create_repositories: bool,
    /// The time of the change (creation: also `created_at`).
    pub now: Timestamp,
}

/// Inserts a team of `org` and returns its id. [`StoreError::Conflict`] when the organization has a team
/// of that name (without regard to case).
pub async fn insert(tx: &mut WriteTx, org: UserId, team: &TeamFields<'_>) -> Result<TeamId, StoreError> {
    let [code, issues, pull_requests, releases, wiki] = team.units;
    let id = sqlx::query_scalar(
        "INSERT INTO teams (organization_id, name, lower_name, description, role, unit_code, unit_issues, \
         unit_pull_requests, unit_releases, unit_wiki, includes_all_repositories, can_create_repositories, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13) \
         RETURNING id",
    )
    .bind(org)
    .bind(team.name)
    .bind(team.lower_name)
    .bind(team.description)
    .bind(team.role)
    .bind(code)
    .bind(issues)
    .bind(pull_requests)
    .bind(releases)
    .bind(wiki)
    .bind(flag(team.includes_all_repositories))
    .bind(flag(team.can_create_repositories))
    .bind(team.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Inserts the owners team of a new organization (no members yet).
pub(crate) async fn insert_owners_team(
    tx: &mut WriteTx,
    org: UserId,
    now: Timestamp,
) -> Result<TeamId, StoreError> {
    let fields = TeamFields {
        name: OWNERS_TEAM_NAME,
        lower_name: "owners",
        description: "",
        role: "owner",
        units: [2; 5],
        includes_all_repositories: true,
        can_create_repositories: true,
        now,
    };
    insert(tx, org, &fields).await
}

/// Writes the fields of a team. [`StoreError::NotFound`] when there is no such team,
/// [`StoreError::Conflict`] when another team of the organization has the new name.
pub async fn update(tx: &mut WriteTx, id: TeamId, team: &TeamFields<'_>) -> Result<(), StoreError> {
    let [code, issues, pull_requests, releases, wiki] = team.units;
    let done = sqlx::query(
        "UPDATE teams SET name = $2, lower_name = $3, description = $4, role = $5, unit_code = $6, \
         unit_issues = $7, unit_pull_requests = $8, unit_releases = $9, unit_wiki = $10, \
         includes_all_repositories = $11, can_create_repositories = $12, updated_at = $13 WHERE id = $1",
    )
    .bind(id)
    .bind(team.name)
    .bind(team.lower_name)
    .bind(team.description)
    .bind(team.role)
    .bind(code)
    .bind(issues)
    .bind(pull_requests)
    .bind(releases)
    .bind(wiki)
    .bind(flag(team.includes_all_repositories))
    .bind(flag(team.can_create_repositories))
    .bind(team.now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes a team with its member and repository rows, and the organization membership of those who
/// were in no other team of the organization; returns those users, ordered by id.
pub async fn delete(tx: &mut WriteTx, team: &TeamRow) -> Result<Vec<UserId>, StoreError> {
    let members: Vec<UserId> =
        sqlx::query_scalar("SELECT user_id FROM team_members WHERE team_id = $1 ORDER BY user_id")
            .bind(team.id)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM teams WHERE id = $1")
        .bind(team.id)
        .execute(&mut *tx)
        .await?;
    let mut left = Vec::new();
    for user in members {
        if drop_membership_if_teamless(tx, team.organization_id, user).await? {
            left.push(user);
        }
    }
    Ok(left)
}

/// The team with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: TeamId,
) -> Result<Option<TeamRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        team_columns!(),
        " FROM teams t WHERE t.id = $1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The team of `org` with this lowercase name.
pub async fn get_by_lower_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
    lower_name: &str,
) -> Result<Option<TeamRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        team_columns!(),
        " FROM teams t WHERE t.organization_id = $1 AND t.lower_name = $2"
    ))
    .bind(org)
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The owners team of `org` (`None` for a user or no such organization).
pub async fn owners_team<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
) -> Result<Option<TeamRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        team_columns!(),
        " FROM teams t WHERE t.organization_id = $1 AND t.role = 'owner'"
    ))
    .bind(org)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The teams of `org` ordered by lowercase name, after the name `after`; only those `member` is in when
/// given; at most `limit`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
    member: Option<UserId>,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<TeamRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT ",
        team_columns!(),
        " FROM teams t WHERE t.organization_id = "
    ));
    query.push_bind(org);
    if let Some(member) = member {
        query
            .push(" AND EXISTS (SELECT 1 FROM team_members m WHERE m.team_id = t.id AND m.user_id = ")
            .push_bind(member)
            .push(")");
    }
    if let Some(after) = after {
        query.push(" AND t.lower_name > ").push_bind(after);
    }
    query
        .push(" ORDER BY t.lower_name LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The teams of `org` whose name (or, with `include_description`, description) contains `needle` (lowercase,
/// no wildcards), ordered by lowercase name, after the name `after`; at most `limit`.
pub async fn search<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    org: UserId,
    needle: &str,
    include_description: bool,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<TeamRow>, StoreError> {
    let escaped = needle
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped}%");
    let mut query = QueryBuilder::<Sqlite>::new(concat!(
        "SELECT ",
        team_columns!(),
        " FROM teams t WHERE t.organization_id = "
    ));
    query.push_bind(org);
    query
        .push(" AND (t.lower_name LIKE ")
        .push_bind(pattern.clone())
        .push(" ESCAPE '\\'");
    if include_description {
        query
            .push(" OR LOWER(t.description) LIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\'");
    }
    query.push(")");
    if let Some(after) = after {
        query.push(" AND t.lower_name > ").push_bind(after);
    }
    query
        .push(" ORDER BY t.lower_name LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The teams `user` is in, in every organization, by id after `after`; at most `limit`.
pub async fn list_of_member<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
    after: Option<i64>,
    limit: u32,
) -> Result<Vec<TeamRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(concat!(
        "SELECT ",
        team_columns!(),
        " FROM teams t WHERE EXISTS (SELECT 1 FROM team_members m WHERE m.team_id = t.id AND m.user_id = "
    ));
    query.push_bind(user).push(")");
    if let Some(after) = after {
        query.push(" AND t.id > ").push_bind(after);
    }
    query.push(" ORDER BY t.id LIMIT ").push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Whether `user` is in the team `team`.
pub async fn is_member<'e>(
    executor: impl Executor<'e, Database = Db>,
    team: TeamId,
    user: UserId,
) -> Result<bool, StoreError> {
    let is =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM team_members WHERE team_id = $1 AND user_id = $2)")
            .bind(team)
            .bind(user)
            .fetch_one(executor)
            .await?;
    Ok(is)
}

/// Whether the team has a member other than `user` (the check that keeps the last owner).
pub async fn has_other_member<'e>(
    executor: impl Executor<'e, Database = Db>,
    team: TeamId,
    user: UserId,
) -> Result<bool, StoreError> {
    let has =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM team_members WHERE team_id = $1 AND user_id <> $2)")
            .bind(team)
            .bind(user)
            .fetch_one(executor)
            .await?;
    Ok(has)
}

/// Puts `user` into the team `team` of the organization `org`, making them a member of the organization
/// (concealed) if they were not. [`StoreError::Conflict`] when they are in the team already.
pub async fn add_member(
    tx: &mut WriteTx,
    team: TeamId,
    org: UserId,
    user: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO team_members (team_id, user_id, created_at) VALUES ($1, $2, $3)")
        .bind(team)
        .bind(user)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO organization_members (organization_id, user_id, is_public, created_at) \
         VALUES ($1, $2, 0, $3) ON CONFLICT (organization_id, user_id) DO NOTHING",
    )
    .bind(org)
    .bind(user)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// What [`remove_member`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Removed {
    /// The user was in the team (else nothing changed).
    pub was_member: bool,
    /// It was their last team of the organization: they are no member of it any more.
    pub left_organization: bool,
}

/// Takes `user` out of the team `team` of the organization `org`, and out of the organization when it
/// was their last team there.
pub async fn remove_member(
    tx: &mut WriteTx,
    team: TeamId,
    org: UserId,
    user: UserId,
) -> Result<Removed, StoreError> {
    let done = sqlx::query("DELETE FROM team_members WHERE team_id = $1 AND user_id = $2")
        .bind(team)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Ok(Removed {
            was_member: false,
            left_organization: false,
        });
    }
    let left_organization = drop_membership_if_teamless(tx, org, user).await?;
    Ok(Removed {
        was_member: true,
        left_organization,
    })
}

/// Deletes the organization membership of `user` if they are in no team of `org`; returns whether it
/// did.
async fn drop_membership_if_teamless(
    tx: &mut WriteTx,
    org: UserId,
    user: UserId,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "DELETE FROM organization_members WHERE organization_id = $1 AND user_id = $2 AND NOT EXISTS \
         (SELECT 1 FROM team_members m JOIN teams t ON t.id = m.team_id \
         WHERE t.organization_id = $1 AND m.user_id = $2)",
    )
    .bind(org)
    .bind(user)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// A member of a team.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TeamMemberRow {
    /// The user.
    pub id: UserId,
    /// Their name.
    pub name: String,
    /// Their name in lowercase (the order and the cursor).
    pub lower_name: String,
    /// Their display name.
    pub display_name: String,
    /// When they joined the team.
    pub created_at: Timestamp,
}

/// The members of `team` ordered by lowercase name, after the name `after`; at most `limit`.
pub async fn list_members<'e>(
    executor: impl Executor<'e, Database = Db>,
    team: TeamId,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<TeamMemberRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(
        "SELECT u.id, u.name, u.lower_name, u.display_name, m.created_at FROM team_members m \
         JOIN users u ON u.id = m.user_id WHERE m.team_id = ",
    );
    query.push_bind(team);
    if let Some(after) = after {
        query.push(" AND u.lower_name > ").push_bind(after);
    }
    query
        .push(" ORDER BY u.lower_name LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Adds the repository `repo` to the list of `team`. [`StoreError::Conflict`] when it is there already.
pub async fn add_repository(
    tx: &mut WriteTx,
    team: TeamId,
    repo: RepoId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO team_repositories (team_id, repository_id, created_at) VALUES ($1, $2, $3)")
        .bind(team)
        .bind(repo)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Removes the repository `repo` from the list of `team`; returns whether it was there.
pub async fn remove_repository(tx: &mut WriteTx, team: TeamId, repo: RepoId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM team_repositories WHERE team_id = $1 AND repository_id = $2")
        .bind(team)
        .bind(repo)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Adds the new repository `repo` of `org` to the lists of the teams of `creator` there that may create
/// repositories and do not cover every repository anyway.
pub async fn add_to_creating_teams(
    tx: &mut WriteTx,
    org: UserId,
    creator: UserId,
    repo: RepoId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO team_repositories (team_id, repository_id, created_at) \
         SELECT t.id, $3, $4 FROM teams t JOIN team_members m ON m.team_id = t.id \
         WHERE t.organization_id = $1 AND m.user_id = $2 AND t.can_create_repositories = 1 \
         AND t.includes_all_repositories = 0",
    )
    .bind(org)
    .bind(creator)
    .bind(repo)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}
