//! Organizations (migrations `0011_organizations.sql`, `0012_teams.sql`): rows of `users` with
//! `kind = 'organization'`, their members (`organization_members`; the owners are the members of the
//! owners team, see [`crate::teams`]) and the old names of renamed owners (`owner_redirects`).
//!
//! Rules (name forms, who may see or change an organization) live in `cove-core`; this module only
//! stores and finds rows. Users and organizations share one namespace: the unique index on
//! `users.lower_name` holds for both kinds (check with [`crate::users::name_taken`]). Rows are read with
//! what one user (the viewer) holds on the organization: owning it, being a member.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::grants::{push_org_member, push_org_viewer_columns};
use crate::ids::{TeamId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;
use crate::users::like_prefix;

/// The columns of [`OrgRow`] for `FROM users u` and the viewer bound as `$p` (a literal such as `"$2"`).
macro_rules! org_columns {
    ($p:literal) => {
        concat!(
            "u.id, u.name, u.lower_name, u.display_name, u.description, u.website, u.visibility, \
             u.created_at, u.updated_at, ",
            org_owner_sql!("u.id", $p),
            " AS viewer_owner, ",
            org_member_sql!("u.id", $p),
            " AS viewer_member"
        )
    };
}

/// An organization as stored, with what the viewer of the query holds on it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct OrgRow {
    /// The id (a user id: organizations are rows of `users`).
    pub id: UserId,
    /// The name as given.
    pub name: String,
    /// The name in lowercase (unique among users and organizations).
    pub lower_name: String,
    /// The display name (Gitea's full name), empty when not given.
    pub display_name: String,
    /// The description, empty when not given.
    pub description: String,
    /// The website (an http or https URL), empty when not given.
    pub website: String,
    /// `public`, `limited` or `private`.
    pub visibility: String,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// The viewer owns it.
    #[sqlx(try_from = "Flag")]
    pub viewer_owner: bool,
    /// The viewer is a member (in one of its teams).
    #[sqlx(try_from = "Flag")]
    pub viewer_member: bool,
}

/// An organization to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewOrg<'a> {
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The display name.
    pub display_name: &'a str,
    /// The description.
    pub description: &'a str,
    /// The website.
    pub website: &'a str,
    /// `public`, `limited` or `private`.
    pub visibility: &'a str,
    /// Creation time (also the first `updated_at`).
    pub now: Timestamp,
}

/// Inserts an organization with its (empty) owners team and returns its id. A name taken by a user or an organization is
/// [`StoreError::Conflict`]; check with [`crate::users::name_taken`] first.
pub async fn insert(tx: &mut WriteTx, org: &NewOrg<'_>) -> Result<UserId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO users (name, lower_name, email, lower_email, display_name, is_admin, state, \
         password_hash, created_at, updated_at, kind, visibility, description, website) \
         VALUES ($1, $2, '', '', $3, 0, 'active', NULL, $4, $4, 'organization', $5, $6, $7) RETURNING id",
    )
    .bind(org.name)
    .bind(org.lower_name)
    .bind(org.display_name)
    .bind(org.now)
    .bind(org.visibility)
    .bind(org.description)
    .bind(org.website)
    .fetch_one(&mut *tx)
    .await?;
    crate::teams::insert_owners_team(tx, id, org.now).await?;
    Ok(id)
}

/// The organization with this id, read for `viewer`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: UserId,
    viewer: Option<UserId>,
) -> Result<Option<OrgRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        org_columns!("$2"),
        " FROM users u WHERE u.id = $1 AND u.kind = 'organization'"
    ))
    .bind(id)
    .bind(viewer)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The organization with this lowercase name, read for `viewer`. Old names of a renamed organization lead
/// to it ([`add_owner_redirect`]); the row has the current name.
pub async fn get_by_lower_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_name: &str,
    viewer: Option<UserId>,
) -> Result<Option<OrgRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        org_columns!("$2"),
        " FROM users u WHERE u.kind = 'organization' AND u.id = COALESCE(\
         (SELECT o.id FROM users o WHERE o.lower_name = $1), \
         (SELECT x.owner_id FROM owner_redirects x WHERE x.lower_name = $1))"
    ))
    .bind(lower_name)
    .bind(viewer)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The changeable fields of an organization, written together by [`update`].
#[derive(Clone, Copy, Debug)]
pub struct OrgUpdate<'a> {
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The display name.
    pub display_name: &'a str,
    /// The description.
    pub description: &'a str,
    /// The website.
    pub website: &'a str,
    /// `public`, `limited` or `private`.
    pub visibility: &'a str,
    /// The time of the change.
    pub now: Timestamp,
}

/// Writes the changeable fields of an organization. [`StoreError::NotFound`] when there is no such
/// organization, [`StoreError::Conflict`] when a user or another organization has the new name.
pub async fn update(tx: &mut WriteTx, id: UserId, org: &OrgUpdate<'_>) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE users SET name = $2, lower_name = $3, display_name = $4, description = $5, website = $6, \
         visibility = $7, updated_at = $8 WHERE id = $1 AND kind = 'organization'",
    )
    .bind(id)
    .bind(org.name)
    .bind(org.lower_name)
    .bind(org.display_name)
    .bind(org.description)
    .bind(org.website)
    .bind(org.visibility)
    .bind(org.now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes an organization with its owners, its old names and the transfers to it.
/// [`StoreError::NotFound`] when there is no such organization, [`StoreError::ForeignKey`] while it owns
/// repositories (check with [`has_repositories`] first).
pub async fn delete(tx: &mut WriteTx, id: UserId) -> Result<(), StoreError> {
    let done = sqlx::query("DELETE FROM users WHERE id = $1 AND kind = 'organization'")
        .bind(id)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Whether the owner `id` owns at least one repository.
pub async fn has_repositories<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: UserId,
) -> Result<bool, StoreError> {
    let has = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM repositories WHERE owner_id = $1)")
        .bind(id)
        .fetch_one(executor)
        .await?;
    Ok(has)
}

/// Makes `user` an owner of the organization `org`: a member of its owners team (and so of the
/// organization). One who is already is [`StoreError::Conflict`].
pub async fn add_owner(
    tx: &mut WriteTx,
    org: UserId,
    user: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    let team = crate::teams::owners_team(&mut *tx, org)
        .await?
        .ok_or(StoreError::NotFound)?;
    crate::teams::add_member(tx, team.id, org, user, now).await
}

/// Whether `user` owns the organization `org`.
pub async fn is_owner<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
    user: UserId,
) -> Result<bool, StoreError> {
    let owns = sqlx::query_scalar(concat!("SELECT ", org_owner_sql!("$1", "$2")))
        .bind(org)
        .bind(user)
        .fetch_one(executor)
        .await?;
    Ok(owns)
}

/// What a user holds on an organization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Membership {
    /// They own it.
    #[sqlx(try_from = "Flag")]
    pub owner: bool,
    /// They are a member (in one of its teams).
    #[sqlx(try_from = "Flag")]
    pub member: bool,
    /// One of their teams may create repositories owned by it (the owners team may).
    #[sqlx(try_from = "Flag")]
    pub may_create: bool,
}

/// What `user` holds on the organization `org` (all false for a user as `org`). One query.
pub async fn membership<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
    user: UserId,
) -> Result<Membership, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        org_owner_sql!("$1", "$2"),
        " AS owner, ",
        org_member_sql!("$1", "$2"),
        " AS member, EXISTS (SELECT 1 FROM team_members cm JOIN teams ct ON ct.id = cm.team_id \
         WHERE ct.organization_id = $1 AND cm.user_id = $2 AND ct.can_create_repositories = 1) AS may_create"
    ))
    .bind(org)
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(row)
}

/// Lets the old owner name `lower_name` lead to `owner` (after a rename), replacing a redirect of that
/// name to another owner.
// Ported from Gitea (MIT), models/user/redirect.go (`NewUserRedirect`), see THIRD-PARTY-NOTICES.md.
pub async fn add_owner_redirect(
    tx: &mut WriteTx,
    lower_name: &str,
    owner: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO owner_redirects (lower_name, owner_id, created_at) VALUES ($1, $2, $3) \
         ON CONFLICT (lower_name) DO UPDATE SET owner_id = excluded.owner_id, created_at = excluded.created_at",
    )
    .bind(lower_name)
    .bind(owner)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Drops the redirect of the old owner name `lower_name`, if there is one (a user or an organization
/// takes the name). Returns whether there was one.
// Ported from Gitea (MIT), models/user/redirect.go (`DeleteUserRedirect`), see THIRD-PARTY-NOTICES.md.
pub async fn delete_owner_redirect(tx: &mut WriteTx, lower_name: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM owner_redirects WHERE lower_name = $1")
        .bind(lower_name)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Which organizations a list may show; decided by `cove-core`, applied here in SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrgsVisible {
    /// Every organization.
    All,
    /// Public organizations only (anonymous visitors).
    Public,
    /// What a signed-in user sees: public and limited organizations, and those they belong to.
    SignedIn(UserId),
}

/// Appends the conditions that restrict a query over `users u` (organizations) to what an actor may
/// see: the SQL twin of `cove_core::orgs::policy::sees`.
pub(crate) fn push_org_visibility(query: &mut QueryBuilder<Db>, visible: OrgsVisible) {
    match visible {
        OrgsVisible::All => {}
        OrgsVisible::Public => {
            query.push(" AND u.visibility = 'public'");
        }
        OrgsVisible::SignedIn(user) => {
            query.push(" AND (u.visibility IN ('public', 'limited') OR");
            push_org_member(query, "u.id", user);
            query.push(")");
        }
    }
}

/// The start of a query for [`OrgRow`] rows of organizations read for `viewer`, with `WHERE` and the
/// kind for the conditions to follow. Shared by [`list`] and the discovery search.
pub(crate) fn select_orgs(viewer: Option<UserId>) -> QueryBuilder<Db> {
    let mut query = QueryBuilder::<Db>::new(
        "SELECT u.id, u.name, u.lower_name, u.display_name, u.description, u.website, u.visibility, \
         u.created_at, u.updated_at,",
    );
    push_org_viewer_columns(&mut query, viewer);
    query.push(" FROM users u WHERE u.kind = 'organization'");
    query
}

/// The filter and position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListOrgs<'a> {
    /// The organizations the actor may see.
    pub visible: OrgsVisible,
    /// The user whose ownership and membership are read with each row.
    pub viewer: Option<UserId>,
    /// Only organizations this user belongs to.
    pub member: Option<UserId>,
    /// With `member`: only those where the membership is public.
    pub public_membership_only: bool,
    /// Only names starting with this lowercase prefix.
    pub lower_name_prefix: Option<&'a str>,
    /// Only names after this lowercase name (the cursor).
    pub after: Option<&'a str>,
    /// At most this many rows.
    pub limit: u32,
}

/// Organizations ordered by lowercase name.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListOrgs<'_>,
) -> Result<Vec<OrgRow>, StoreError> {
    let mut query = select_orgs(filter.viewer);
    push_org_visibility(&mut query, filter.visible);
    if let Some(member) = filter.member {
        query.push(" AND");
        push_org_member(&mut query, "u.id", member);
        if filter.public_membership_only {
            query
                .push(
                    " AND EXISTS (SELECT 1 FROM organization_members om WHERE om.organization_id = u.id \
                     AND om.is_public = 1 AND om.user_id = ",
                )
                .push_bind(member)
                .push(")");
        }
    }
    if let Some(prefix) = filter.lower_name_prefix {
        query
            .push(" AND u.lower_name LIKE ")
            .push_bind(like_prefix(prefix))
            .push(" ESCAPE '\\'");
    }
    if let Some(after) = filter.after {
        query.push(" AND u.lower_name > ").push_bind(after);
    }
    query
        .push(" ORDER BY u.lower_name LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// A member of an organization.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct OrgMemberRow {
    /// The user.
    pub id: UserId,
    /// Their name.
    pub name: String,
    /// Their name in lowercase (the order and the cursor).
    pub lower_name: String,
    /// Their display name.
    pub display_name: String,
    /// Everyone who sees the organization may see the membership.
    #[sqlx(try_from = "Flag")]
    pub is_public: bool,
    /// They own the organization.
    #[sqlx(try_from = "Flag")]
    pub is_owner: bool,
    /// When they became a member.
    pub created_at: Timestamp,
}

/// The members of `org` ordered by lowercase name, after the name `after`; only public memberships when
/// `public_only`; at most `limit`.
pub async fn list_members<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
    public_only: bool,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<OrgMemberRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT u.id, u.name, u.lower_name, u.display_name, m.is_public, ",
        org_owner_sql!("m.organization_id", "m.user_id"),
        " AS is_owner, m.created_at FROM organization_members m JOIN users u ON u.id = m.user_id \
         WHERE m.organization_id = "
    ));
    query.push_bind(org);
    if public_only {
        query.push(" AND m.is_public = 1");
    }
    if let Some(after) = after {
        query.push(" AND u.lower_name > ").push_bind(after);
    }
    query
        .push(" ORDER BY u.lower_name LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Whether the membership of `user` in `org` is public (`None`: no member).
pub async fn member_is_public<'e>(
    executor: impl Executor<'e, Database = Db>,
    org: UserId,
    user: UserId,
) -> Result<Option<bool>, StoreError> {
    let row: Option<Flag> = sqlx::query_scalar(
        "SELECT is_public FROM organization_members WHERE organization_id = $1 AND user_id = $2",
    )
    .bind(org)
    .bind(user)
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|flag| flag.0))
}

/// Makes the membership of `user` in `org` public or concealed. [`StoreError::NotFound`] when they are
/// no member.
pub async fn set_member_public(
    tx: &mut WriteTx,
    org: UserId,
    user: UserId,
    is_public: bool,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE organization_members SET is_public = $3 WHERE organization_id = $1 AND user_id = $2",
    )
    .bind(org)
    .bind(user)
    .bind(flag(is_public))
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Takes `user` out of every team of `org` and out of the organization; returns the teams they were in,
/// ordered by id (empty: they were no member).
pub async fn remove_member(tx: &mut WriteTx, org: UserId, user: UserId) -> Result<Vec<TeamId>, StoreError> {
    let mut teams: Vec<TeamId> = sqlx::query_scalar(
        "DELETE FROM team_members WHERE user_id = $2 AND team_id IN \
         (SELECT id FROM teams WHERE organization_id = $1) RETURNING team_id",
    )
    .bind(org)
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM organization_members WHERE organization_id = $1 AND user_id = $2")
        .bind(org)
        .bind(user)
        .execute(tx)
        .await?;
    teams.sort();
    Ok(teams)
}
