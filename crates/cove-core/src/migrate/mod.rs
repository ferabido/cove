//! Migration from other forges (E18.5 to E18.8; docs/dev/migrate.md): a repository with its labels,
//! milestones, issues, comments, pull requests and releases is copied from Gitea, Forgejo, Gogs, GitHub or
//! GitLab into a new local repository.
//!
//! # How a migration runs
//!
//! - [`start_migration`] checks the input and the right to create the repository, stores a row (the token
//!   sealed with the instance key) and queues the job `migrate.run`. [`migrate_now`] does the work inside
//!   the call (the REST `POST /repos/migrate` and the tests use it); the job does it in the background.
//! - The work is a list of **steps**: `git` (the import of M36, branches and tags), `labels`, `milestones`,
//!   `issues`, `pulls`, `releases` (with their files), `wiki`. A step reads the source **page by page**; every
//!   page is written in one transaction together with the new position, so a stop at any moment (a failure,
//!   a cancellation, a restart of the server) loses at most the page in progress and the migration continues
//!   from the saved step and page ([`resume_migration`]).
//! - Nothing is written twice: every copied item is recorded with its id at the source
//!   (`forge_migration_items`), so a repeated run changes nothing and a re-run after the source grew copies
//!   only what is new.
//! - **Numbers** are kept: issue 7 at the source is issue 7 here. A source with separate numbers for issues and
//!   pull requests (GitLab) gets the pull request a new number when its own is in use.
//! - **Users** are mapped by their verified e-mail address (when the source shows it), optionally by name, and
//!   otherwise become placeholder accounts: disabled, no password, no usable address. Nobody can sign in as a
//!   placeholder; an administrator can rename or merge it later. Content keeps its author and its times.
//! - **Rate limits** of the source are waited out when they end soon; otherwise the migration stops as
//!   `failed` with the time to wait and can be resumed.
//! - **Secrets**: the token is sealed, never part of a result, an event, a log line or an error text; every
//!   request passes the guard of webhooks ([`crate::hooks::WebhookSender::check_remote`]).
//!
//! # What is not copied
//!
//! Reviews and line comments of pull requests (the pull request's comments are), reactions, time tracking,
//! attachments inside issue text, projects and the wiki (the wiki feature does not store pages yet; the step
//! records that it was skipped). `Progress::notes` lists what was skipped.

mod api;
pub(crate) mod gitea_hash;
pub mod gitea_import;
mod model;
mod run;
mod source;
mod sources;

use cove_store::Timestamp;
use cove_store::forge_migrate::{self as store, MigrationRow};
use cove_store::ids::{ForgeMigrationId, RepoId, UserId};
use cove_store::jobs::NewJob;
use serde::{Deserialize, Serialize};

pub use self::model::{
    SrcAsset, SrcComment, SrcItem, SrcLabel, SrcMilestone, SrcPull, SrcRelease, SrcRepo, SrcUser,
};
pub use self::run::{run_migration, run_migration_job};
pub use self::source::{ItemKind, Source, SrcError};

use crate::actor::Actor;
use crate::auth_sources::secrets;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::mirrors::{guard, parse_remote};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, NewOwner};
use crate::repos::{Visibility, load_owner, rules};
use crate::users::UserRef;

/// The job that runs one migration (payload: [`JobPayload`]).
pub const RUN_JOB: &str = "migrate.run";

/// Codes of the migration services.
pub mod migrate_codes {
    /// The source kind is not known.
    pub const UNKNOWN_SERVICE: &str = "unknown_service";
    /// The migration cannot be changed in its state (for example cancelled twice, resumed while running).
    pub const WRONG_STATE: &str = "wrong_state";
}

/// The kinds of source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    /// Gitea.
    Gitea,
    /// Forgejo (speaks Gitea's dialect).
    Forgejo,
    /// Gogs (Gitea's ancestor: no pull request API).
    Gogs,
    /// GitHub, github.com or Enterprise Server.
    Github,
    /// GitLab.
    Gitlab,
    /// A Gitea instance read from its database (E18.9); not a kind a user can name.
    GiteaInstance,
}

impl Service {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Service::Gitea => "gitea",
            Service::Forgejo => "forgejo",
            Service::Gogs => "gogs",
            Service::Github => "github",
            Service::Gitlab => "gitlab",
            Service::GiteaInstance => "gitea_instance",
        }
    }

    /// The kind named `text`.
    pub fn parse(text: &str) -> Option<Service> {
        Some(match text.trim().to_ascii_lowercase().as_str() {
            "gitea" => Service::Gitea,
            "forgejo" => Service::Forgejo,
            "gogs" => Service::Gogs,
            "github" => Service::Github,
            "gitlab" => Service::Gitlab,
            _ => return None,
        })
    }

    /// The login a git transfer sends with a token: the token as the password of a placeholder user, which
    /// needs no account name (GitHub `x-access-token`; GitLab `oauth2`; Gitea, Forgejo, Gogs and this server
    /// take any user name with a token password, `oauth2` included).
    pub(crate) fn git_credentials(self, token: &str) -> crate::mirrors::RemoteCredentials {
        let (username, password) = match self {
            Service::Github => ("x-access-token", token),
            Service::Gitlab => ("oauth2", token),
            _ => ("oauth2", token),
        };
        crate::mirrors::RemoteCredentials {
            username: username.to_owned(),
            password: password.to_owned(),
        }
    }
}

fn yes() -> bool {
    true
}

fn default_asset_max() -> u64 {
    64 * 1024 * 1024
}

/// What to copy and how.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationOptions {
    /// Copy labels.
    #[serde(default = "yes")]
    pub labels: bool,
    /// Copy milestones.
    #[serde(default = "yes")]
    pub milestones: bool,
    /// Copy issues and their comments.
    #[serde(default = "yes")]
    pub issues: bool,
    /// Copy pull requests and their comments.
    #[serde(default = "yes")]
    pub pull_requests: bool,
    /// Copy releases and their files.
    #[serde(default = "yes")]
    pub releases: bool,
    /// Copy the wiki (not stored yet: recorded as skipped).
    #[serde(default)]
    pub wiki: bool,
    /// Map a source user to the local user of the same name when no e-mail address matches. Off by default:
    /// the same name on another forge is not the same person.
    #[serde(default)]
    pub map_users_by_name: bool,
    /// The visibility of the new repository.
    #[serde(default)]
    pub visibility: Visibility,
    /// The description of the new repository (default: the source's).
    #[serde(default)]
    pub description: Option<String>,
    /// Release files above this size (bytes) are skipped and noted.
    #[serde(default = "default_asset_max")]
    pub asset_max_bytes: u64,
    /// Items per page asked of the source (default per service; tests use small numbers).
    #[serde(default)]
    pub page_size: Option<u32>,
}

impl Default for MigrationOptions {
    fn default() -> Self {
        Self {
            labels: true,
            milestones: true,
            issues: true,
            pull_requests: true,
            releases: true,
            wiki: false,
            map_users_by_name: false,
            visibility: Visibility::Private,
            description: None,
            asset_max_bytes: default_asset_max(),
            page_size: None,
        }
    }
}

/// What the options column holds: the address to clone from and the options.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredOptions {
    pub(crate) clone_url: String,
    #[serde(flatten)]
    pub(crate) options: MigrationOptions,
}

/// Input of [`start_migration`].
#[derive(Clone, Deserialize)]
pub struct StartMigration {
    /// The kind of source (`gitea`, `forgejo`, `gogs`, `github`, `gitlab`).
    pub service: String,
    /// The address of the project at the source (`https://host/owner/name`).
    pub clone_url: String,
    /// The address of the source's server when it differs from the project's host (the API of a forge behind
    /// another name).
    #[serde(default)]
    pub api_url: Option<String>,
    /// An access token of the source; none for public projects.
    #[serde(default)]
    pub token: Option<String>,
    /// The owner of the new repository (a user or an organization); the acting user when `None`.
    #[serde(default)]
    pub owner: Option<UserRef>,
    /// The name of the new repository; the source's by default.
    #[serde(default)]
    pub name: Option<String>,
    /// What to copy.
    #[serde(default)]
    pub options: MigrationOptions,
}

impl std::fmt::Debug for StartMigration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartMigration")
            .field("service", &self.service)
            .field("clone_url", &self.clone_url)
            .finish_non_exhaustive()
    }
}

/// How many were seen at the source and how many were made here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    /// Read from the source.
    pub seen: u64,
    /// Written here (the rest was there already).
    pub created: u64,
}

/// What a migration has done so far.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Labels.
    #[serde(default)]
    pub labels: Count,
    /// Milestones.
    #[serde(default)]
    pub milestones: Count,
    /// Issues.
    #[serde(default)]
    pub issues: Count,
    /// Pull requests.
    #[serde(default)]
    pub pulls: Count,
    /// Comments of issues and pull requests.
    #[serde(default)]
    pub comments: Count,
    /// Releases.
    #[serde(default)]
    pub releases: Count,
    /// Release files.
    #[serde(default)]
    pub assets: Count,
    /// Source users seen; `created` are the placeholder accounts made.
    #[serde(default)]
    pub users: Count,
    /// What was skipped and why (at most 20 notes).
    #[serde(default)]
    pub notes: Vec<String>,
}

impl Progress {
    pub(crate) fn note(&mut self, text: impl Into<String>) {
        if self.notes.len() < 20 {
            self.notes.push(text.into());
        }
    }
}

/// Where a migration is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationState {
    /// Waiting for a worker.
    Queued,
    /// A worker is copying.
    Running,
    /// Everything asked for is copied.
    Done,
    /// Stopped by an error; [`resume_migration`] continues.
    Failed,
    /// Stopped on request; [`resume_migration`] continues.
    Cancelled,
}

impl MigrationState {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            MigrationState::Queued => "queued",
            MigrationState::Running => "running",
            MigrationState::Done => "done",
            MigrationState::Failed => "failed",
            MigrationState::Cancelled => "cancelled",
        }
    }

    pub(crate) fn parse(text: &str) -> MigrationState {
        match text {
            "running" => MigrationState::Running,
            "done" => MigrationState::Done,
            "failed" => MigrationState::Failed,
            "cancelled" => MigrationState::Cancelled,
            _ => MigrationState::Queued,
        }
    }
}

/// A migration as its starter (or an administrator) sees it. The token is never shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Migration {
    /// The id.
    pub id: i64,
    /// The kind of source.
    pub service: String,
    /// The project at the source, `https://host/path`.
    pub source: String,
    /// The state.
    pub state: MigrationState,
    /// The step in progress or next.
    pub step: String,
    /// The page inside the step.
    pub page: u32,
    /// The counts.
    pub progress: Progress,
    /// Why it failed; empty otherwise. No credentials.
    pub error: String,
    /// The repository made; `None` until the git data is in.
    pub repository: Option<RepoId>,
    /// Who started it.
    pub started_by: UserId,
    /// A token is stored.
    pub has_token: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
}

impl Migration {
    pub(crate) fn from_row(row: &MigrationRow) -> Migration {
        Migration {
            id: row.id.get(),
            service: row.service.clone(),
            source: format!("{}/{}", row.base_url, row.source_path),
            state: MigrationState::parse(&row.state),
            step: row.step.clone(),
            page: u32::try_from(row.cursor).unwrap_or(1),
            progress: serde_json::from_str(&row.progress).unwrap_or_default(),
            error: row.error.clone(),
            repository: row.repository_id,
            started_by: row.owner_id,
            has_token: !row.token.is_empty(),
            created_at: row.created_at,
            updated_at: row.updated_at,
            finished_at: row.finished_at,
        }
    }
}

/// The payload of the job `migrate.run`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobPayload {
    /// The migration.
    pub migration: i64,
}

fn queue(id: ForgeMigrationId) -> Result<NewJob, Error> {
    NewJob::new(RUN_JOB)
        .payload(&JobPayload { migration: id.get() })
        .map(|job| job.unique(format!("migrate:{}", id.get())).max_attempts(3))
        .map_err(|_| Error::Internal)
}

/// The path of the project at the source from the project's address: `owner/name` (`group/sub/name`), without
/// `.git`; `None` when there are fewer than two parts.
fn source_path(url: &url::Url) -> Option<String> {
    let path = url
        .path()
        .trim_matches('/')
        .trim_end_matches(".git")
        .trim_matches('/');
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    (parts.len() >= 2).then(|| parts.join("/"))
}

/// Starts a migration: checks the input, stores it and queues the job. The new repository is made by the job.
///
/// Whoever may create a repository for the owner may migrate into it; a token needs `write:repository`.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `service` (`unknown_service`), `clone_url` (`required`,
/// `invalid`, `too_long`, `unsupported`, `address_refused`), `api_url`, `owner` (`unknown`), `name`,
/// `options.page_size`; `Conflict` `name_taken`, `limit_reached`.
pub async fn start_migration(ctx: &Ctx, actor: &Actor, input: StartMigration) -> Result<Migration, Error> {
    start(ctx, actor, input, true).await
}

async fn start(ctx: &Ctx, actor: &Actor, input: StartMigration, enqueue: bool) -> Result<Migration, Error> {
    access::create(actor, None)?;
    let service = Service::parse(&input.service);
    let parsed = parse_remote(&input.clone_url, false);
    let api = input.api_url.as_deref().map(|u| parse_remote(u, false));
    let mut v = Validation::new();
    if service.is_none() {
        v.check("service", Err(migrate_codes::UNKNOWN_SERVICE));
    }
    if let Err(code) = &parsed {
        v.check("clone_url", Err(code));
    }
    if let Some(Err(code)) = &api {
        v.check("api_url", Err(code));
    }
    if let Some(size) = input.options.page_size {
        v.check(
            "options.page_size",
            if (1..=100).contains(&size) {
                Ok(())
            } else {
                Err(codes::OUT_OF_RANGE)
            },
        );
    }
    if input.owner.is_none() && actor.user_id().is_none() {
        v.check("owner", Err(codes::REQUIRED));
    }
    v.finish()?;
    let (service, parsed) = (
        service.ok_or(Error::Internal)?,
        parsed.map_err(|_| Error::Internal)?,
    );
    let page_url = url::Url::parse(&parsed.url).map_err(|_| Error::Internal)?;
    let path = source_path(&page_url).ok_or_else(|| Error::invalid("clone_url", codes::INVALID))?;
    let name = input
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or_default().to_owned());
    let mut v = Validation::new();
    v.check("name", rules::check_name(&name));
    v.finish()?;
    guard(ctx, &parsed).await?;
    let base = match &api {
        Some(Ok(api)) => {
            guard(ctx, api).await?;
            api.url.trim_end_matches('/').to_owned()
        }
        _ => {
            let mut origin = page_url.clone();
            origin.set_path("");
            origin.set_query(None);
            origin.to_string().trim_end_matches('/').to_owned()
        }
    };
    let token = match input.token.as_deref().filter(|t| !t.is_empty()) {
        Some(t) if t.len() > crate::mirrors::CREDENTIAL_MAX_LEN => {
            return Err(Error::invalid("token", codes::TOO_LONG));
        }
        Some(t) => secrets::seal(&secrets::instance_key(ctx).await?, t)?,
        None => String::new(),
    };
    let options = serde_json::to_string(&StoredOptions {
        clone_url: parsed.url.clone(),
        options: input.options.clone(),
    })
    .map_err(|_| Error::Internal)?;
    let mut uow = ctx.write(actor).await?;
    let (new_owner, owner_row) = match &input.owner {
        Some(owner) => load_owner(&mut uow, actor, owner, "owner").await?,
        None => {
            let me = actor.user_id().ok_or(Error::Internal)?;
            let row = cove_store::users::get_owner(uow.tx(), me)
                .await?
                .ok_or(Error::Internal)?;
            (NewOwner::User(me), row)
        }
    };
    access::create(actor, Some(new_owner))?;
    let lower = rules::lower_name(&name);
    if cove_store::repos::name_taken(uow.tx(), owner_row.id, &lower, None).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    if matches!(new_owner, NewOwner::User(_)) {
        crate::limits::check_repository_count(ctx, actor, uow.tx(), owner_row.id).await?;
    }
    let starter = actor.user_id().unwrap_or(owner_row.id);
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &store::NewMigration {
            owner_id: starter,
            service: service.as_str(),
            base_url: &base,
            source_path: &path,
            repository_id: None,
            target_owner_id: owner_row.id,
            target_name: &name,
            token: &token,
            options: &options,
            step: "git",
            now,
        },
    )
    .await?;
    if enqueue {
        uow.enqueue(&queue(id)?).await?;
    }
    let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(Migration::from_row(&row))
}

fn is_admin(actor: &Actor) -> bool {
    match actor {
        Actor::System => true,
        Actor::User(user) => user.is_admin(),
        Actor::Token(token) => token.is_admin(),
        Actor::Anonymous | Actor::DeployKey(_) => false,
    }
}

/// Loads a migration the actor may see: the one who started it, administrators and `System`.
async fn load(ctx: &Ctx, actor: &Actor, id: i64) -> Result<MigrationRow, Error> {
    let row = store::get(ctx.store().reader(), ForgeMigrationId::new(id))
        .await?
        .ok_or(Error::NotFound)?;
    match actor {
        Actor::System => Ok(row),
        Actor::Anonymous | Actor::DeployKey(_) => Err(Error::Unauthenticated),
        Actor::User(_) | Actor::Token(_) => {
            if actor.user_id() == Some(row.owner_id) || is_admin(actor) {
                Ok(row)
            } else {
                Err(Error::NotFound)
            }
        }
    }
}

/// One migration.
///
/// Errors: `Unauthenticated`, `NotFound` (also someone else's).
pub async fn get_migration(ctx: &Ctx, actor: &Actor, id: i64) -> Result<Migration, Error> {
    Ok(Migration::from_row(&load(ctx, actor, id).await?))
}

/// The migrations of the actor, newest first (administrators and `System`: everybody's).
///
/// Errors: `Unauthenticated`; `Invalid` on `cursor`.
pub async fn list_migrations(ctx: &Ctx, actor: &Actor, page: PageRequest) -> Result<Page<Migration>, Error> {
    let owner = match actor {
        Actor::System => None,
        Actor::Anonymous | Actor::DeployKey(_) => return Err(Error::Unauthenticated),
        Actor::User(_) | Actor::Token(_) if is_admin(actor) => None,
        _ => Some(actor.user_id().ok_or(Error::Unauthenticated)?),
    };
    let before: Option<i64> = page.cursor.as_ref().map(|c| c.decode("migrations")).transpose()?;
    let limit = page.limit();
    let rows = store::list(ctx.store().reader(), owner, before, i64::from(limit) + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode("migrations", &row.id.get()),
        |row| Migration::from_row(&row),
    ))
}

/// Asks a migration to stop. A queued or failed one is cancelled at once; a running one stops after the page
/// it is writing. What was copied stays.
///
/// Errors: `Unauthenticated`, `NotFound`; `Conflict` `wrong_state` (it is done or cancelled already).
pub async fn cancel_migration(ctx: &Ctx, actor: &Actor, id: i64) -> Result<Migration, Error> {
    let row = load(ctx, actor, id).await?;
    if !matches!(row.state.as_str(), "queued" | "running" | "failed") {
        return Err(Error::conflict(migrate_codes::WRONG_STATE));
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::request_cancel(uow.tx(), row.id, now).await?;
    let row = store::get(uow.tx(), row.id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(Migration::from_row(&row))
}

/// Continues a failed or cancelled migration where it stopped, or runs a finished one again (which copies
/// only what the source gained since). Queues the job.
///
/// Errors: `Unauthenticated`, `NotFound`; `Conflict` `wrong_state` (it is queued or running).
pub async fn resume_migration(ctx: &Ctx, actor: &Actor, id: i64) -> Result<Migration, Error> {
    let row = load(ctx, actor, id).await?;
    if !matches!(row.state.as_str(), "failed" | "cancelled" | "done") {
        return Err(Error::conflict(migrate_codes::WRONG_STATE));
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    if row.state == "done" {
        // A new pass over everything after the git data.
        store::save(
            uow.tx(),
            row.id,
            &store::Save {
                state: "queued",
                step: "labels",
                cursor: 1,
                progress: "{}",
                error: "",
                now,
            },
        )
        .await?;
    }
    store::requeue(uow.tx(), row.id, now).await?;
    uow.enqueue(&queue(row.id)?).await?;
    let row = store::get(uow.tx(), row.id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(Migration::from_row(&row))
}

/// Starts a migration and runs it inside the call (the REST `POST /repos/migrate`): the result is the migration
/// as it ended. No job is queued.
///
/// Errors: as [`start_migration`]; a failed migration is returned, not an error (its `state` and `error` say).
pub async fn migrate_now(ctx: &Ctx, actor: &Actor, input: StartMigration) -> Result<Migration, Error> {
    let started = start(ctx, actor, input, false).await?;
    run_migration(ctx, actor, started.id).await
}
