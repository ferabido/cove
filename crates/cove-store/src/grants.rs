//! The SQL of what a user holds on a repository besides owning it, in one place: their collaborator role,
//! owning the organization that owns it (membership of its owners team), membership of that
//! organization, and the levels of their teams there (E05.10, E05.11, E05.12; migration
//! `0012_teams.sql`). The repository queries (`crate::repos`), the discovery searches, the organization
//! queries (`crate::orgs`) and the holders of restricted tokens (`crate::tokens::restricted_to`) read the
//! grants through these definitions; `cove-core` decides what they mean.
//!
//! The macros give SQL text for static queries, with the arguments as literals (`"r.id"`, `"$2"`).
//! Queries built at run time use the `push_*` functions, which take the same macros with the markers
//! `{org}` (a column) and `{user}` (bound once per use), so every definition exists once.

use sqlx::QueryBuilder;
use sqlx::sqlite::Sqlite;

use crate::ids::UserId;

/// `EXISTS (...)`: the user `$user` owns the organization `$org`: they are in its owners team (SQL
/// expressions as literals, such as `"r.owner_id"` and `"$2"`). A `NULL` user owns nothing; for a user
/// as `$org` it is false.
macro_rules! org_owner_sql {
    ($org:literal, $user:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM team_members og JOIN teams ot ON ot.id = og.team_id \
             WHERE ot.organization_id = ",
            $org,
            " AND ot.role = 'owner' AND og.user_id = ",
            $user,
            ")"
        )
    };
}

/// `EXISTS (...)`: the user `$user` is a member of the organization `$org`: in at least one of its
/// teams (kept in `organization_members`).
macro_rules! org_member_sql {
    ($org:literal, $user:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM organization_members om WHERE om.organization_id = ",
            $org,
            " AND om.user_id = ",
            $user,
            ")"
        )
    };
}

/// `FROM ... WHERE ...` over the teams `gt` of the organization `$owner` that have `$user` as a member and
/// cover the repository `$repo` (all repositories, or the repository in their list). Continue with
/// `AND ...` conditions on `gt`.
macro_rules! team_cover_sql {
    ($repo:literal, $owner:literal, $user:literal) => {
        concat!(
            " FROM team_members gm JOIN teams gt ON gt.id = gm.team_id WHERE gm.user_id = ",
            $user,
            " AND gt.organization_id = ",
            $owner,
            " AND (gt.includes_all_repositories = 1 OR EXISTS (SELECT 1 FROM team_repositories gr \
             WHERE gr.team_id = gt.id AND gr.repository_id = ",
            $repo,
            "))"
        )
    };
}

/// `(SELECT MAX(gt.<column>) ...)`: the highest access of the teams of `$user` covering `$repo` in one
/// unit column (`NULL` without such a team).
macro_rules! team_unit_sql {
    ($column:literal, $repo:literal, $owner:literal, $user:literal) => {
        concat!(
            "(SELECT MAX(gt.",
            $column,
            ")",
            team_cover_sql!($repo, $owner, $user),
            ")"
        )
    };
}

/// The columns of `crate::repos::RepoGrants` (`collaborator_role`, `org_owner`, `org_member`,
/// `team_admin`, `team_code`, `team_issues`, `team_pull_requests`, `team_releases`, `team_wiki`) of the
/// user `$user` on the repository `$repo` owned by `$owner` (SQL expressions as literals). One argument:
/// the repository is `r`, the user the given expression (a `NULL` user holds nothing).
macro_rules! grant_columns {
    ($user:literal) => {
        grant_columns!("r.id", "r.owner_id", $user)
    };
    ($repo:literal, $owner:literal, $user:literal) => {
        concat!(
            "(SELECT c.role FROM repository_collaborators c WHERE c.repository_id = ",
            $repo,
            " AND c.user_id = ",
            $user,
            ") AS collaborator_role, ",
            org_owner_sql!($owner, $user),
            " AS org_owner, ",
            org_member_sql!($owner, $user),
            " AS org_member, EXISTS (SELECT 1",
            team_cover_sql!($repo, $owner, $user),
            " AND gt.role IN ('admin', 'owner')) AS team_admin, ",
            team_unit_sql!("unit_code", $repo, $owner, $user),
            " AS team_code, ",
            team_unit_sql!("unit_issues", $repo, $owner, $user),
            " AS team_issues, ",
            team_unit_sql!("unit_pull_requests", $repo, $owner, $user),
            " AS team_pull_requests, ",
            team_unit_sql!("unit_releases", $repo, $owner, $user),
            " AS team_releases, ",
            team_unit_sql!("unit_wiki", $repo, $owner, $user),
            " AS team_wiki"
        )
    };
}

/// `EXISTS (...)`: a team of `$user` covering `$repo` lets them read the unit column `$column` (the list
/// filter's part of the teams: `unit_code` is what `Wanted::REPOSITORY` asks for).
macro_rules! team_reads_unit_sql {
    ($column:literal, $repo:literal, $owner:literal, $user:literal) => {
        concat!(
            "EXISTS (SELECT 1",
            team_cover_sql!($repo, $owner, $user),
            " AND gt.",
            $column,
            " > 0)"
        )
    };
}

/// Appends `template` with `{org}` replaced by `org` and each `{user}` bound to `user`. Only constants
/// reach the SQL text; the user is always bound.
fn push_template(query: &mut QueryBuilder<Sqlite>, template: &str, org: &str, user: Option<UserId>) {
    let text = template.replace("{org}", org);
    let mut parts = text.split("{user}");
    if let Some(first) = parts.next() {
        query.push(first);
    }
    for part in parts {
        query.push_bind(user).push(part);
    }
}

/// Appends [`grant_columns!`] for repositories `r` and the bound user `viewer`, for queries built at run
/// time.
pub(crate) fn push_grant_columns(query: &mut QueryBuilder<Sqlite>, viewer: Option<UserId>) {
    push_template(
        query,
        grant_columns!("r.id", "{org}", "{user}"),
        "r.owner_id",
        viewer,
    );
}

/// Appends `org_owner_sql!` for the organization `org_column` and the bound user.
pub(crate) fn push_org_owner(query: &mut QueryBuilder<Sqlite>, org_column: &'static str, user: UserId) {
    query.push(" ");
    push_template(query, org_owner_sql!("{org}", "{user}"), org_column, Some(user));
}

/// Appends `org_member_sql!` for the organization `org_column` and the bound user.
pub(crate) fn push_org_member(query: &mut QueryBuilder<Sqlite>, org_column: &'static str, user: UserId) {
    query.push(" ");
    push_template(query, org_member_sql!("{org}", "{user}"), org_column, Some(user));
}

/// Appends `team_reads_unit_sql!` for repositories `r` and the bound user. `unit` is the team's unit
/// (`code`, `issues`, `pull_requests`).
pub(crate) fn push_team_reads_unit(query: &mut QueryBuilder<Sqlite>, user: UserId, unit: TeamUnit) {
    query.push(" ");
    let template = match unit {
        TeamUnit::Code => team_reads_unit_sql!("unit_code", "r.id", "{org}", "{user}"),
        TeamUnit::Issues => team_reads_unit_sql!("unit_issues", "r.id", "{org}", "{user}"),
        TeamUnit::PullRequests => team_reads_unit_sql!("unit_pull_requests", "r.id", "{org}", "{user}"),
    };
    push_template(query, template, "r.owner_id", Some(user));
}

/// The unit of a team that a list filter asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamUnit {
    /// The git data (repository lists).
    Code,
    /// Issues.
    Issues,
    /// Pull requests.
    PullRequests,
}

/// Appends `<owner> AS viewer_owner, <member> AS viewer_member` for organizations `u` and the bound
/// viewer (the columns of `crate::orgs::OrgRow`).
pub(crate) fn push_org_viewer_columns(query: &mut QueryBuilder<Sqlite>, viewer: Option<UserId>) {
    query.push(" ");
    push_template(
        query,
        concat!(
            org_owner_sql!("{org}", "{user}"),
            " AS viewer_owner, ",
            org_member_sql!("{org}", "{user}"),
            " AS viewer_member"
        ),
        "u.id",
        viewer,
    );
}
