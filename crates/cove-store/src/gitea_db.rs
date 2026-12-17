//! Reads a Gitea database (E18.9): the SQLite file of a Gitea instance, opened **read-only**, into plain
//! structures. PostgreSQL and MySQL databases are not read here: export them to SQLite or restore them into
//! a SQLite Gitea first (see `docs/dev/migrate.md`).
//!
//! Only the columns the import needs are named, so any Gitea version from 1.12 on works as long as those
//! exist. Times are Unix seconds at Gitea and become [`Timestamp`]s here. The whole dump is read into memory
//! (rows are small; an instance with millions of comments needs a machine with the memory for it).

use std::path::Path;

use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection, Row};

use crate::error::StoreError;
use crate::time::Timestamp;

fn ts(unix: i64) -> Option<Timestamp> {
    (unix > 0).then(|| Timestamp::from_unix_millis(unix.saturating_mul(1000)))
}

/// A user or an organization.
#[derive(Clone, Debug)]
pub struct GiteaUser {
    /// The id at Gitea.
    pub id: i64,
    /// The name.
    pub name: String,
    /// The full name.
    pub full_name: String,
    /// The e-mail address.
    pub email: String,
    /// The password hash as Gitea stores it (hex).
    pub passwd: String,
    /// The algorithm, as `passwd_hash_algo` says (`pbkdf2$50000$50`, `argon2`, `bcrypt`, ...).
    pub algo: String,
    /// The salt.
    pub salt: String,
    /// Administrator.
    pub is_admin: bool,
    /// An organization (`type` 1).
    pub is_org: bool,
    /// The account may sign in.
    pub active: bool,
    /// Creation time.
    pub created: Option<Timestamp>,
}

/// A repository.
#[derive(Clone, Debug)]
pub struct GiteaRepo {
    /// The id at Gitea.
    pub id: i64,
    /// The owner's id.
    pub owner_id: i64,
    /// The name.
    pub name: String,
    /// The description.
    pub description: String,
    /// Private.
    pub is_private: bool,
    /// No commits.
    pub is_empty: bool,
    /// A fork (kept as an ordinary repository).
    pub is_fork: bool,
    /// The default branch.
    pub default_branch: String,
}

/// An issue or pull request.
#[derive(Clone, Debug)]
pub struct GiteaIssue {
    /// The id at Gitea.
    pub id: i64,
    /// The repository.
    pub repo_id: i64,
    /// The number in the repository.
    pub index: i64,
    /// The author's id.
    pub poster_id: i64,
    /// The title.
    pub title: String,
    /// The body.
    pub content: String,
    /// The milestone's id (0: none).
    pub milestone_id: i64,
    /// Closed.
    pub is_closed: bool,
    /// A pull request.
    pub is_pull: bool,
    /// Creation time.
    pub created: Option<Timestamp>,
    /// Last change.
    pub updated: Option<Timestamp>,
    /// When it was closed.
    pub closed: Option<Timestamp>,
}

/// A comment (type 0 only).
#[derive(Clone, Debug)]
pub struct GiteaComment {
    /// The id at Gitea.
    pub id: i64,
    /// The issue.
    pub issue_id: i64,
    /// The author's id.
    pub poster_id: i64,
    /// The text.
    pub content: String,
    /// Creation time.
    pub created: Option<Timestamp>,
    /// Last change.
    pub updated: Option<Timestamp>,
}

/// A label.
#[derive(Clone, Debug)]
pub struct GiteaLabel {
    /// The id at Gitea.
    pub id: i64,
    /// The repository (0: an organization's label, not read).
    pub repo_id: i64,
    /// The name.
    pub name: String,
    /// The colour.
    pub color: String,
    /// The description.
    pub description: String,
}

/// A milestone.
#[derive(Clone, Debug)]
pub struct GiteaMilestone {
    /// The id at Gitea.
    pub id: i64,
    /// The repository.
    pub repo_id: i64,
    /// The title.
    pub name: String,
    /// The description.
    pub content: String,
    /// Closed.
    pub is_closed: bool,
    /// Due.
    pub deadline: Option<Timestamp>,
    /// When it was closed.
    pub closed: Option<Timestamp>,
    /// Creation time.
    pub created: Option<Timestamp>,
}

/// The pull request part of an issue.
#[derive(Clone, Debug)]
pub struct GiteaPull {
    /// The issue.
    pub issue_id: i64,
    /// The head branch.
    pub head_branch: String,
    /// The base branch.
    pub base_branch: String,
    /// Merged.
    pub has_merged: bool,
    /// The merge commit.
    pub merged_commit: String,
    /// Who merged it.
    pub merger_id: i64,
    /// When.
    pub merged: Option<Timestamp>,
}

/// A release.
#[derive(Clone, Debug)]
pub struct GiteaRelease {
    /// The id at Gitea.
    pub id: i64,
    /// The repository.
    pub repo_id: i64,
    /// The publisher's id.
    pub publisher_id: i64,
    /// The tag.
    pub tag_name: String,
    /// The target.
    pub target: String,
    /// The title.
    pub title: String,
    /// The notes.
    pub note: String,
    /// A draft.
    pub is_draft: bool,
    /// A pre-release.
    pub is_prerelease: bool,
    /// Creation time.
    pub created: Option<Timestamp>,
}

/// A file of a release.
#[derive(Clone, Debug)]
pub struct GiteaAttachment {
    /// The public name; the file is `attachments/<aa>/<b>/<uuid>`.
    pub uuid: String,
    /// The release.
    pub release_id: i64,
    /// The file name.
    pub name: String,
    /// The size.
    pub size: i64,
}

/// What the import reads.
#[derive(Clone, Debug, Default)]
pub struct GiteaDump {
    /// Users and organizations.
    pub users: Vec<GiteaUser>,
    /// Repositories.
    pub repos: Vec<GiteaRepo>,
    /// Issues and pull requests.
    pub issues: Vec<GiteaIssue>,
    /// Comments.
    pub comments: Vec<GiteaComment>,
    /// Labels of repositories.
    pub labels: Vec<GiteaLabel>,
    /// `(issue id, label id)`.
    pub issue_labels: Vec<(i64, i64)>,
    /// Milestones.
    pub milestones: Vec<GiteaMilestone>,
    /// `(issue id, user id)`.
    pub assignees: Vec<(i64, i64)>,
    /// Pull request parts.
    pub pulls: Vec<GiteaPull>,
    /// Releases.
    pub releases: Vec<GiteaRelease>,
    /// Release files.
    pub attachments: Vec<GiteaAttachment>,
    /// `(user id, repository id)`.
    pub stars: Vec<(i64, i64)>,
    /// `(organization id, user id)` of the members of the owners team.
    pub org_owners: Vec<(i64, i64)>,
}

async fn open(path: &Path, read_only: bool) -> Result<SqliteConnection, StoreError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(read_only)
        .create_if_missing(!read_only);
    Ok(SqliteConnection::connect_with(&options).await?)
}

/// Reads the dump from a Gitea SQLite database. A missing table (an old or foreign schema) is an error.
pub async fn read(path: &Path) -> Result<GiteaDump, StoreError> {
    let mut c = open(path, true).await?;
    let mut dump = GiteaDump::default();
    for r in sqlx::query(
        "SELECT id, name, full_name, email, passwd, passwd_hash_algo, salt, is_admin, type, is_active, \
         created_unix FROM \"user\" ORDER BY id",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.users.push(GiteaUser {
            id: r.get(0),
            name: r.get(1),
            full_name: r.get::<Option<String>, _>(2).unwrap_or_default(),
            email: r.get::<Option<String>, _>(3).unwrap_or_default(),
            passwd: r.get::<Option<String>, _>(4).unwrap_or_default(),
            algo: r.get::<Option<String>, _>(5).unwrap_or_default(),
            salt: r.get::<Option<String>, _>(6).unwrap_or_default(),
            is_admin: r.get(7),
            is_org: r.get::<i64, _>(8) == 1,
            active: r.get(9),
            created: ts(r.get::<Option<i64>, _>(10).unwrap_or(0)),
        });
    }
    for r in sqlx::query(
        "SELECT id, owner_id, name, description, is_private, is_empty, is_fork, default_branch \
         FROM repository ORDER BY id",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.repos.push(GiteaRepo {
            id: r.get(0),
            owner_id: r.get(1),
            name: r.get(2),
            description: r.get::<Option<String>, _>(3).unwrap_or_default(),
            is_private: r.get(4),
            is_empty: r.get(5),
            is_fork: r.get(6),
            default_branch: r.get::<Option<String>, _>(7).unwrap_or_default(),
        });
    }
    for r in sqlx::query(
        "SELECT id, repo_id, \"index\", poster_id, name, content, milestone_id, is_closed, is_pull, \
         created_unix, updated_unix, closed_unix FROM issue ORDER BY repo_id, \"index\"",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.issues.push(GiteaIssue {
            id: r.get(0),
            repo_id: r.get(1),
            index: r.get(2),
            poster_id: r.get::<Option<i64>, _>(3).unwrap_or(0),
            title: r.get(4),
            content: r.get::<Option<String>, _>(5).unwrap_or_default(),
            milestone_id: r.get::<Option<i64>, _>(6).unwrap_or(0),
            is_closed: r.get(7),
            is_pull: r.get(8),
            created: ts(r.get::<Option<i64>, _>(9).unwrap_or(0)),
            updated: ts(r.get::<Option<i64>, _>(10).unwrap_or(0)),
            closed: ts(r.get::<Option<i64>, _>(11).unwrap_or(0)),
        });
    }
    for r in sqlx::query(
        "SELECT id, issue_id, poster_id, content, created_unix, updated_unix FROM comment \
         WHERE type = 0 ORDER BY issue_id, created_unix, id",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.comments.push(GiteaComment {
            id: r.get(0),
            issue_id: r.get(1),
            poster_id: r.get::<Option<i64>, _>(2).unwrap_or(0),
            content: r.get::<Option<String>, _>(3).unwrap_or_default(),
            created: ts(r.get::<Option<i64>, _>(4).unwrap_or(0)),
            updated: ts(r.get::<Option<i64>, _>(5).unwrap_or(0)),
        });
    }
    for r in
        sqlx::query("SELECT id, repo_id, name, color, description FROM label WHERE repo_id > 0 ORDER BY id")
            .fetch_all(&mut c)
            .await?
    {
        dump.labels.push(GiteaLabel {
            id: r.get(0),
            repo_id: r.get(1),
            name: r.get(2),
            color: r.get::<Option<String>, _>(3).unwrap_or_default(),
            description: r.get::<Option<String>, _>(4).unwrap_or_default(),
        });
    }
    for r in sqlx::query("SELECT issue_id, label_id FROM issue_label")
        .fetch_all(&mut c)
        .await?
    {
        dump.issue_labels.push((r.get(0), r.get(1)));
    }
    for r in sqlx::query(
        "SELECT id, repo_id, name, content, is_closed, deadline_unix, closed_date_unix, created_unix \
         FROM milestone ORDER BY id",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.milestones.push(GiteaMilestone {
            id: r.get(0),
            repo_id: r.get(1),
            name: r.get(2),
            content: r.get::<Option<String>, _>(3).unwrap_or_default(),
            is_closed: r.get(4),
            deadline: ts(r.get::<Option<i64>, _>(5).unwrap_or(0)),
            closed: ts(r.get::<Option<i64>, _>(6).unwrap_or(0)),
            created: ts(r.get::<Option<i64>, _>(7).unwrap_or(0)),
        });
    }
    for r in sqlx::query("SELECT issue_id, assignee_id FROM issue_assignees")
        .fetch_all(&mut c)
        .await?
    {
        dump.assignees.push((r.get(0), r.get(1)));
    }
    for r in sqlx::query(
        "SELECT issue_id, head_branch, base_branch, has_merged, merged_commit_id, merger_id, merged_unix \
         FROM pull_request",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.pulls.push(GiteaPull {
            issue_id: r.get(0),
            head_branch: r.get::<Option<String>, _>(1).unwrap_or_default(),
            base_branch: r.get::<Option<String>, _>(2).unwrap_or_default(),
            has_merged: r.get(3),
            merged_commit: r.get::<Option<String>, _>(4).unwrap_or_default(),
            merger_id: r.get::<Option<i64>, _>(5).unwrap_or(0),
            merged: ts(r.get::<Option<i64>, _>(6).unwrap_or(0)),
        });
    }
    for r in sqlx::query(
        "SELECT id, repo_id, publisher_id, tag_name, target, title, note, is_draft, is_prerelease, \
         created_unix FROM \"release\" ORDER BY id",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.releases.push(GiteaRelease {
            id: r.get(0),
            repo_id: r.get(1),
            publisher_id: r.get::<Option<i64>, _>(2).unwrap_or(0),
            tag_name: r.get(3),
            target: r.get::<Option<String>, _>(4).unwrap_or_default(),
            title: r.get::<Option<String>, _>(5).unwrap_or_default(),
            note: r.get::<Option<String>, _>(6).unwrap_or_default(),
            is_draft: r.get(7),
            is_prerelease: r.get(8),
            created: ts(r.get::<Option<i64>, _>(9).unwrap_or(0)),
        });
    }
    for r in
        sqlx::query("SELECT uuid, release_id, name, size FROM attachment WHERE release_id > 0 ORDER BY id")
            .fetch_all(&mut c)
            .await?
    {
        dump.attachments.push(GiteaAttachment {
            uuid: r.get(0),
            release_id: r.get(1),
            name: r.get(2),
            size: r.get::<Option<i64>, _>(3).unwrap_or(0),
        });
    }
    for r in sqlx::query("SELECT uid, repo_id FROM star")
        .fetch_all(&mut c)
        .await?
    {
        dump.stars.push((r.get(0), r.get(1)));
    }
    for r in sqlx::query(
        "SELECT tu.org_id, tu.uid FROM team_user tu JOIN team t ON t.id = tu.team_id \
         WHERE t.lower_name = 'owners' ORDER BY tu.org_id, tu.id",
    )
    .fetch_all(&mut c)
    .await?
    {
        dump.org_owners.push((r.get(0), r.get(1)));
    }
    c.close().await?;
    Ok(dump)
}

/// Makes a database file by running the statements of `sql` (for tests: a hand-written fixture of a Gitea
/// schema and data). Fails when the file exists already.
pub async fn create_from_sql(path: &Path, sql: &str) -> Result<(), StoreError> {
    if path.exists() {
        return Err(StoreError::Conflict {
            message: "the file exists".into(),
        });
    }
    let mut c = open(path, false).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&mut c)
        .await?;
    c.close().await?;
    Ok(())
}
