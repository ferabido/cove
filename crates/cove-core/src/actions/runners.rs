//! Runners (E22.1): registration tokens, registering and declaring runners, and the management of runners
//! for the instance, an owner (a user or an organization) or a repository.
//!
//! | Function | Who may |
//! |---|---|
//! | [`reset_registration_token`], [`registration_token_info`], [`list_runners`], [`get_runner`], [`set_runner_disabled`], [`delete_runner`] | **instance** scope: administrators (a token: `read:admin` / `write:admin`). **owner** scope: the owner itself (a user), an organization's owners, administrators. **repository** scope: who may change the repository's settings. A token needs `read:repository` / `write:repository` below the instance scope |
//! | [`register_runner`] | whoever holds a registration token (the value is the credential) |
//! | [`authenticate_runner`], [`declare_runner`] | a runner with its uuid and secret |
//!
//! # Model
//!
//! A registration token belongs to a [`RunnerScope`]; there is one per scope, a new one replaces the old
//! one and the old one stops working. It registers any number of runners. A registered runner has a
//! **uuid** (public) and a **secret** (shown once, at registration; only its SHA-256 is stored) that it
//! sends with every call. Labels are strings `name[:schema[:arg]]` (`ubuntu-latest:docker://node:20`); the
//! name before the first `:` is what a job's `runs-on` matches.
//!
//! A runner is `offline` when it has not called for [`RUNNER_OFFLINE_AFTER`], `active` while it runs a
//! task and `idle` otherwise.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::actions::runners::{self as store, NewRunner, RunnerRow};
use cove_store::ids::RunnerId;
use serde::Serialize;
use subtle::ConstantTimeEq;

use super::{RunnerScope, hash_secret, new_secret};
use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::instance::administer;
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// A runner that has not called for this long is offline.
pub const RUNNER_OFFLINE_AFTER: Duration = Duration::from_secs(60);
/// The most labels a runner may have.
pub const LABELS_MAX: usize = 100;
/// The longest label.
pub const LABEL_MAX_LEN: usize = 255;
/// The longest runner name.
pub const NAME_MAX_LEN: usize = 255;
/// A runner's call is recorded at most this often.
const TOUCH_GAP_MILLIS: i64 = 10_000;

const RUNNERS_LIST: &str = "action_runners";

/// Whether a runner is there and working.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerStatus {
    /// Online, no task.
    Idle,
    /// Online and running a task.
    Active,
    /// Has not called lately.
    Offline,
}

impl RunnerStatus {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Active => "active",
            Self::Offline => "offline",
        }
    }
}

/// A runner, without its secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Runner {
    /// The id.
    pub id: RunnerId,
    /// The public identity.
    pub uuid: String,
    /// The name the runner gave itself (user content).
    pub name: String,
    /// What it is for.
    pub scope: RunnerScope,
    /// Its version.
    pub version: String,
    /// The labels as declared.
    pub labels: Vec<String>,
    /// The capability flags it advertises.
    pub capabilities: Vec<String>,
    /// The runner takes one job and goes.
    pub ephemeral: bool,
    /// The runner gets no jobs.
    pub disabled: bool,
    /// Whether it is there.
    pub status: RunnerStatus,
    /// Its last call.
    pub last_online_at: Option<Timestamp>,
    /// When it last got a task or reported on one.
    pub last_active_at: Option<Timestamp>,
    /// When it registered.
    pub created_at: Timestamp,
}

impl Runner {
    pub(crate) fn from_row(row: RunnerRow, now: Timestamp, busy: bool) -> Result<Self, Error> {
        let scope = row.scope().ok_or(Error::Internal)?;
        let online = row.last_online_at.is_some_and(|at| {
            now.as_unix_millis() - at.as_unix_millis() <= RUNNER_OFFLINE_AFTER.as_millis() as i64
        });
        let status = match (online, busy) {
            (false, _) => RunnerStatus::Offline,
            (true, true) => RunnerStatus::Active,
            (true, false) => RunnerStatus::Idle,
        };
        Ok(Self {
            id: row.id,
            uuid: row.uuid,
            name: row.name,
            scope: RunnerScope::from_store(scope),
            version: row.version,
            labels: serde_json::from_str(&row.labels).map_err(|_| Error::Internal)?,
            capabilities: serde_json::from_str(&row.capabilities).map_err(|_| Error::Internal)?,
            ephemeral: row.ephemeral,
            disabled: row.disabled,
            status,
            last_online_at: row.last_online_at,
            last_active_at: row.last_active_at,
            created_at: row.created_at,
        })
    }
}

/// Input of [`register_runner`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegisterRunner {
    /// The runner's name.
    pub name: String,
    /// The registration token (the credential).
    pub token: String,
    /// The runner's version.
    pub version: String,
    /// The labels.
    pub labels: Vec<String>,
    /// The capability flags.
    pub capabilities: Vec<String>,
    /// One job only.
    pub ephemeral: bool,
}

/// A registered runner with its secret, which is shown once.
#[derive(Clone, PartialEq, Eq)]
pub struct RegisteredRunner {
    /// The runner.
    pub runner: Runner,
    /// The secret the runner sends with every call. Not stored; not in `Debug`.
    pub token: String,
}

impl std::fmt::Debug for RegisteredRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredRunner")
            .field("runner", &self.runner)
            .finish_non_exhaustive()
    }
}

/// A registration token with its value, which is shown once.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistrationToken {
    /// The scope it registers runners for.
    pub scope: RunnerScope,
    /// The value. Not stored; not in `Debug`.
    pub value: String,
    /// When it was made.
    pub created_at: Timestamp,
}

impl std::fmt::Debug for RegistrationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistrationToken")
            .field("scope", &self.scope)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

/// A runner that proved itself with its secret: the identity of the runner calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerAuth {
    pub(crate) id: RunnerId,
    pub(crate) scope: RunnerScope,
    pub(crate) labels: Vec<String>,
    pub(crate) disabled: bool,
    pub(crate) ephemeral: bool,
    /// The public identity.
    pub uuid: String,
    /// The name.
    pub name: String,
}

impl RunnerAuth {
    /// The runner.
    pub fn id(&self) -> RunnerId {
        self.id
    }
}

fn check_labels(labels: &[String]) -> Result<Vec<String>, Error> {
    if labels.len() > LABELS_MAX {
        return Err(Error::invalid("labels", codes::TOO_LONG));
    }
    let mut checked = Vec::with_capacity(labels.len());
    for label in labels {
        let label = label.trim();
        if label.is_empty() || label.chars().any(char::is_control) {
            return Err(Error::invalid("labels", codes::INVALID));
        }
        if label.chars().count() > LABEL_MAX_LEN {
            return Err(Error::invalid("labels", codes::TOO_LONG));
        }
        if !checked.iter().any(|l| l == label) {
            checked.push(label.to_owned());
        }
    }
    Ok(checked)
}

fn check_flags(flags: &[String]) -> Vec<String> {
    flags
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty() && f.len() <= 64 && !f.chars().any(char::is_control))
        .take(32)
        .map(str::to_owned)
        .collect()
}

fn json(list: &[String]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".to_owned())
}

/// Registers a runner (`RunnerService.Register`). The registration token decides the scope.
///
/// Errors: `Unauthenticated` (an unknown or replaced registration token); `Invalid` on `name`
/// (`required`, `too_long`, `invalid`) and `labels` (`too_long`, `invalid`).
pub async fn register_runner(ctx: &Ctx, input: RegisterRunner) -> Result<RegisteredRunner, Error> {
    let name = input.name.trim();
    let mut v = Validation::new();
    if name.is_empty() {
        v.check("name", Err(codes::REQUIRED));
    } else if name.chars().count() > NAME_MAX_LEN {
        v.check("name", Err(codes::TOO_LONG));
    } else if name.chars().any(char::is_control) {
        v.check("name", Err(codes::INVALID));
    }
    let labels = match check_labels(&input.labels) {
        Ok(labels) => labels,
        Err(Error::Invalid { fields }) => {
            for field in fields {
                v.check("labels", Err(field.code));
            }
            Vec::new()
        }
        Err(other) => return Err(other),
    };
    let found =
        store::find_registration_token(ctx.store().reader(), &hash_secret(input.token.trim())).await?;
    let Some(token) = found.filter(|_| !input.token.trim().is_empty()) else {
        return Err(Error::Unauthenticated);
    };
    v.finish()?;
    let scope = token.scope().ok_or(Error::Internal)?;
    let uuid = super::new_uuid()?;
    let secret = new_secret()?;
    let capabilities = check_flags(&input.capabilities);
    let version: String = input
        .version
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    let id = store::insert(
        &mut tx,
        &NewRunner {
            uuid: &uuid,
            token_hash: &hash_secret(&secret),
            name,
            scope,
            version: &version,
            labels: &json(&labels),
            capabilities: &json(&capabilities),
            ephemeral: input.ephemeral,
            now,
        },
    )
    .await?;
    let row = store::get(&mut tx, id).await?.ok_or(Error::Internal)?;
    tx.commit().await?;
    Ok(RegisteredRunner {
        runner: Runner::from_row(row, now, false)?,
        token: secret,
    })
}

/// Proves a runner by its uuid and secret (the headers `x-runner-uuid` and `x-runner-token`). Records the
/// call (at most every ten seconds).
///
/// Errors: `Unauthenticated` for an unknown runner or a wrong secret, not told apart.
pub async fn authenticate_runner(ctx: &Ctx, uuid: &str, token: &str) -> Result<RunnerAuth, Error> {
    let found = store::get_by_uuid(ctx.store().reader(), uuid).await?;
    let hash = hash_secret(token);
    // The comparison runs for a missing runner too, so the answer does not tell which part was wrong.
    let stored = found.as_ref().map_or("", |row| row.token_hash.as_str());
    let same = bool::from(stored.as_bytes().ct_eq(hash.as_bytes()));
    let Some(row) = found.filter(|_| same && !token.is_empty()) else {
        return Err(Error::Unauthenticated);
    };
    let now = ctx.now();
    if row
        .last_online_at
        .is_none_or(|at| now.as_unix_millis() - at.as_unix_millis() >= TOUCH_GAP_MILLIS)
    {
        let mut tx = ctx.store().write().await?;
        store::touch(&mut tx, row.id, now).await?;
        tx.commit().await?;
    }
    let scope = row.scope().ok_or(Error::Internal)?;
    Ok(RunnerAuth {
        id: row.id,
        scope: RunnerScope::from_store(scope),
        labels: serde_json::from_str(&row.labels).map_err(|_| Error::Internal)?,
        disabled: row.disabled,
        ephemeral: row.ephemeral,
        uuid: row.uuid,
        name: row.name,
    })
}

/// Stores the version, labels and capabilities a runner declares when it starts
/// (`RunnerService.Declare`).
///
/// Errors: `Invalid` on `labels`.
pub async fn declare_runner(
    ctx: &Ctx,
    auth: &RunnerAuth,
    version: &str,
    labels: &[String],
    capabilities: &[String],
) -> Result<Runner, Error> {
    let labels = check_labels(labels)?;
    let capabilities = check_flags(capabilities);
    let version: String = version.chars().filter(|c| !c.is_control()).take(64).collect();
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    store::declare(
        &mut tx,
        auth.id,
        &version,
        &json(&labels),
        &json(&capabilities),
        now,
    )
    .await?;
    let row = store::get(&mut tx, auth.id).await?.ok_or(Error::NotFound)?;
    tx.commit().await?;
    Runner::from_row(row, now, false)
}

/// Checks that `actor` may manage the runners of `scope`.
pub(super) async fn authorize(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    access_kind: Access,
) -> Result<(), Error> {
    match scope {
        RunnerScope::Instance => administer(actor, access_kind),
        RunnerScope::Owner { owner } => {
            actor.require_scope(Scope::Category(access_kind, ScopeCategory::Repository))?;
            let Some(user) = actor.user_id() else {
                return Err(Error::Unauthenticated);
            };
            let is_admin = matches!(actor, Actor::System)
                || matches!(actor, Actor::User(u) if u.is_admin())
                || matches!(actor, Actor::Token(t) if t.is_admin());
            if is_admin || user == owner {
                return Ok(());
            }
            let org = cove_store::orgs::get(ctx.store().reader(), owner, Some(user)).await?;
            match org {
                Some(org) if org.viewer_owner => Ok(()),
                Some(org) if org.viewer_member => Err(Error::Forbidden),
                _ => Err(Error::NotFound),
            }
        }
        RunnerScope::Repository { repository } => {
            let mut resolver = access::Resolver::new(ctx, actor);
            let row = resolver
                .load(Db::Reader(ctx.store()), &RepoRef::Id(repository))
                .await?;
            resolver
                .authorize(Db::Reader(ctx.store()), row, Wanted::SETTINGS)
                .await?;
            Ok(())
        }
    }
}

/// Makes a new registration token for `scope` and returns its value (shown once). The token before it
/// stops working.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (a repository or owner the actor may not know).
pub async fn reset_registration_token(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
) -> Result<RegistrationToken, Error> {
    authorize(ctx, actor, scope, Access::Write).await?;
    let value = new_secret()?;
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    store::replace_registration_token(
        &mut tx,
        scope.to_store(),
        &hash_secret(&value),
        actor.user_id(),
        now,
    )
    .await?;
    tx.commit().await?;
    Ok(RegistrationToken {
        scope,
        value,
        created_at: now,
    })
}

/// When the registration token of `scope` was made; `None` when there is none. Not its value.
///
/// Errors: as [`reset_registration_token`], with read access.
pub async fn registration_token_info(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
) -> Result<Option<Timestamp>, Error> {
    authorize(ctx, actor, scope, Access::Read).await?;
    Ok(
        store::registration_token_of(ctx.store().reader(), scope.to_store())
            .await?
            .map(|row| row.created_at),
    )
}

/// Lists the runners of exactly this scope, by id.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_runners(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    page: PageRequest,
) -> Result<Page<Runner>, Error> {
    authorize(ctx, actor, scope, Access::Read).await?;
    let after: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(RUNNERS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        scope.to_store(),
        after.map(RunnerId::new),
        limit + 1,
    )
    .await?;
    let now = ctx.now();
    let busy = super::runs_busy(ctx, rows.iter().map(|r| r.id)).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let is_busy = busy.contains(&row.id);
        items.push(Runner::from_row(row, now, is_busy)?);
    }
    Ok(Page::from_probe(
        items,
        limit,
        |last| Cursor::encode(RUNNERS_LIST, &last.id.get()),
        |item| item,
    ))
}

async fn load(ctx: &Ctx, scope: RunnerScope, id: RunnerId) -> Result<RunnerRow, Error> {
    let row = store::get(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    if row.scope().map(RunnerScope::from_store) != Some(scope) {
        return Err(Error::NotFound);
    }
    Ok(row)
}

/// One runner of `scope`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (also for a runner of another scope).
pub async fn get_runner(ctx: &Ctx, actor: &Actor, scope: RunnerScope, id: RunnerId) -> Result<Runner, Error> {
    authorize(ctx, actor, scope, Access::Read).await?;
    let row = load(ctx, scope, id).await?;
    let busy = super::runs_busy(ctx, [row.id]).await?.contains(&row.id);
    Runner::from_row(row, ctx.now(), busy)
}

/// Switches a runner on or off: a disabled runner gets no jobs.
///
/// Errors: as [`get_runner`], with write access.
pub async fn set_runner_disabled(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    id: RunnerId,
    disabled: bool,
) -> Result<Runner, Error> {
    authorize(ctx, actor, scope, Access::Write).await?;
    load(ctx, scope, id).await?;
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    store::set_disabled(&mut tx, id, disabled, now).await?;
    let row = store::get(&mut tx, id).await?.ok_or(Error::NotFound)?;
    tx.commit().await?;
    let busy = super::runs_busy(ctx, [row.id]).await?.contains(&row.id);
    Runner::from_row(row, now, busy)
}

/// Deletes a runner. A task it was running stays in the run, abandoned; the reaper cancels it.
///
/// Errors: as [`get_runner`], with write access.
pub async fn delete_runner(ctx: &Ctx, actor: &Actor, scope: RunnerScope, id: RunnerId) -> Result<(), Error> {
    authorize(ctx, actor, scope, Access::Write).await?;
    load(ctx, scope, id).await?;
    let mut tx = ctx.store().write().await?;
    store::delete(&mut tx, id).await?;
    tx.commit().await?;
    Ok(())
}
