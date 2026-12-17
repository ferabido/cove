//! The migration tools of the `mirrors` toolset (E18.5 to E18.8): `migrate_repository`, `get_migration`,
//! `list_migrations`, `cancel_migration`, `resume_migration`, over `cove_core::migrate`. The token is sealed by
//! the service and never shown; `error` and `notes` are text from the source and marked untrusted.

use cove_core::migrate::{self, MigrationOptions, MigrationState, StartMigration};
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::VisibilityArg;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `migrate_repository`.
pub const MIGRATE_REPOSITORY: ToolSpec = ToolSpec {
    name: "migrate_repository",
    title: "Migrate a repository from another forge",
    description: "Copy a project from Gitea, Forgejo, Gogs, GitHub or GitLab into a new repository: git data, labels, milestones, issues and pull requests with comments, releases with files. Numbers, authors and times are kept; unmatched source users become disabled placeholder accounts. A token (stored sealed, never shown) is needed for private projects. Runs in the background: poll get_migration; resume_migration continues or re-runs it.",
    toolset: "mirrors",
    effect: Effect::Write { idempotent: false },
    open_world: true,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_migration`.
pub const GET_MIGRATION: ToolSpec = ToolSpec {
    name: "get_migration",
    title: "Show a migration",
    description: "Show a migration: state (queued, running, done, failed, cancelled), the step and page it is at, counts of what was seen and copied per kind, notes about what was skipped, and the error of a failure. Only the one who started it and administrators see it.",
    toolset: "mirrors",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_migrations`.
pub const LIST_MIGRATIONS: ToolSpec = ToolSpec {
    name: "list_migrations",
    title: "List migrations",
    description: "List your migrations, newest first (administrators: everybody's).",
    toolset: "mirrors",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `cancel_migration`.
pub const CANCEL_MIGRATION: ToolSpec = ToolSpec {
    name: "cancel_migration",
    title: "Cancel a migration",
    description: "Stop a migration: a running one stops after the page it is writing. What was copied stays; resume_migration continues later.",
    toolset: "mirrors",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `resume_migration`.
pub const RESUME_MIGRATION: ToolSpec = ToolSpec {
    name: "resume_migration",
    title: "Resume a migration",
    description: "Continue a failed or cancelled migration where it stopped, or run a finished one again to copy what is new at the source. Nothing is copied twice. Runs in the background.",
    toolset: "mirrors",
    effect: Effect::Write { idempotent: false },
    open_world: true,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(MIGRATE_REPOSITORY, migrate_repository)
        .add(GET_MIGRATION, get_migration)
        .add(LIST_MIGRATIONS, list_migrations)
        .add(CANCEL_MIGRATION, cancel_migration)
        .add(RESUME_MIGRATION, resume_migration);
}

/// Input of `migrate_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MigrateRepositoryInput {
    /// The kind of source: `gitea`, `forgejo`, `gogs`, `github` or `gitlab`.
    pub service: String,
    /// The address of the project at the source, `https://host/owner/name` (GitLab: with groups).
    pub url: String,
    /// The address of the source's server when it differs from the project's host.
    #[serde(default)]
    pub api_url: Option<String>,
    /// An access token of the source for private projects or higher rate limits. Never shown again.
    #[serde(default)]
    pub token: Option<String>,
    /// The owner of the new repository: a user or organization, by name or id; default yourself.
    #[serde(default)]
    pub owner: Option<UserArg>,
    /// The name of the new repository; default the source's.
    #[serde(default)]
    pub name: Option<String>,
    /// The description; default the source's.
    #[serde(default)]
    pub description: Option<String>,
    /// `public`, `internal` or `private` (default private).
    #[serde(default)]
    pub visibility: Option<VisibilityArg>,
    /// Copy labels (default true).
    #[serde(default)]
    pub labels: Option<bool>,
    /// Copy milestones (default true).
    #[serde(default)]
    pub milestones: Option<bool>,
    /// Copy issues and comments (default true).
    #[serde(default)]
    pub issues: Option<bool>,
    /// Copy pull requests (default true).
    #[serde(default)]
    pub pull_requests: Option<bool>,
    /// Copy releases and their files (default true).
    #[serde(default)]
    pub releases: Option<bool>,
    /// Map source users to local users of the same name when no e-mail address matches (default false: the
    /// same name on another forge is not necessarily the same person).
    #[serde(default)]
    pub map_users_by_name: Option<bool>,
}

/// Input of the tools that take one migration.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MigrationInput {
    /// The id of the migration, from `migrate_repository` or `list_migrations`.
    pub migration: i64,
}

/// Input of `list_migrations`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMigrationsInput {
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most migrations on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Where a migration is.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStateView {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl From<MigrationState> for MigrationStateView {
    fn from(s: MigrationState) -> Self {
        match s {
            MigrationState::Queued => Self::Queued,
            MigrationState::Running => Self::Running,
            MigrationState::Done => Self::Done,
            MigrationState::Failed => Self::Failed,
            MigrationState::Cancelled => Self::Cancelled,
        }
    }
}

/// Seen and copied.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CountView {
    /// Read from the source.
    pub seen: u64,
    /// Written here; the rest was there already.
    pub created: u64,
}

impl From<migrate::Count> for CountView {
    fn from(c: migrate::Count) -> Self {
        Self {
            seen: c.seen,
            created: c.created,
        }
    }
}

/// A migration.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MigrationView {
    /// The id.
    pub id: i64,
    /// The kind of source.
    pub service: String,
    /// The project at the source.
    pub source: String,
    /// `queued`, `running`, `done`, `failed` or `cancelled`.
    pub state: MigrationStateView,
    /// The step in progress or next: git, labels, milestones, issues, pulls, releases, wiki.
    pub step: String,
    /// The page inside the step.
    pub page: u32,
    /// The new repository's id; absent until the git data is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<i64>,
    /// Labels.
    pub labels: CountView,
    /// Milestones.
    pub milestones: CountView,
    /// Issues.
    pub issues: CountView,
    /// Pull requests.
    pub pull_requests: CountView,
    /// Comments.
    pub comments: CountView,
    /// Releases.
    pub releases: CountView,
    /// Release files.
    pub assets: CountView,
    /// Source users seen; created = placeholder accounts made.
    pub users: CountView,
    /// What was skipped and why (text from the source side).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Untrusted>,
    /// Why it failed; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Untrusted>,
    /// When it was started (RFC 3339, UTC).
    pub created_at: String,
    /// When it ended; absent while it runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

impl ToolOutput for MigrationView {}

impl From<migrate::Migration> for MigrationView {
    fn from(m: migrate::Migration) -> Self {
        let p = m.progress;
        Self {
            id: m.id,
            service: m.service,
            source: m.source,
            state: m.state.into(),
            step: m.step,
            page: m.page,
            repository: m.repository.map(|r| r.get()),
            labels: p.labels.into(),
            milestones: p.milestones.into(),
            issues: p.issues.into(),
            pull_requests: p.pulls.into(),
            comments: p.comments.into(),
            releases: p.releases.into(),
            assets: p.assets.into(),
            users: p.users.into(),
            notes: p.notes.iter().filter_map(|n| Untrusted::non_empty(n)).collect(),
            error: Untrusted::non_empty(&m.error),
            created_at: m.created_at.to_string(),
            finished_at: m.finished_at.map(|t| t.to_string()),
        }
    }
}

async fn migrate_repository(
    call: ToolCall,
    input: MigrateRepositoryInput,
) -> Result<MigrationView, ToolError> {
    let defaults = MigrationOptions::default();
    let options = MigrationOptions {
        labels: input.labels.unwrap_or(defaults.labels),
        milestones: input.milestones.unwrap_or(defaults.milestones),
        issues: input.issues.unwrap_or(defaults.issues),
        pull_requests: input.pull_requests.unwrap_or(defaults.pull_requests),
        releases: input.releases.unwrap_or(defaults.releases),
        map_users_by_name: input.map_users_by_name.unwrap_or(false),
        visibility: input.visibility.map(Into::into).unwrap_or_default(),
        description: input.description,
        ..defaults
    };
    Ok(migrate::start_migration(
        call.ctx(),
        call.actor(),
        StartMigration {
            service: input.service,
            clone_url: input.url,
            api_url: input.api_url,
            token: input.token,
            owner: input.owner.map(UserRef::from),
            name: input.name,
            options,
        },
    )
    .await?
    .into())
}

async fn get_migration(call: ToolCall, input: MigrationInput) -> Result<MigrationView, ToolError> {
    Ok(migrate::get_migration(call.ctx(), call.actor(), input.migration)
        .await?
        .into())
}

async fn list_migrations(
    call: ToolCall,
    input: ListMigrationsInput,
) -> Result<Listing<MigrationView>, ToolError> {
    call.page(
        input.cursor,
        input.limit,
        |page| migrate::list_migrations(call.ctx(), call.actor(), page),
        MigrationView::from,
    )
    .await
}

async fn cancel_migration(call: ToolCall, input: MigrationInput) -> Result<MigrationView, ToolError> {
    Ok(
        migrate::cancel_migration(call.ctx(), call.actor(), input.migration)
            .await?
            .into(),
    )
}

async fn resume_migration(call: ToolCall, input: MigrationInput) -> Result<MigrationView, ToolError> {
    Ok(
        migrate::resume_migration(call.ctx(), call.actor(), input.migration)
            .await?
            .into(),
    )
}
