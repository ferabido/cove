//! The SQL of what a user holds on a repository besides owning it, in one place: their collaborator role,
//! owning the organization that owns it, and membership of that organization (E05.10). The repository
//! queries (`crate::repos`), the discovery searches and the holders of restricted tokens
//! (`crate::tokens::restricted_to`) read the grants through these definitions; `cove-core` decides what
//! they mean.
//!
//! E05.11/E05.12 (teams and membership) change the definitions here: an owner becomes a member of the
//! owners team, a member anyone in a team of the organization, and the team levels join the grants.

use sqlx::QueryBuilder;
use sqlx::sqlite::Sqlite;

use crate::ids::UserId;

/// `EXISTS (...)`: the user `$user` owns the organization `$org` (SQL expressions as literals, such as
/// `"r.owner_id"` and `"$2"`). A `NULL` user owns nothing; for a user as `$org` it is false.
macro_rules! org_owner_sql {
    ($org:literal, $user:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM organization_owners g WHERE g.organization_id = ",
            $org,
            " AND g.user_id = ",
            $user,
            ")"
        )
    };
}

/// `EXISTS (...)`: the user `$user` is a member of the organization `$org`. Until teams arrive (E05.12)
/// the members are the owners.
macro_rules! org_member_sql {
    ($org:literal, $user:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM organization_owners m WHERE m.organization_id = ",
            $org,
            " AND m.user_id = ",
            $user,
            ")"
        )
    };
}

/// The columns of `crate::repos::RepoGrants` (`collaborator_role`, `org_owner`, `org_member`) of the user
/// `$user` on the repository `$repo` owned by `$owner` (SQL expressions as literals). One argument: the
/// repository is `r`, the user the given expression (a `NULL` user holds nothing).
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
            " AS org_member"
        )
    };
}

/// Appends [`grant_columns!`] for repositories `r` and the bound user `viewer`, for queries built at run
/// time. Keep it equal to the macro.
pub(crate) fn push_grant_columns(query: &mut QueryBuilder<Sqlite>, viewer: Option<UserId>) {
    query
        .push(
            "(SELECT c.role FROM repository_collaborators c \
             WHERE c.repository_id = r.id AND c.user_id = ",
        )
        .push_bind(viewer)
        .push(
            ") AS collaborator_role, \
             EXISTS (SELECT 1 FROM organization_owners g WHERE g.organization_id = r.owner_id AND g.user_id = ",
        )
        .push_bind(viewer)
        .push(
            ") AS org_owner, \
             EXISTS (SELECT 1 FROM organization_owners m WHERE m.organization_id = r.owner_id AND m.user_id = ",
        )
        .push_bind(viewer)
        .push(") AS org_member");
}

/// Appends `org_owner_sql!` for the organization `org_column` and the bound user.
pub(crate) fn push_org_owner(query: &mut QueryBuilder<Sqlite>, org_column: &'static str, user: UserId) {
    query
        .push(" EXISTS (SELECT 1 FROM organization_owners g WHERE g.organization_id = ")
        .push(org_column)
        .push(" AND g.user_id = ")
        .push_bind(user)
        .push(")");
}

/// Appends `org_member_sql!` for the organization `org_column` and the bound user.
pub(crate) fn push_org_member(query: &mut QueryBuilder<Sqlite>, org_column: &'static str, user: UserId) {
    query
        .push(" EXISTS (SELECT 1 FROM organization_owners m WHERE m.organization_id = ")
        .push(org_column)
        .push(" AND m.user_id = ")
        .push_bind(user)
        .push(")");
}
