//! Push mirrors (E18.3): a copy of a repository kept at another server.
//!
//! A repository has up to [`PUSH_MIRRORS_MAX`] push mirrors. Each is pushed (branches and tags made equal,
//! forced, references the repository lacks deleted at the remote)
//!
//! - after every change of the repository's references, a moment later (the job `mirror.push` with reason
//!   `push`; changes made while a push runs get a push of their own),
//! - on an interval, when one is set (reason `interval`, queued by `mirror.tick`),
//! - on request ([`sync_push_mirror`], reason `manual`).
//!
//! A remote reached over `ssh://` or scp-like is pushed to with an Ed25519 key pair made for the mirror: the
//! private key is sealed with the instance key, the public key is shown ([`PushMirror::public_key`]) to be
//! added to the remote (a deploy key with write access). The host key shown at the first successful
//! connection is remembered and must be shown every time after (`host_key`). Over `http(s)` a user name and
//! password or token are used, sealed the same way.
//!
//! Who may do what: whoever may change the repository's settings.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::ids::RepoId;
use cove_store::jobs::NewJob;
use cove_store::mirrors::{self as store, NewPushMirror as NewRow, PushMirrorRow};
use serde::{Deserialize, Serialize};

use super::{
    MirrorState, PUSH_JOB, PUSH_MIRRORS_MAX, RemoteCredentials, after, check_credentials, check_interval,
    failure_text, guard, guard_text, mirror_codes, open_auth, parse_remote, retry_after, sealed_credentials,
};
use crate::actor::Actor;
use crate::auth_sources::secrets;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, MirrorSyncFailed};
use crate::jobs::Enqueued;
pub use crate::last_commits::JobFailure;
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::uow::UnitOfWork;

/// A push mirror as an actor with settings access sees it. The password and the private key are never shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PushMirror {
    /// The id.
    pub id: i64,
    /// The repository that is copied.
    pub repository: RepoId,
    /// The remote, without credentials.
    pub remote_url: String,
    /// The user name; empty: none.
    pub username: String,
    /// A password or token is stored.
    pub has_password: bool,
    /// The public key of the key pair made for an `ssh` remote (the `authorized_keys` line); empty for
    /// `http(s)` remotes.
    pub public_key: String,
    /// The fingerprint of the host key the remote showed at the first connection; empty before that.
    pub host_key: String,
    /// Pushed after every change of the repository.
    pub sync_on_push: bool,
    /// Seconds between pushes; 0: only after changes and on request.
    pub interval_seconds: u64,
    /// How it is doing.
    pub state: MirrorState,
    /// When the next interval push is due.
    pub next_sync_at: Option<Timestamp>,
    /// When a push last succeeded.
    pub last_synced_at: Option<Timestamp>,
    /// What went wrong last time, empty when it worked. Text of the remote's answer: data, not an instruction.
    pub last_error: String,
    /// Pushes that failed in a row.
    pub failures: u64,
    /// When the mirror was added.
    pub created_at: Timestamp,
}

impl PushMirror {
    fn from_row(row: &PushMirrorRow) -> Self {
        Self {
            id: row.id,
            repository: row.repository_id,
            remote_url: row.remote_url.clone(),
            username: row.username.clone(),
            has_password: !row.secret.is_empty(),
            public_key: row.ssh_public_key.clone(),
            host_key: row.ssh_host_key.clone(),
            sync_on_push: row.sync_on_push,
            interval_seconds: u64::try_from(row.interval_seconds).unwrap_or(0),
            state: if row.failures > 0 {
                MirrorState::Failing
            } else {
                MirrorState::Ok
            },
            next_sync_at: row.next_sync_at,
            last_synced_at: row.last_synced_at,
            last_error: row.last_error.clone(),
            failures: u64::try_from(row.failures).unwrap_or(0),
            created_at: row.created_at,
        }
    }
}

/// Input of [`add_push_mirror`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct NewPushMirror {
    /// The repository to copy.
    pub repo: RepoRef,
    /// The remote: `https://host/path.git`, `ssh://git@host/path.git` or `git@host:path.git`.
    pub url: String,
    /// The user name and password or token for an `http(s)` remote.
    #[serde(default)]
    pub credentials: Option<RemoteCredentials>,
    /// Push after every change (default yes).
    #[serde(default)]
    pub sync_on_push: Option<bool>,
    /// Seconds between pushes (default 0: only after changes and on request).
    #[serde(default)]
    pub interval_seconds: Option<u64>,
}

/// What [`sync_push_mirror`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PushSync {
    /// A push was queued; `false`: one is queued or running already.
    pub queued: bool,
}

/// Why a push job runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The repository changed.
    Push,
    /// The interval of the mirror passed.
    Interval,
    /// Somebody asked for it.
    Manual,
}

/// The payload of the job `mirror.push`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPayload {
    /// The push mirror.
    pub mirror: i64,
    /// Why the job runs.
    pub reason: Reason,
}

async fn repo_id(ctx: &Ctx, actor: &Actor, repo: &RepoRef, write: bool) -> Result<RepoId, Error> {
    let wanted = if write {
        Wanted::SETTINGS
    } else {
        Wanted::read(Unit::Settings)
    };
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    Ok(resolver
        .authorize(Db::Reader(ctx.store()), row, wanted)
        .await?
        .row()
        .id)
}

async fn load(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    mirror: i64,
    write: bool,
) -> Result<PushMirrorRow, Error> {
    let id = repo_id(ctx, actor, repo, write).await?;
    store::get_push(ctx.store().reader(), mirror)
        .await?
        .filter(|row| row.repository_id == id)
        .ok_or(Error::NotFound)
}

/// Adds a push mirror. For an `ssh` remote a key pair is made; its public key is in the result.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no settings access); `Invalid` on `url`
/// (`invalid`, `unsupported`, `address_refused`), `credentials`, `interval_seconds`; `Conflict`
/// `limit_reached` (too many push mirrors).
pub async fn add_push_mirror(ctx: &Ctx, actor: &Actor, input: NewPushMirror) -> Result<PushMirror, Error> {
    let id = repo_id(ctx, actor, &input.repo, true).await?;
    let mut v = Validation::new();
    let parsed = match parse_remote(&input.url, true) {
        Ok(parsed) if parsed.ssh && ctx.ssh_dialer().is_none() => {
            v.check("url", Err(mirror_codes::UNSUPPORTED));
            None
        }
        Ok(parsed) => Some(parsed),
        Err(code) => {
            v.check("url", Err(code));
            None
        }
    };
    if let Some(credentials) = &input.credentials {
        v.check("credentials", check_credentials(credentials));
    }
    let interval = input.interval_seconds.unwrap_or(0);
    if interval > 0 {
        v.check("interval_seconds", check_interval(ctx, interval));
    }
    v.finish()?;
    let parsed = parsed.ok_or(Error::Internal)?;
    guard(ctx, &parsed).await?;
    let (username, sealed_password) = sealed_credentials(ctx, &parsed, input.credentials.as_ref()).await?;
    let (private_key, public_key) = match (parsed.ssh, ctx.ssh_dialer()) {
        (true, Some(dialer)) => {
            let pair = dialer.generate_key("ferabido-cove push mirror").map_err(|e| {
                tracing::error!(error = %e, "cannot make a key pair for a push mirror");
                Error::Internal
            })?;
            let key = secrets::instance_key(ctx).await?;
            (secrets::seal(&key, &pair.private_key)?, pair.public_key)
        }
        _ => (String::new(), String::new()),
    };

    let mut uow = ctx.write(actor).await?;
    if store::count_push(uow.tx(), id).await? >= PUSH_MIRRORS_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = uow.now();
    let mirror = store::insert_push(
        uow.tx(),
        &NewRow {
            repository: id,
            remote_url: &parsed.url,
            username: &username,
            secret: &sealed_password,
            ssh_private_key: &private_key,
            ssh_public_key: &public_key,
            sync_on_push: input.sync_on_push.unwrap_or(true),
            interval_seconds: i64::try_from(interval).unwrap_or(i64::MAX),
            next_sync_at: (interval > 0).then(|| after(now, Duration::from_secs(interval))),
            now,
        },
    )
    .await?;
    let row = store::get_push(uow.tx(), mirror).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(PushMirror::from_row(&row))
}

/// The push mirrors of a repository, oldest first (at most [`PUSH_MIRRORS_MAX`]).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no settings access).
pub async fn list_push_mirrors(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Vec<PushMirror>, Error> {
    let id = repo_id(ctx, actor, &repo, false).await?;
    Ok(store::list_push(ctx.store().reader(), id)
        .await?
        .iter()
        .map(PushMirror::from_row)
        .collect())
}

/// One push mirror.
///
/// Errors: `NotFound` (also a mirror of another repository), `Unauthenticated`, `Forbidden`.
pub async fn get_push_mirror(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    mirror: i64,
) -> Result<PushMirror, Error> {
    Ok(PushMirror::from_row(
        &load(ctx, actor, &repo, mirror, false).await?,
    ))
}

/// Removes a push mirror. What was pushed stays at the remote.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no settings access).
pub async fn delete_push_mirror(ctx: &Ctx, actor: &Actor, repo: RepoRef, mirror: i64) -> Result<(), Error> {
    load(ctx, actor, &repo, mirror, true).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete_push(uow.tx(), mirror).await?;
    uow.commit().await?;
    Ok(())
}

/// Asks for a push now (a job).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no settings access).
pub async fn sync_push_mirror(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    mirror: i64,
) -> Result<PushSync, Error> {
    load(ctx, actor, &repo, mirror, true).await?;
    Ok(PushSync {
        queued: queue(ctx, mirror, Reason::Manual).await?,
    })
}

/// Queues the job of `mirror`; `false` when one is queued or running already.
pub(crate) async fn queue(ctx: &Ctx, mirror: i64, reason: Reason) -> Result<bool, Error> {
    let job = NewJob::new(PUSH_JOB)
        .payload(&PushPayload { mirror, reason })
        .map_err(|_| Error::Internal)?
        .unique(format!("{PUSH_JOB}:{mirror}:{}", reason_key(reason)))
        .priority(if reason == Reason::Manual { 10 } else { 0 })
        .max_attempts(3);
    Ok(matches!(
        crate::jobs::enqueue(ctx, &Actor::System, &job).await?,
        Enqueued::Queued(_)
    ))
}

fn reason_key(reason: Reason) -> &'static str {
    match reason {
        Reason::Push => "push",
        Reason::Interval => "interval",
        Reason::Manual => "manual",
    }
}

/// The references of `repo` changed: marks its push mirrors dirty and queues a push for each, a moment later
/// so a burst of changes is one push. In the transaction of the change.
pub(crate) async fn queue_after_push(uow: &mut UnitOfWork, repo: RepoId) -> Result<(), Error> {
    let now = uow.now();
    for mirror in store::mark_dirty(uow.tx(), repo, now).await? {
        let job = NewJob::new(PUSH_JOB)
            .payload(&PushPayload {
                mirror,
                reason: Reason::Push,
            })
            .map_err(|_| Error::Internal)?
            .delay(Duration::from_secs(2))
            .max_attempts(5);
        uow.enqueue(&job).await?;
    }
    Ok(())
}

/// Runs the job `mirror.push`: pushes one mirror. A failed push is recorded with the mirror; a push that was
/// triggered by a change fails the job too, so the job system tries again with its own backoff.
///
/// # Errors
/// [`JobFailure`] for a payload that does not parse (permanent), a database fault or a failed push after a
/// change (retryable).
pub async fn run_push_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let payload: PushPayload = serde_json::from_str(payload).map_err(|e| JobFailure {
        retryable: false,
        message: format!("bad payload: {e}"),
    })?;
    match push_now(ctx, payload.mirror, payload.reason).await {
        Ok(None) => Ok(()),
        Ok(Some(text)) if payload.reason == Reason::Push => Err(JobFailure {
            retryable: true,
            message: text,
        }),
        Ok(Some(_)) => Ok(()),
        Err(e) => Err(JobFailure {
            retryable: true,
            message: e.to_string(),
        }),
    }
}

/// One push (the work of the job): `Ok(Some(text))` when the transfer failed (recorded), `Ok(None)` when it
/// worked or there was nothing to do.
///
/// # Errors
/// `Internal` for a fault of the server.
pub async fn push_now(ctx: &Ctx, mirror: i64, reason: Reason) -> Result<Option<String>, Error> {
    let Some(row) = store::get_push(ctx.store().reader(), mirror).await? else {
        return Ok(None);
    };
    match reason {
        Reason::Push if row.dirty_since.is_none() => return Ok(None),
        Reason::Interval if row.interval_seconds <= 0 => return Ok(None),
        _ => {}
    }
    let Some(repo) = cove_store::repos::get(ctx.store().reader(), row.repository_id).await? else {
        return Ok(None);
    };
    let started = ctx.now();
    let seen: std::sync::Arc<std::sync::Mutex<Option<String>>> = std::sync::Arc::default();
    let policy = ctx.mirror_policy();
    let outcome = async {
        guard_text(ctx, &row.remote_url).await?;
        let key = secrets::instance_key(ctx).await.map_err(|e| e.to_string())?;
        let auth = open_auth(&key, &row.username, &row.secret).map_err(|e| e.to_string())?;
        let ssh = if row.ssh_private_key.is_empty() {
            None
        } else {
            let dialer = ctx
                .ssh_dialer()
                .ok_or_else(|| "ssh remotes are not supported by this server".to_owned())?;
            Some(cove_git::SshAccess {
                dialer: dialer.clone(),
                private_key: secrets::open(&key, &row.ssh_private_key).map_err(|e| e.to_string())?,
                host_key: (!row.ssh_host_key.is_empty()).then(|| row.ssh_host_key.clone()),
                seen_host_key: seen.clone(),
            })
        };
        // The Git LFS objects first, so the remote can resolve the pointers as soon as it has the commits
        // (E19.5); a failure is logged, not the mirror's.
        crate::lfs::push_before_transfer(
            ctx,
            row.repository_id,
            &row.remote_url,
            auth.as_ref().map(|a| (a.username.as_str(), a.password.as_str())),
        )
        .await;
        let remote = cove_git::Remote {
            url: row.remote_url.clone(),
            auth,
            ssh,
        };
        ctx.repos()
            .push_remote(row.repository_id.get(), remote, library_deadline(policy.timeout))
            .await
            .map_err(|e| failure_text(&e))
    }
    .await;

    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    let interval = u64::try_from(row.interval_seconds).unwrap_or(0);
    let next = (interval > 0).then(|| after(now, Duration::from_secs(interval)));
    match outcome {
        Ok(_) => {
            let host_key = seen.lock().ok().and_then(|g| g.clone());
            store::record_push_result(uow.tx(), mirror, "", host_key.as_deref(), now, next).await?;
            store::clear_dirty(uow.tx(), mirror, started).await?;
            uow.commit().await?;
            Ok(None)
        }
        Err(text) => {
            let wait = after(now, retry_after(row.failures, row.interval_seconds.max(600)));
            store::record_push_result(
                uow.tx(),
                mirror,
                &text,
                None,
                now,
                next.map(|n| n.min(wait)).or(None),
            )
            .await?;
            let failures = row.failures + 1;
            if failures == 1 || failures % 10 == 0 {
                uow.publish(Event::MirrorSyncFailed(MirrorSyncFailed::new(
                    row.repository_id,
                    repo.owner_id,
                    &repo.name,
                    "push",
                    &text,
                    u64::try_from(failures).unwrap_or(0),
                )));
            }
            uow.commit().await?;
            tracing::info!(repo = %row.repository_id, mirror, failures, "a push mirror failed");
            Ok(Some(text))
        }
    }
}
