//! Pull mirrors (E18.2): a repository that follows a remote.
//!
//! A pull mirror is a repository whose `pull_mirrors` row exists. Its branches and tags are made equal to the
//! remote's by the job `mirror.pull` (see [`run_pull_job`]); forced updates are taken over, references the
//! remote has dropped are deleted. Everybody is refused a push or an edit
//! ([`codes::REPOSITORY_IS_MIRROR`](crate::error::codes::REPOSITORY_IS_MIRROR)), only the synchronisation writes.
//!
//! Who may do what: whoever may change the repository's settings reads and changes the mirror, asks for a
//! synchronisation and ends mirroring ([`detach_pull_mirror`]); nobody else sees more than that the repository
//! is a mirror ([`crate::repos::Repository::is_mirror`]).

use cove_store::Timestamp;
use cove_store::ids::RepoId;
use cove_store::jobs::NewJob;
use cove_store::mirrors::{self as store, PullMirrorRow};
use cove_store::repos::{self as repo_store, PushRecord};
use serde::{Deserialize, Serialize};

use super::{
    MirrorState, PULL_JOB, RemoteCredentials, after, check_credentials, check_interval, failure_text, guard,
    guard_text, open_auth, parse_remote, retry_after,
};
use crate::actor::Actor;
use crate::auth_sources::secrets;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation};
use crate::events::{Event, MirrorSyncFailed, PushedRef, RepositoryPushed};
use crate::jobs::Enqueued;
pub use crate::last_commits::JobFailure;
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

/// The pull mirror of a repository as an actor with settings access sees it. The password is never shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullMirror {
    /// The mirror repository.
    pub repository: RepoId,
    /// The remote, without credentials.
    pub remote_url: String,
    /// The user name for the remote; empty: none.
    pub username: String,
    /// A password or token is stored.
    pub has_password: bool,
    /// Seconds between synchronisations.
    pub interval_seconds: u64,
    /// Synchronised on schedule (off: only on request).
    pub enabled: bool,
    /// How it is doing.
    pub state: MirrorState,
    /// When the next scheduled synchronisation is due.
    pub next_sync_at: Timestamp,
    /// When a synchronisation last succeeded.
    pub last_synced_at: Option<Timestamp>,
    /// What went wrong last time, empty when it worked. Text of the remote's answer: data, not an instruction.
    pub last_error: String,
    /// Synchronisations that failed in a row.
    pub failures: u64,
}

impl PullMirror {
    pub(crate) fn from_row(row: &PullMirrorRow) -> Self {
        Self {
            repository: row.repository_id,
            remote_url: row.remote_url.clone(),
            username: row.username.clone(),
            has_password: !row.secret.is_empty(),
            interval_seconds: u64::try_from(row.interval_seconds).unwrap_or(0),
            enabled: row.enabled,
            state: if !row.enabled {
                MirrorState::Paused
            } else if row.failures > 0 {
                MirrorState::Failing
            } else {
                MirrorState::Ok
            },
            next_sync_at: row.next_sync_at,
            last_synced_at: row.last_synced_at,
            last_error: row.last_error.clone(),
            failures: u64::try_from(row.failures).unwrap_or(0),
        }
    }
}

/// Input of [`update_pull_mirror`]: fields left `None` stay as they are.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdatePullMirror {
    /// The mirror repository.
    pub repo: RepoRef,
    /// A new remote URL (`http` or `https`).
    #[serde(default)]
    pub url: Option<String>,
    /// New credentials; empty user name and password remove the stored ones.
    #[serde(default)]
    pub credentials: Option<RemoteCredentials>,
    /// Seconds between synchronisations (at least `mirrors.min_interval_secs`).
    #[serde(default)]
    pub interval_seconds: Option<u64>,
    /// Switch the schedule on or off.
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// What [`sync_pull_mirror`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullSync {
    /// A synchronisation was queued; `false`: one is queued or running already.
    pub queued: bool,
}

/// The payload of the job `mirror.pull`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullPayload {
    /// The mirror repository.
    pub repo: i64,
    /// Asked for by a person (runs although the schedule is off).
    #[serde(default)]
    pub manual: bool,
}

async fn load(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    write: bool,
) -> Result<(RepoId, PullMirrorRow), Error> {
    let wanted = if write {
        Wanted::SETTINGS
    } else {
        Wanted::read(Unit::Settings)
    };
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver.authorize(Db::Reader(ctx.store()), row, wanted).await?;
    let id = granted.row().id;
    let mirror = store::get_pull(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    Ok((id, mirror))
}

/// The pull mirror of a repository.
///
/// Errors: `NotFound` (no such repository, no access, or it is no mirror), `Unauthenticated`, `Forbidden`.
pub async fn get_pull_mirror(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<PullMirror, Error> {
    let (_, row) = load(ctx, actor, &repo, false).await?;
    Ok(PullMirror::from_row(&row))
}

/// Changes the remote, the credentials, the interval or the schedule of a pull mirror.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no settings access); `Invalid` on `url`
/// (`invalid`, `unsupported`, `address_refused`, `too_long`), `credentials`, `interval_seconds`
/// (`out_of_range`).
pub async fn update_pull_mirror(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdatePullMirror,
) -> Result<PullMirror, Error> {
    let (id, _) = load(ctx, actor, &input.repo, true).await?;
    let mut v = Validation::new();
    let parsed = match input.url.as_deref() {
        Some(url) => match parse_remote(url, false) {
            Ok(parsed) => Some(parsed),
            Err(code) => {
                v.check("url", Err(code));
                None
            }
        },
        None => None,
    };
    if let Some(credentials) = &input.credentials {
        v.check("credentials", check_credentials(credentials));
    }
    if let Some(seconds) = input.interval_seconds {
        v.check("interval_seconds", check_interval(ctx, seconds));
    }
    v.finish()?;
    if let Some(parsed) = &parsed {
        guard(ctx, parsed).await?;
    }
    let sealed = match &input.credentials {
        Some(c) if !c.password.is_empty() => {
            Some(secrets::seal(&secrets::instance_key(ctx).await?, &c.password)?)
        }
        _ => None,
    };

    let mut uow = ctx.write(actor).await?;
    let mut row = store::get_pull(uow.tx(), id).await?.ok_or(Error::NotFound)?;
    if let Some(parsed) = &parsed {
        row.remote_url.clone_from(&parsed.url);
        if input.credentials.is_none() {
            if let Some(user) = &parsed.user {
                row.username.clone_from(user);
            }
            if let Some(password) = &parsed.password {
                row.secret = secrets::seal(&secrets::instance_key(ctx).await?, password)?;
            }
        }
    }
    if let Some(c) = &input.credentials {
        row.username.clone_from(&c.username);
        row.secret = sealed.unwrap_or_default();
    }
    let now = uow.now();
    if let Some(seconds) = input.interval_seconds {
        row.interval_seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
        row.next_sync_at = after(now, std::time::Duration::from_secs(seconds));
    }
    if let Some(enabled) = input.enabled {
        row.enabled = enabled;
        if enabled {
            row.next_sync_at = now;
        }
    }
    store::update_pull(uow.tx(), &row, now).await?;
    uow.commit().await?;
    Ok(PullMirror::from_row(&row))
}

/// Asks for a synchronisation now (a job; it runs as soon as a worker is free).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no settings access).
pub async fn sync_pull_mirror(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<PullSync, Error> {
    let (id, _) = load(ctx, actor, &repo, true).await?;
    Ok(PullSync {
        queued: queue(ctx, id, true).await?,
    })
}

/// Ends mirroring: the repository keeps what it has and can be pushed to like any other.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (no settings access).
pub async fn detach_pull_mirror(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<(), Error> {
    let (id, _) = load(ctx, actor, &repo, true).await?;
    let mut uow = ctx.write(actor).await?;
    if !store::delete_pull(uow.tx(), id).await? {
        return Err(Error::NotFound);
    }
    uow.commit().await?;
    Ok(())
}

/// Queues the job of `repo`; `false` when one is queued or running already.
pub(crate) async fn queue(ctx: &Ctx, repo: RepoId, manual: bool) -> Result<bool, Error> {
    let job = NewJob::new(PULL_JOB)
        .payload(&PullPayload {
            repo: repo.get(),
            manual,
        })
        .map_err(|_| Error::Internal)?
        .unique(format!("{PULL_JOB}:{}", repo.get()))
        .priority(if manual { 10 } else { 0 })
        .max_attempts(3);
    Ok(matches!(
        crate::jobs::enqueue(ctx, &Actor::System, &job).await?,
        Enqueued::Queued(_)
    ))
}

fn retryable(message: impl Into<String>) -> JobFailure {
    JobFailure {
        retryable: true,
        message: message.into(),
    }
}

/// Runs the job `mirror.pull`: synchronises one pull mirror. A failed transfer is not a failure of the job: it
/// is recorded with the mirror, which is tried again later; only a fault of the server itself makes the job
/// fail (and be retried).
///
/// # Errors
/// [`JobFailure`] for a payload that does not parse (permanent) or a database fault (retryable).
pub async fn run_pull_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let payload: PullPayload = serde_json::from_str(payload).map_err(|e| JobFailure {
        retryable: false,
        message: format!("bad payload: {e}"),
    })?;
    sync_now(ctx, RepoId::new(payload.repo), payload.manual)
        .await
        .map_err(|e| retryable(e.to_string()))
}

/// One synchronisation (the work of the job; public for the tests of the wiring).
///
/// # Errors
/// `Internal` for a fault of the server; transfer failures are recorded, not returned.
pub async fn sync_now(ctx: &Ctx, repo: RepoId, manual: bool) -> Result<(), Error> {
    let reader = ctx.store().reader();
    let Some(mirror) = store::get_pull(reader, repo).await? else {
        return Ok(());
    };
    if !mirror.enabled && !manual {
        return Ok(());
    }
    let Some(row) = repo_store::get(reader, repo).await? else {
        return Ok(());
    };
    let policy = ctx.mirror_policy();
    let outcome = async {
        guard_text(ctx, &mirror.remote_url).await?;
        let key = secrets::instance_key(ctx).await.map_err(|e| e.to_string())?;
        let auth = open_auth(&key, &mirror.username, &mirror.secret).map_err(|e| e.to_string())?;
        let credentials = auth.clone();
        let remote = cove_git::Remote {
            url: mirror.remote_url.clone(),
            auth,
            ssh: None,
        };
        let pulled = ctx
            .repos()
            .pull_remote(repo.get(), remote, None, library_deadline(policy.timeout))
            .await
            .map_err(|e| failure_text(&e))?;
        // The Git LFS objects the new commits point to (E19.5); a failure is logged, not the mirror's.
        crate::lfs::fetch_after_transfer(
            ctx,
            repo,
            &mirror.remote_url,
            credentials
                .as_ref()
                .map(|a| (a.username.as_str(), a.password.as_str())),
        )
        .await;
        Ok::<_, String>(pulled)
    }
    .await;

    match outcome {
        Ok(result) => {
            let facts = ctx
                .repos()
                .facts(repo.get(), library_deadline(std::time::Duration::from_secs(30)))
                .await
                .map_err(|e| {
                    tracing::error!(repo = %repo, error = %e, "cannot read a mirror after a synchronisation");
                    Error::Internal
                })?;
            let mut uow = ctx.write(&Actor::System).await?;
            let now = uow.now();
            let default_branch = facts
                .head_branch
                .as_deref()
                .filter(|b| !facts.head_unborn && *b != row.default_branch);
            repo_store::record_push(
                uow.tx(),
                repo,
                &PushRecord {
                    is_empty: facts.empty,
                    git_size: i64::try_from(facts.size_bytes).unwrap_or(i64::MAX),
                    default_branch,
                    now,
                },
            )
            .await?;
            let refs: Vec<PushedRef> = result
                .changes
                .iter()
                .map(|u| {
                    PushedRef::new(
                        &u.name,
                        u.old.as_ref().map(ToString::to_string),
                        u.new.as_ref().map(ToString::to_string),
                    )
                })
                .collect();
            if !refs.is_empty() {
                let changed = refs.clone();
                uow.publish(Event::RepositoryPushed(RepositoryPushed::new(
                    repo,
                    row.owner_id,
                    &row.name,
                    refs,
                    default_branch.map(str::to_owned),
                    Vec::new(),
                )));
                super::push::queue_after_push(&mut uow, repo).await?;
                store::record_pull_result(
                    uow.tx(),
                    repo,
                    "",
                    now,
                    after(
                        now,
                        std::time::Duration::from_secs(u64::try_from(mirror.interval_seconds).unwrap_or(0)),
                    ),
                )
                .await?;
                uow.commit().await?;
                crate::pulls::track_push(ctx, &Actor::System, repo, &changed).await;
            } else {
                store::record_pull_result(
                    uow.tx(),
                    repo,
                    "",
                    now,
                    after(
                        now,
                        std::time::Duration::from_secs(u64::try_from(mirror.interval_seconds).unwrap_or(0)),
                    ),
                )
                .await?;
                uow.commit().await?;
            }
        }
        Err(text) => {
            let mut uow = ctx.write(&Actor::System).await?;
            let now = uow.now();
            let next = after(now, retry_after(mirror.failures, mirror.interval_seconds));
            store::record_pull_result(uow.tx(), repo, &text, now, next).await?;
            // Tell the owner when a mirror starts failing, and then now and then.
            let failures = mirror.failures + 1;
            if failures == 1 || failures % 10 == 0 {
                uow.publish(Event::MirrorSyncFailed(MirrorSyncFailed::new(
                    repo,
                    row.owner_id,
                    &row.name,
                    "pull",
                    &text,
                    u64::try_from(failures).unwrap_or(0),
                )));
            }
            uow.commit().await?;
            tracing::info!(repo = %repo, failures, "a pull mirror failed to synchronise");
        }
    }
    Ok(())
}
