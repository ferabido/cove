//! The `ref_protection_rules` and `ref_protection_allows` tables (migration `0086_ref_protection.sql`).
//!
//! Rules of protected branches and tags per repository and who may push or merge. What the rules mean is
//! in `cove_core::protection`; this module stores and finds rows.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::Executor;

use crate::error::StoreError;
use crate::ids::{ProtectionRuleId, RepoId, TeamId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

macro_rules! columns {
    () => {
        "id, repository_id, kind, pattern, restrict_push, require_pull_request, allow_force_push, \
     allow_deletion, required_approvals, dismiss_stale_approvals, block_on_changes_requested, restrict_merge, \
     required_contexts, require_up_to_date, enforce_admins, require_code_owner_reviews, require_signed_commits, created_by, created_at, updated_at"
    };
}

/// A rule as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RuleRow {
    /// The id.
    pub id: ProtectionRuleId,
    /// The repository.
    pub repository_id: RepoId,
    /// `branch` or `tag`.
    pub kind: String,
    /// The glob.
    pub pattern: String,
    /// Only the push list pushes directly.
    #[sqlx(try_from = "Flag")]
    pub restrict_push: bool,
    /// Changes arrive through pull requests only.
    #[sqlx(try_from = "Flag")]
    pub require_pull_request: bool,
    /// Force pushes are allowed.
    #[sqlx(try_from = "Flag")]
    pub allow_force_push: bool,
    /// Deleting is allowed.
    #[sqlx(try_from = "Flag")]
    pub allow_deletion: bool,
    /// Approvals a merge needs.
    pub required_approvals: i64,
    /// Approvals about an earlier head do not count.
    #[sqlx(try_from = "Flag")]
    pub dismiss_stale_approvals: bool,
    /// A live change request blocks the merge.
    #[sqlx(try_from = "Flag")]
    pub block_on_changes_requested: bool,
    /// Only the merge list merges.
    #[sqlx(try_from = "Flag")]
    pub restrict_merge: bool,
    /// The required status contexts, one pattern per line.
    pub required_contexts: String,
    /// The head must contain the base tip.
    #[sqlx(try_from = "Flag")]
    pub require_up_to_date: bool,
    /// Administrators are bound as well.
    #[sqlx(try_from = "Flag")]
    pub enforce_admins: bool,
    /// Every group of code owners that covers a changed file must approve (E11.29).
    #[sqlx(try_from = "Flag")]
    pub require_code_owner_reviews: bool,
    /// Every new commit of a push needs a verified signature (E20.7).
    #[sqlx(try_from = "Flag")]
    pub require_signed_commits: bool,
    /// Who made it.
    pub created_by: Option<UserId>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

/// The fields of a rule to store.
#[derive(Clone, Copy, Debug)]
pub struct RuleFields<'a> {
    /// `branch` or `tag`.
    pub kind: &'a str,
    /// The glob.
    pub pattern: &'a str,
    /// See [`RuleRow`].
    pub restrict_push: bool,
    /// See [`RuleRow`].
    pub require_pull_request: bool,
    /// See [`RuleRow`].
    pub allow_force_push: bool,
    /// See [`RuleRow`].
    pub allow_deletion: bool,
    /// See [`RuleRow`].
    pub required_approvals: i64,
    /// See [`RuleRow`].
    pub dismiss_stale_approvals: bool,
    /// See [`RuleRow`].
    pub block_on_changes_requested: bool,
    /// See [`RuleRow`].
    pub restrict_merge: bool,
    /// See [`RuleRow`].
    pub required_contexts: &'a str,
    /// See [`RuleRow`].
    pub require_up_to_date: bool,
    /// See [`RuleRow`].
    pub enforce_admins: bool,
    /// See [`RuleRow`].
    pub require_code_owner_reviews: bool,
    pub require_signed_commits: bool,
}

/// An entry of a push or merge list as stored, with the names for display.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct AllowRow {
    /// The rule.
    pub rule_id: ProtectionRuleId,
    /// `push` or `merge`.
    pub purpose: String,
    /// `user`, `team` or `role`.
    pub subject: String,
    /// The user.
    pub user_id: Option<UserId>,
    /// The user's name.
    pub user_name: Option<String>,
    /// The team.
    pub team_id: Option<TeamId>,
    /// The team's name.
    pub team_name: Option<String>,
    /// `write` or `admin`.
    pub role: Option<String>,
}

/// One entry to store.
#[derive(Clone, Copy, Debug)]
pub enum NewAllow<'a> {
    /// A user.
    User(UserId),
    /// A team.
    Team(TeamId),
    /// A role name (`write`, `admin`).
    Role(&'a str),
}

/// Stores a new rule.
pub async fn insert(
    tx: &mut WriteTx,
    repository: RepoId,
    fields: &RuleFields<'_>,
    by: Option<UserId>,
    now: Timestamp,
) -> Result<ProtectionRuleId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO ref_protection_rules (repository_id, kind, pattern, restrict_push, require_pull_request, \
         allow_force_push, allow_deletion, required_approvals, dismiss_stale_approvals, \
         block_on_changes_requested, restrict_merge, required_contexts, require_up_to_date, enforce_admins, \
         require_code_owner_reviews, require_signed_commits, created_by, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $18) RETURNING id",
    )
    .bind(repository)
    .bind(fields.kind)
    .bind(fields.pattern)
    .bind(flag(fields.restrict_push))
    .bind(flag(fields.require_pull_request))
    .bind(flag(fields.allow_force_push))
    .bind(flag(fields.allow_deletion))
    .bind(fields.required_approvals)
    .bind(flag(fields.dismiss_stale_approvals))
    .bind(flag(fields.block_on_changes_requested))
    .bind(flag(fields.restrict_merge))
    .bind(fields.required_contexts)
    .bind(flag(fields.require_up_to_date))
    .bind(flag(fields.enforce_admins))
    .bind(flag(fields.require_code_owner_reviews))
    .bind(flag(fields.require_signed_commits))
    .bind(by)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Replaces every field of a rule.
pub async fn update(
    tx: &mut WriteTx,
    id: ProtectionRuleId,
    fields: &RuleFields<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE ref_protection_rules SET pattern = $2, restrict_push = $3, require_pull_request = $4, \
         allow_force_push = $5, allow_deletion = $6, required_approvals = $7, dismiss_stale_approvals = $8, \
         block_on_changes_requested = $9, restrict_merge = $10, required_contexts = $11, \
         require_up_to_date = $12, enforce_admins = $13, require_code_owner_reviews = $14, require_signed_commits = $15, \
         updated_at = $16 WHERE id = $1",
    )
    .bind(id)
    .bind(fields.pattern)
    .bind(flag(fields.restrict_push))
    .bind(flag(fields.require_pull_request))
    .bind(flag(fields.allow_force_push))
    .bind(flag(fields.allow_deletion))
    .bind(fields.required_approvals)
    .bind(flag(fields.dismiss_stale_approvals))
    .bind(flag(fields.block_on_changes_requested))
    .bind(flag(fields.restrict_merge))
    .bind(fields.required_contexts)
    .bind(flag(fields.require_up_to_date))
    .bind(flag(fields.enforce_admins))
    .bind(flag(fields.require_code_owner_reviews))
    .bind(flag(fields.require_signed_commits))
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes a rule of the repository (its lists go with it); whether it existed.
pub async fn delete(tx: &mut WriteTx, repository: RepoId, id: ProtectionRuleId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM ref_protection_rules WHERE id = $1 AND repository_id = $2")
        .bind(id)
        .bind(repository)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// A rule of the repository.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    id: ProtectionRuleId,
) -> Result<Option<RuleRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM ref_protection_rules WHERE id = $1 AND repository_id = $2"
    ))
    .bind(id)
    .bind(repository)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The rules of a repository (of one kind, or both), by id, at most `limit`, after `after`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    kind: Option<&str>,
    after: Option<ProtectionRuleId>,
    limit: u32,
) -> Result<Vec<RuleRow>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM ref_protection_rules WHERE repository_id = $1 \
         AND ($2 IS NULL OR kind = $2) AND id > $3 ORDER BY id LIMIT $4"
    ))
    .bind(repository)
    .bind(kind)
    .bind(after.map_or(0, |a| a.get()))
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// How many rules of one kind a repository has.
pub async fn count<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    kind: &str,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM ref_protection_rules WHERE repository_id = $1 AND kind = $2",
        )
        .bind(repository)
        .bind(kind)
        .fetch_one(executor)
        .await?,
    )
}

/// The push and merge lists of every rule of a repository.
pub async fn allows<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<Vec<AllowRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT a.rule_id, a.purpose, a.subject, a.user_id, u.name AS user_name, a.team_id, \
         t.name AS team_name, a.role \
         FROM ref_protection_allows a JOIN ref_protection_rules r ON r.id = a.rule_id \
         LEFT JOIN users u ON u.id = a.user_id LEFT JOIN teams t ON t.id = a.team_id \
         WHERE r.repository_id = $1 ORDER BY a.rule_id, a.id",
    )
    .bind(repository)
    .fetch_all(executor)
    .await?)
}

/// Replaces one list (`push` or `merge`) of a rule.
pub async fn replace_allows(
    tx: &mut WriteTx,
    rule: ProtectionRuleId,
    purpose: &str,
    entries: &[NewAllow<'_>],
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM ref_protection_allows WHERE rule_id = $1 AND purpose = $2")
        .bind(rule)
        .bind(purpose)
        .execute(&mut *tx)
        .await?;
    for entry in entries {
        let (subject, user, team, role) = match *entry {
            NewAllow::User(id) => ("user", Some(id), None, None),
            NewAllow::Team(id) => ("team", None, Some(id), None),
            NewAllow::Role(role) => ("role", None, None, Some(role)),
        };
        sqlx::query(
            "INSERT INTO ref_protection_allows (rule_id, purpose, subject, user_id, team_id, role) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(rule)
        .bind(purpose)
        .bind(subject)
        .bind(user)
        .bind(team)
        .bind(role)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Whether `user` is in at least one of `teams`.
pub async fn in_any_team<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    teams: &[TeamId],
) -> Result<bool, StoreError> {
    if teams.is_empty() {
        return Ok(false);
    }
    let mut query =
        sqlx::QueryBuilder::<Db>::new("SELECT EXISTS (SELECT 1 FROM team_members WHERE user_id = ");
    query.push_bind(user).push(" AND team_id IN (");
    let mut list = query.separated(", ");
    for team in teams {
        list.push_bind(*team);
    }
    query.push("))");
    Ok(query.build_query_scalar().fetch_one(executor).await?)
}
