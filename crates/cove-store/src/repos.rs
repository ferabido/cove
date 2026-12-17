//! The `repositories` table (migrations `0004_repositories.sql`, `0008_permissions.sql`,
//! `0009_repository_settings.sql`) and the redirects of old repository names (`repository_redirects`,
//! 0009).
//!
//! Rules (name forms, who may see or change what, when a redirect is written or dropped, the order of
//! database and disk work) live in `cove-core`; this module only stores and finds rows. Rows are read
//! together with their owner's name, kind and visibility (the owner is a user or an organization,
//! `0011_organizations.sql`). Names are looked up by their lowercase form, which the caller computes; an
//! owner name also matches an old name of a renamed owner (`owner_redirects`).
//!
//! The access check of `cove-core` needs, besides the row, what the acting user holds on the repository
//! besides owning it ([`RepoGrants`]: their collaborator role, whether they own or belong to the
//! organization that owns it, their teams' levels per unit). The `*_with_grants` functions and
//! [`list`] read both in one query, for the user passed as `viewer` (the SQL is in `crate::grants`).

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::grants::{TeamUnit, push_grant_columns, push_org_member, push_org_owner, push_team_reads_unit};
use crate::ids::{RepoId, TeamId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;
use crate::users::like_prefix;

/// The columns of [`RepoRow`], in its order, for `FROM repositories r JOIN users u ON u.id = r.owner_id`.
/// A macro, so the queries that are not built at run time stay `&'static str` (`concat!`).
macro_rules! repo_columns {
    () => {
        "r.id, r.owner_id, u.name AS owner_name, u.kind AS owner_kind, u.visibility AS owner_visibility, \
         r.name, r.lower_name, r.description, r.website, r.visibility, r.default_branch, r.object_format, \
         r.is_empty, r.git_size, r.is_archived, r.archived_at, r.issues_enabled, r.pull_requests_enabled, r.releases_enabled, r.actions_enabled, r.wiki_enabled, r.is_template, r.size_limit_mb, r.created_at, r.updated_at, \
         r.pushed_at, r.star_count, r.languages, r.is_fork, r.fork_parent_id, r.fork_network_id, \
         EXISTS (SELECT 1 FROM pull_mirrors pm WHERE pm.repository_id = r.id) AS is_mirror"
    };
}

/// The owner named `$1` (lowercase): the user or organization of that name, or else the one an old name
/// redirects to (`owner_redirects`).
macro_rules! owner_named {
    () => {
        "COALESCE((SELECT o.id FROM users o WHERE o.lower_name = $1), \
         (SELECT x.owner_id FROM owner_redirects x WHERE x.lower_name = $1))"
    };
}

/// The condition of [`get_by_name`]: the repository `$2` of the owner named `$1` ([`owner_named!`]), or
/// else the one an old name of that owner redirects to.
macro_rules! by_name_or_redirect {
    () => {
        concat!(
            " WHERE r.id = COALESCE(\
             (SELECT n.id FROM repositories n WHERE n.owner_id = ",
            owner_named!(),
            " AND n.lower_name = $2), \
             (SELECT d.repository_id FROM repository_redirects d WHERE d.owner_id = ",
            owner_named!(),
            " AND d.lower_name = $2))"
        )
    };
}

/// [`repo_columns!`] as a constant, for the queries built at run time.
const REPO_COLUMNS: &str = repo_columns!();

/// A repository as stored, with its owner's name.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepoRow {
    /// The id; also names the directory.
    pub id: RepoId,
    /// The owner.
    pub owner_id: UserId,
    /// The owner's name.
    pub owner_name: String,
    /// The owner's kind: `user` or `organization`.
    pub owner_kind: String,
    /// The owner's visibility: `public`, `limited` or `private` (users: `public`).
    pub owner_visibility: String,
    /// The name as given.
    pub name: String,
    /// The name in lowercase (unique per owner).
    pub lower_name: String,
    /// The description, empty when not given.
    pub description: String,
    /// The website (an http or https URL), empty when not given.
    pub website: String,
    /// `public`, `internal` or `private`.
    pub visibility: String,
    /// The short name of the default branch.
    pub default_branch: String,
    /// `sha1` or `sha256`.
    pub object_format: String,
    /// No references yet.
    #[sqlx(try_from = "Flag")]
    pub is_empty: bool,
    /// Bytes of the object storage, as last measured.
    pub git_size: i64,
    /// Archived: read-only on every path.
    #[sqlx(rename = "is_archived")]
    #[sqlx(try_from = "Flag")]
    pub archived: bool,
    /// When it was archived; `None` while it is not.
    pub archived_at: Option<Timestamp>,
    /// The issues unit is on (`0016_repository_issues_unit.sql`).
    #[sqlx(try_from = "Flag")]
    pub issues_enabled: bool,
    /// The pull requests unit is on (`0066_pull_requests.sql`).
    #[sqlx(try_from = "Flag")]
    pub pull_requests_enabled: bool,
    /// The releases unit is on (`0089_repository_features.sql`).
    #[sqlx(try_from = "Flag")]
    pub releases_enabled: bool,
    /// Actions are on (`0168_action_admin.sql`).
    #[sqlx(try_from = "Flag")]
    pub actions_enabled: bool,
    /// The wiki unit is on.
    #[sqlx(try_from = "Flag")]
    pub wiki_enabled: bool,
    /// The repository is a template.
    #[sqlx(try_from = "Flag")]
    pub is_template: bool,
    /// Megabytes the repository may grow to; 0: no limit of its own.
    pub size_limit_mb: i64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
    /// Time of the last push; `None` until the first one (`0034_repository_pushed_at.sql`).
    pub pushed_at: Option<Timestamp>,
    /// How many users starred it (`0052_stars.sql`).
    pub star_count: i64,
    /// The language statistics as JSON text, empty until computed (`0065_repository_languages.sql`; the
    /// format is owned by `cove_core::languages`).
    pub languages: String,
    /// A fork (`0079_forks.sql`); stays true when its parent is deleted.
    #[sqlx(try_from = "Flag")]
    pub is_fork: bool,
    /// The repository it was forked from; `None` for a repository that is not a fork and for a fork whose
    /// parent was deleted.
    pub fork_parent_id: Option<RepoId>,
    /// The fork network it belongs to; `None` until it has been forked or is a fork.
    pub fork_network_id: Option<i64>,
    /// A pull mirror (`0130_mirrors.sql`): read-only for pushes and edits, it follows a remote.
    #[sqlx(rename = "is_mirror")]
    #[sqlx(try_from = "Flag")]
    pub mirror: bool,
}

/// What one user (the viewer of a query) holds on a repository besides owning it.
#[derive(Clone, Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct RepoGrants {
    /// The viewer's collaborator role (`read`, `write` or `admin`); `None` when they are no collaborator
    /// or no viewer was given.
    pub collaborator_role: Option<String>,
    /// The viewer owns the organization that owns the repository.
    #[sqlx(try_from = "Flag")]
    pub org_owner: bool,
    /// The viewer is a member of the organization that owns the repository (in one of its teams).
    #[sqlx(try_from = "Flag")]
    pub org_member: bool,
    /// A team of the viewer covering the repository is an admin or the owners team.
    #[sqlx(try_from = "Flag")]
    pub team_admin: bool,
    /// The highest access (0 none, 1 read, 2 write) of the viewer's teams covering the repository in
    /// the code unit; `None` without such a team. The same for the other content units below.
    pub team_code: Option<i64>,
    /// The issues unit, as [`team_code`](Self::team_code).
    pub team_issues: Option<i64>,
    /// The pull requests unit, as [`team_code`](Self::team_code).
    pub team_pull_requests: Option<i64>,
    /// The releases unit, as [`team_code`](Self::team_code).
    pub team_releases: Option<i64>,
    /// The wiki unit, as [`team_code`](Self::team_code).
    pub team_wiki: Option<i64>,
}

/// A repository with the grants of the viewer it was read for.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RepoWithGrants {
    /// The repository.
    #[sqlx(flatten)]
    pub row: RepoRow,
    /// What the viewer holds on it.
    #[sqlx(flatten)]
    pub grants: RepoGrants,
}

/// A repository to insert. It starts empty, with no objects.
#[derive(Clone, Copy, Debug)]
pub struct NewRepo<'a> {
    /// The owner.
    pub owner_id: UserId,
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The description.
    pub description: &'a str,
    /// `public`, `internal` or `private`.
    pub visibility: &'a str,
    /// The short name of the default branch.
    pub default_branch: &'a str,
    /// `sha1` or `sha256`.
    pub object_format: &'a str,
    /// Creation time (also the first `updated_at`).
    pub now: Timestamp,
}

/// Inserts a repository and returns its id. A name taken by the same owner is [`StoreError::Conflict`];
/// check with [`name_taken`] first.
pub async fn insert(tx: &mut WriteTx, repo: &NewRepo<'_>) -> Result<RepoId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO repositories (owner_id, name, lower_name, description, visibility, default_branch, \
         object_format, is_empty, git_size, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, 1, 0, $8, $8) RETURNING id",
    )
    .bind(repo.owner_id)
    .bind(repo.name)
    .bind(repo.lower_name)
    .bind(repo.description)
    .bind(repo.visibility)
    .bind(repo.default_branch)
    .bind(repo.object_format)
    .bind(repo.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Whether `owner` has a repository named `lower_name` other than `except`.
pub async fn name_taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    owner: UserId,
    lower_name: &str,
    except: Option<RepoId>,
) -> Result<bool, StoreError> {
    let taken = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM repositories WHERE owner_id = $1 AND lower_name = $2 \
         AND id <> COALESCE($3, 0))",
    )
    .bind(owner)
    .bind(lower_name)
    .bind(except)
    .fetch_one(executor)
    .await?;
    Ok(taken)
}

/// Stores the language statistics of a repository (JSON text, or empty to forget them). The repository's
/// `updated_at` stays as it is. Returns whether the repository exists.
pub async fn set_languages(tx: &mut WriteTx, id: RepoId, languages: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE repositories SET languages = $2 WHERE id = $1")
        .bind(id)
        .bind(languages)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The repository with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: RepoId,
) -> Result<Option<RepoRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        repo_columns!(),
        " FROM repositories r JOIN users u ON u.id = r.owner_id WHERE r.id = $1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The repository `lower_name` of the owner `owner_lower_name` (both lowercase; the owner may be an old
/// name of a renamed owner): the repository of that name, or else the one an old name of that owner
/// redirects to ([`add_redirect`]). The row has the current names; the caller sees a redirect by comparing
/// them with what it asked for. One query.
pub async fn get_by_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    owner_lower_name: &str,
    lower_name: &str,
) -> Result<Option<RepoRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        repo_columns!(),
        " FROM repositories r JOIN users u ON u.id = r.owner_id",
        by_name_or_redirect!()
    ))
    .bind(owner_lower_name)
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// [`get`] with the grants of `viewer` on the repository, in one query.
pub async fn get_with_grants<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: RepoId,
    viewer: Option<UserId>,
) -> Result<Option<RepoWithGrants>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        repo_columns!(),
        ", ",
        grant_columns!("$2"),
        " FROM repositories r JOIN users u ON u.id = r.owner_id WHERE r.id = $1"
    ))
    .bind(id)
    .bind(viewer)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// [`get_by_name`] (redirects included) with the grants of `viewer` on the repository, in one query.
pub async fn get_by_name_with_grants<'e>(
    executor: impl Executor<'e, Database = Db>,
    owner_lower_name: &str,
    lower_name: &str,
    viewer: Option<UserId>,
) -> Result<Option<RepoWithGrants>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        repo_columns!(),
        ", ",
        grant_columns!("$3"),
        " FROM repositories r JOIN users u ON u.id = r.owner_id",
        by_name_or_redirect!()
    ))
    .bind(owner_lower_name)
    .bind(lower_name)
    .bind(viewer)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Lets the old name `lower_name` of `owner` lead to `repository` (after a rename or a transfer),
/// replacing a redirect of that name to another repository.
// Ported from Gitea (MIT), models/repo/redirect.go (`NewRedirect`), see THIRD-PARTY-NOTICES.md.
pub async fn add_redirect(
    tx: &mut WriteTx,
    owner: UserId,
    lower_name: &str,
    repository: RepoId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO repository_redirects (owner_id, lower_name, repository_id, created_at) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (owner_id, lower_name) \
         DO UPDATE SET repository_id = excluded.repository_id, created_at = excluded.created_at",
    )
    .bind(owner)
    .bind(lower_name)
    .bind(repository)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Drops the redirect of the old name `lower_name` of `owner`, if there is one (the name is taken by a
/// repository again). Returns whether there was one.
// Ported from Gitea (MIT), models/repo/redirect.go (`DeleteRedirect`), see THIRD-PARTY-NOTICES.md.
pub async fn delete_redirect(tx: &mut WriteTx, owner: UserId, lower_name: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM repository_redirects WHERE owner_id = $1 AND lower_name = $2")
        .bind(owner)
        .bind(lower_name)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The old names that lead to `repository`, as `(owner's lowercase name, lowercase name)`, ordered; at
/// most `limit`.
pub async fn redirects_to<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    limit: u32,
) -> Result<Vec<(String, String)>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT o.lower_name, d.lower_name FROM repository_redirects d JOIN users o ON o.id = d.owner_id \
         WHERE d.repository_id = $1 ORDER BY o.lower_name, d.lower_name LIMIT $2",
    )
    .bind(repository)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// The changeable fields of a repository, written together by [`update`].
#[derive(Clone, Copy, Debug)]
pub struct RepoUpdate<'a> {
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The description.
    pub description: &'a str,
    /// The website.
    pub website: &'a str,
    /// The short name of the default branch.
    pub default_branch: &'a str,
    /// The time of the change.
    pub now: Timestamp,
}

/// Writes the changeable fields of a repository (the visibility changes through [`set_visibility`], the
/// archive through [`set_archived`]). [`StoreError::NotFound`] when there is no such repository,
/// [`StoreError::Conflict`] when the owner has another repository with the new name.
pub async fn update(tx: &mut WriteTx, id: RepoId, repo: &RepoUpdate<'_>) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET name = $2, lower_name = $3, description = $4, website = $5, \
         default_branch = $6, updated_at = $7 WHERE id = $1",
    )
    .bind(id)
    .bind(repo.name)
    .bind(repo.lower_name)
    .bind(repo.description)
    .bind(repo.website)
    .bind(repo.default_branch)
    .bind(repo.now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Sets the visibility (`public`, `internal` or `private`) of a repository, as a change at `now`.
/// [`StoreError::NotFound`] when there is no such repository; an unknown value is
/// [`StoreError::Constraint`].
pub async fn set_visibility(
    tx: &mut WriteTx,
    id: RepoId,
    visibility: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE repositories SET visibility = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(visibility)
        .bind(now)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Switches the issues unit of a repository on or off, as a change at `now`. [`StoreError::NotFound`]
/// when there is no such repository.
pub async fn set_issues_enabled(
    tx: &mut WriteTx,
    id: RepoId,
    enabled: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE repositories SET issues_enabled = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(flag(enabled))
        .bind(now)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Switches the pull requests unit of a repository on or off, as a change at `now`.
/// [`StoreError::NotFound`] when there is no such repository.
pub async fn set_pull_requests_enabled(
    tx: &mut WriteTx,
    id: RepoId,
    enabled: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done =
        sqlx::query("UPDATE repositories SET pull_requests_enabled = $2, updated_at = $3 WHERE id = $1")
            .bind(id)
            .bind(flag(enabled))
            .bind(now)
            .execute(tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// How many repositories `owner` owns.
pub async fn count_owned<'e>(
    executor: impl Executor<'e, Database = Db>,
    owner: UserId,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM repositories WHERE owner_id = $1")
            .bind(owner)
            .fetch_one(executor)
            .await?,
    )
}

/// What [`update_features`] changes; `None` stays as it is.
#[derive(Clone, Copy, Debug, Default)]
pub struct FeatureUpdate {
    /// The issues unit.
    pub issues_enabled: Option<bool>,
    /// The pull requests unit.
    pub pull_requests_enabled: Option<bool>,
    /// The releases unit.
    pub releases_enabled: Option<bool>,
    /// The wiki unit.
    pub wiki_enabled: Option<bool>,
    /// The template flag.
    pub is_template: Option<bool>,
    /// The size limit of the repository in megabytes.
    pub size_limit_mb: Option<i64>,
}

/// Changes the features of a repository as a change at `now`. [`StoreError::NotFound`] when there is no
/// such repository.
pub async fn update_features(
    tx: &mut WriteTx,
    id: RepoId,
    update: &FeatureUpdate,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET issues_enabled = COALESCE($2, issues_enabled), \
         pull_requests_enabled = COALESCE($3, pull_requests_enabled), \
         releases_enabled = COALESCE($4, releases_enabled), wiki_enabled = COALESCE($5, wiki_enabled), \
         is_template = COALESCE($6, is_template), size_limit_mb = COALESCE($7, size_limit_mb), \
         updated_at = $8 WHERE id = $1",
    )
    .bind(id)
    .bind(flag(update.issues_enabled))
    .bind(flag(update.pull_requests_enabled))
    .bind(flag(update.releases_enabled))
    .bind(flag(update.wiki_enabled))
    .bind(flag(update.is_template))
    .bind(update.size_limit_mb)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// The merge settings of the pull requests unit: the allowed styles (comma separated) and the default.
pub async fn get_pull_merge_settings<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: RepoId,
) -> Result<Option<(String, String)>, StoreError> {
    Ok(sqlx::query_as::<_, (String, String)>(
        "SELECT pull_merge_styles, pull_default_merge_style FROM repositories WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// Stores the merge settings of the pull requests unit, as a change at `now`.
/// [`StoreError::NotFound`] when there is no such repository.
pub async fn set_pull_merge_settings(
    tx: &mut WriteTx,
    id: RepoId,
    styles: &str,
    default_style: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET pull_merge_styles = $2, pull_default_merge_style = $3, updated_at = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(styles)
    .bind(default_style)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Archives a repository at `archived_at` (`Some`) or takes it out of the archive (`None`), as a change
/// at `now`. [`StoreError::NotFound`] when there is no such repository.
pub async fn set_archived(
    tx: &mut WriteTx,
    id: RepoId,
    archived_at: Option<Timestamp>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET is_archived = $2, archived_at = $3, updated_at = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(flag(archived_at.is_some()))
    .bind(archived_at)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// What a push changed about a repository, written together by [`record_push`].
#[derive(Clone, Copy, Debug)]
pub struct PushRecord<'a> {
    /// Whether the repository has no references (any more).
    pub is_empty: bool,
    /// Bytes of the object storage, as measured after the push.
    pub git_size: i64,
    /// The new default branch (the first push to an empty repository may change it).
    pub default_branch: Option<&'a str>,
    /// The time of the push.
    pub now: Timestamp,
}

/// Records a push: the push time, whether the repository is empty, its size and, if given, its default
/// branch. A push is no change of the settings, so `updated_at` stays. [`StoreError::NotFound`] when there
/// is no such repository.
pub async fn record_push(tx: &mut WriteTx, id: RepoId, push: &PushRecord<'_>) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE repositories SET pushed_at = $2, is_empty = $3, git_size = $4, \
         default_branch = COALESCE($5, default_branch) WHERE id = $1",
    )
    .bind(id)
    .bind(push.now)
    .bind(flag(push.is_empty))
    .bind(push.git_size)
    .bind(push.default_branch)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Deletes a repository's row. [`StoreError::NotFound`] when there is no such repository.
///
/// Its redirects and collaborators go with it (`ON DELETE CASCADE`). Also deletes the rows of `access_token_repositories`
/// naming it. That is safe: a token's restriction is
/// decided by its `restricted` flag, so a token restricted to this repository only admits nothing.
pub async fn delete(tx: &mut WriteTx, id: RepoId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM access_token_repositories WHERE repository_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query("DELETE FROM repositories WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Which repositories a list may show; decided by `cove-core`, applied here in SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visible {
    /// Every repository.
    All,
    /// Public repositories only (anonymous visitors).
    Public,
    /// What a signed-in user sees: public and internal repositories of owners they may see, their own,
    /// those they collaborate on, those of the organizations they own and those whose code a team of
    /// theirs may read.
    SignedIn(UserId),
}

/// The filter and position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListRepos<'a> {
    /// The repositories the actor may see.
    pub visible: Visible,
    /// Only these repositories (a token's restriction).
    pub only: Option<&'a [RepoId]>,
    /// The user whose grants are read with each row (see [`RepoWithGrants`]).
    pub viewer: Option<UserId>,
    /// Only repositories of the owner (user or organization) with this lowercase name.
    pub owner_lower_name: Option<&'a str>,
    /// Only repositories of this visibility (`public`, `internal` or `private`).
    pub visibility: Option<&'a str>,
    /// Only names starting with this lowercase prefix.
    pub lower_name_prefix: Option<&'a str>,
    /// Only repositories after this `(lowercase name, id)` (the cursor).
    pub after: Option<(&'a str, RepoId)>,
    /// At most this many rows.
    pub limit: u32,
}

/// Repositories ordered by lowercase name, then id, each with the grants of `filter.viewer`.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListRepos<'_>,
) -> Result<Vec<RepoWithGrants>, StoreError> {
    list_in(executor, filter, None, None).await
}

/// [`list`] restricted to the direct forks of `parent`.
pub async fn list_forks<'e>(
    executor: impl Executor<'e, Database = Db>,
    parent: RepoId,
    filter: &ListRepos<'_>,
) -> Result<Vec<RepoWithGrants>, StoreError> {
    list_in(executor, filter, None, Some(parent)).await
}

/// [`list`] restricted to the repositories the team `team` covers (all of its organization's, or those
/// in its list).
pub async fn list_of_team<'e>(
    executor: impl Executor<'e, Database = Db>,
    team: TeamId,
    filter: &ListRepos<'_>,
) -> Result<Vec<RepoWithGrants>, StoreError> {
    list_in(executor, filter, Some(team), None).await
}

async fn list_in<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListRepos<'_>,
    team: Option<TeamId>,
    fork_of: Option<RepoId>,
) -> Result<Vec<RepoWithGrants>, StoreError> {
    let mut query = select_with_grants(filter.viewer);
    push_visibility(&mut query, filter.visible, filter.only);
    if let Some(parent) = fork_of {
        query.push(" AND r.fork_parent_id = ").push_bind(parent);
    }
    if let Some(team) = team {
        query
            .push(" AND EXISTS (SELECT 1 FROM teams lt WHERE lt.id = ")
            .push_bind(team)
            .push(
                " AND lt.organization_id = r.owner_id AND (lt.includes_all_repositories = 1 OR EXISTS \
                 (SELECT 1 FROM team_repositories lr WHERE lr.team_id = lt.id AND lr.repository_id = r.id)))",
            );
    }
    if let Some(owner) = filter.owner_lower_name {
        query.push(" AND u.lower_name = ").push_bind(owner);
    }
    if let Some(visibility) = filter.visibility {
        query.push(" AND r.visibility = ").push_bind(visibility);
    }
    if let Some(prefix) = filter.lower_name_prefix {
        query
            .push(" AND r.lower_name LIKE ")
            .push_bind(like_prefix(prefix))
            .push(" ESCAPE '\\'");
    }
    if let Some((name, id)) = filter.after {
        query
            .push(" AND (r.lower_name, r.id) > (")
            .push_bind(name)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY r.lower_name, r.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    let rows = query.build_query_as().fetch_all(executor).await?;
    Ok(rows)
}

/// The start of a query for [`RepoWithGrants`] rows: `SELECT` of the columns and of the grants of
/// `viewer`, `FROM repositories r JOIN users u`, and `WHERE 1 = 1` for the conditions to follow. Shared by
/// [`list`] and the discovery searches.
pub(crate) fn select_with_grants(viewer: Option<UserId>) -> QueryBuilder<Db> {
    // Only constants are formatted into the SQL; values are bound.
    let mut query = QueryBuilder::<Db>::new(format!("SELECT {REPO_COLUMNS}, "));
    push_grant_columns(&mut query, viewer);
    query.push(" FROM repositories r JOIN users u ON u.id = r.owner_id WHERE 1 = 1");
    query
}

/// [`select_with_grants`] over the repositories `starred_by` starred, with the time of the star as
/// `starred_at` (`FROM repository_stars s JOIN repositories r JOIN users u`); conditions and the order
/// follow.
pub(crate) fn select_starred(viewer: Option<UserId>, starred_by: UserId) -> QueryBuilder<Db> {
    let mut query = QueryBuilder::<Db>::new(format!("SELECT {REPO_COLUMNS}, s.created_at AS starred_at, "));
    push_grant_columns(&mut query, viewer);
    query
        .push(
            " FROM repository_stars s JOIN repositories r ON r.id = s.repository_id \
             JOIN users u ON u.id = r.owner_id WHERE s.user_id = ",
        )
        .push_bind(starred_by);
    query
}

/// Appends the conditions that restrict a query over `repositories r JOIN users u` (the owner) to what
/// an actor may see (the SQL twin of the access decision, see `cove_core::repos::access`): shared by
/// [`list`] and the discovery searches, so no list has a rule of its own.
///
/// A signed-in user sees a public or internal repository whose owner they may see (a public or limited
/// owner, or an organization they belong to), their own, those they collaborate on, those of the
/// organizations they own and those a team of theirs lets them read the code of; anonymous visitors
/// public repositories of public owners.
// Owner visibility ported from Gitea (MIT), models/organization/org.go (`HasOrgOrUserVisible`), see
// THIRD-PARTY-NOTICES.md.
pub(crate) fn push_visibility(query: &mut QueryBuilder<Db>, visible: Visible, only: Option<&[RepoId]>) {
    push_visibility_for(query, visible, only, TeamUnit::Code);
}

/// [`push_visibility`] where a team grants sight through its access to `team_unit` (the issue lists: a
/// team with issues access sees the issues of a private repository even without access to its code).
pub(crate) fn push_visibility_for(
    query: &mut QueryBuilder<Db>,
    visible: Visible,
    only: Option<&[RepoId]>,
    team_unit: TeamUnit,
) {
    match visible {
        Visible::All => {}
        Visible::Public => {
            query.push(" AND r.visibility = 'public' AND u.visibility = 'public'");
        }
        Visible::SignedIn(user) => {
            query.push(
                " AND ((r.visibility IN ('public', 'internal') \
                 AND (u.visibility IN ('public', 'limited') OR",
            );
            push_org_member(query, "r.owner_id", user);
            query
                .push(")) OR r.owner_id = ")
                .push_bind(user)
                .push(
                    " OR EXISTS (SELECT 1 FROM repository_collaborators k \
                     WHERE k.repository_id = r.id AND k.user_id = ",
                )
                .push_bind(user)
                .push(") OR");
            push_org_owner(query, "r.owner_id", user);
            query.push(" OR");
            push_team_reads_unit(query, user, team_unit);
            query.push(")");
        }
    }
    if let Some(only) = only {
        if only.is_empty() {
            query.push(" AND 1 = 0");
        } else {
            query.push(" AND r.id IN (");
            let mut ids = query.separated(", ");
            for id in only {
                ids.push_bind(*id);
            }
            query.push(")");
        }
    }
}

/// The grants of `viewer` on the repository `id` (all false when there is no such repository or no
/// viewer), for a row read without them.
pub async fn grants<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: RepoId,
    viewer: Option<UserId>,
) -> Result<RepoGrants, StoreError> {
    let grants = sqlx::query_as(concat!(
        "SELECT ",
        grant_columns!("$2"),
        " FROM repositories r WHERE r.id = $1"
    ))
    .bind(id)
    .bind(viewer)
    .fetch_optional(executor)
    .await?;
    Ok(grants.unwrap_or_default())
}

/// Gives a repository to another owner, as a change at `now` (a transfer, E05.13).
/// [`StoreError::NotFound`] when there is no such repository, [`StoreError::Conflict`] when the new owner
/// has a repository of the same name. The repository leaves the repository lists of the old owner's
/// teams (E05.11): teams grant nothing outside their organization, and a later transfer back starts
/// without them (teams that include all repositories of the new owner cover it at once).
pub async fn set_owner(
    tx: &mut WriteTx,
    id: RepoId,
    owner: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query("UPDATE repositories SET owner_id = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(owner)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    sqlx::query("DELETE FROM team_repositories WHERE repository_id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}
