//! Mirrors and imports (E18.1 to E18.3; docs/dev/mirrors.md): repositories that come from, follow or feed a
//! remote repository.
//!
//! - **Import by URL** ([`crate::repos::import_repository`]): a new repository gets the branches and tags of a
//!   remote, once. With `mirror` set it also becomes a **pull mirror**.
//! - **Pull mirror** ([`pull`]): a repository that follows a remote on an interval or on request. Branches
//!   and tags are made equal to the remote's (forced updates included), references the remote lacks are
//!   deleted. Nobody can push to it or edit its files ([`codes::REPOSITORY_IS_MIRROR`]); its issues, pull
//!   requests and settings work as usual.
//! - **Push mirror** ([`push`]): a copy of a repository kept at another server, pushed after every push to
//!   the repository, on an interval and on request. A remote reached over `ssh://` uses a key pair made for
//!   the mirror; its public key is shown so it can be added to the remote.
//!
//! # Rules shared by all of them
//!
//! - The URL is **user input**. Only `http://` and `https://` (import, pull mirrors) and also `ssh://` and
//!   scp-like addresses (push mirrors, when the server has an SSH client) are accepted; the URL is stored
//!   without credentials. Before every transfer the host is resolved and every address checked by the same
//!   guard as webhooks ([`crate::hooks::WebhookSender::check_remote`], setting `webhooks.allowed_hosts`);
//!   non-public addresses are refused. Redirects are never followed and no proxy is used (`cove_git::mirror`).
//! - **Credentials** are sealed with the instance key like other secrets ([`crate::auth_sources`]), never
//!   shown again (`has_password`), never part of an event, a log line or an error text.
//! - Transfers run on the library, in process, with a time limit ([`MirrorPolicy::timeout`]); no program is
//!   started.
//! - Scheduling is the job `mirror.tick` (every 30 seconds): it queues a unique job `mirror.pull` or
//!   `mirror.push` for every mirror whose time has come. A failed synchronisation is recorded with the mirror
//!   (`last_error`, `failures`), retried with a growing wait (a minute, doubling, at most the interval) and
//!   reported to the owner by [`crate::events::Event::MirrorSyncFailed`] when it starts failing.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::ids::RepoId;
use serde::{Deserialize, Serialize};

use crate::auth_sources::secrets;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

pub mod pull;
pub mod push;

pub use pull::{
    PullMirror, PullSync, UpdatePullMirror, detach_pull_mirror, get_pull_mirror, run_pull_job,
    sync_pull_mirror, update_pull_mirror,
};
pub use push::{
    NewPushMirror, PushMirror, PushSync, add_push_mirror, delete_push_mirror, get_push_mirror,
    list_push_mirrors, run_push_job, sync_push_mirror,
};

/// The job that looks for mirrors that are due and queues their synchronisation.
pub const TICK_JOB: &str = "mirror.tick";
/// The job that synchronises one pull mirror (payload: [`pull::PullPayload`]).
pub const PULL_JOB: &str = "mirror.pull";
/// The job that pushes one push mirror (payload: [`push::PushPayload`]).
pub const PUSH_JOB: &str = "mirror.push";

/// How often the tick job runs.
pub const TICK_EVERY: Duration = Duration::from_secs(30);

/// The most push mirrors one repository has.
pub const PUSH_MIRRORS_MAX: i64 = 10;
/// The longest remote URL.
pub const URL_MAX_LEN: usize = 2048;
/// The longest user name or password for a remote.
pub const CREDENTIAL_MAX_LEN: usize = 1024;
/// Mirrors queued per tick at most (the rest follows at the next tick).
const TICK_BATCH: i64 = 200;

/// Codes of the mirror services (field and conflict codes; interfaces translate them).
pub mod mirror_codes {
    /// The URL leads to an address the instance does not allow (a non-public one, see
    /// `webhooks.allowed_hosts`).
    pub const ADDRESS_REFUSED: &str = "address_refused";
    /// The URL is of a kind this server does not transfer with (a scheme, or ssh without an SSH client).
    pub const UNSUPPORTED: &str = "unsupported";
    /// The remote server could not be reached.
    pub const REMOTE_UNREACHABLE: &str = "remote_unreachable";
    /// The remote server refused the credentials (or wants some).
    pub const REMOTE_LOGIN_REFUSED: &str = "remote_login_refused";
    /// The remote answered, but the transfer did not work (not a repository, a protocol error).
    pub const REMOTE_FAILED: &str = "remote_failed";
    /// The repository is no mirror.
    pub const NOT_A_MIRROR: &str = "not_a_mirror";
}

/// What the services need to know of the schedule and limits of mirrors (`mirrors.*` settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorPolicy {
    /// The shortest interval a mirror may have.
    pub min_interval: Duration,
    /// The interval of a mirror made without one.
    pub default_interval: Duration,
    /// An import or one synchronisation takes at most this long.
    pub timeout: Duration,
}

impl Default for MirrorPolicy {
    fn default() -> Self {
        Self {
            min_interval: Duration::from_secs(600),
            default_interval: Duration::from_secs(8 * 3600),
            timeout: Duration::from_secs(3600),
        }
    }
}

/// A user name and a password or token for a remote. `Debug` shows neither.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RemoteCredentials {
    /// The user name; may be empty for a token.
    #[serde(default)]
    pub username: String,
    /// The password or token; empty removes the stored one (when changing a mirror).
    #[serde(default)]
    pub password: String,
}

impl std::fmt::Debug for RemoteCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteCredentials").finish_non_exhaustive()
    }
}

/// How a mirror is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MirrorState {
    /// The last synchronisation worked, or none ran yet.
    Ok,
    /// The last synchronisation failed.
    Failing,
    /// Synchronised only on request (a pull mirror that is switched off).
    Paused,
}

/// A remote URL as stored: without credentials, and what it leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedRemote {
    /// The URL to store and transfer with, without a user name and password.
    pub(crate) url: String,
    /// The URL is `ssh://` or scp-like.
    pub(crate) ssh: bool,
    /// The user name found in the URL, if any.
    pub(crate) user: Option<String>,
    /// The password found in the URL, if any.
    pub(crate) password: Option<String>,
    /// The URL the address guard looks at (host and port).
    pub(crate) guard_url: url::Url,
}

/// Parses and cleans a remote URL. `allow_ssh`: `ssh://` and scp-like addresses are accepted.
pub(crate) fn parse_remote(text: &str, allow_ssh: bool) -> Result<ParsedRemote, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Err(codes::REQUIRED);
    }
    if text.len() > URL_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(codes::INVALID);
    }
    if cove_git::is_ssh_url(text) {
        if !allow_ssh {
            return Err(mirror_codes::UNSUPPORTED);
        }
        return parse_ssh(text);
    }
    let mut url = url::Url::parse(text).map_err(|_| codes::INVALID)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(mirror_codes::UNSUPPORTED);
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(codes::INVALID);
    }
    let user = (!url.username().is_empty()).then(|| percent_decode(url.username()));
    let password = url.password().map(percent_decode);
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    let guard_url = url.clone();
    Ok(ParsedRemote {
        url: url.to_string(),
        ssh: false,
        user,
        password,
        guard_url,
    })
}

fn percent_decode(text: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", text.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

fn parse_ssh(text: &str) -> Result<ParsedRemote, &'static str> {
    // `ssh://[user@]host[:port]/path` or scp-like `[user@]host:path`.
    let guard = if text.contains("://") {
        let url = url::Url::parse(text).map_err(|_| codes::INVALID)?;
        if url.scheme() != "ssh" || url.host_str().is_none_or(str::is_empty) || url.password().is_some() {
            return Err(codes::INVALID);
        }
        url
    } else {
        let (authority, path) = text.split_once(':').ok_or(codes::INVALID)?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        if host.is_empty() || path.is_empty() || host.contains('/') {
            return Err(codes::INVALID);
        }
        url::Url::parse(&format!("ssh://{host}/")).map_err(|_| codes::INVALID)?
    };
    Ok(ParsedRemote {
        url: text.to_owned(),
        ssh: true,
        user: None,
        password: None,
        guard_url: guard,
    })
}

/// Refuses a URL that leads to an address the instance does not allow (the guard of webhooks).
pub(crate) async fn guard(ctx: &Ctx, parsed: &ParsedRemote) -> Result<(), Error> {
    let Some(sender) = ctx.webhook_sender() else {
        // Without the guard nothing leaves the server.
        return Err(Error::invalid("url", mirror_codes::ADDRESS_REFUSED));
    };
    sender
        .check_remote(&parsed.guard_url)
        .await
        .map_err(|_| Error::invalid("url", mirror_codes::ADDRESS_REFUSED))
}

/// The guard for a stored URL at transfer time: the reason as text for `last_error`.
pub(crate) async fn guard_text(ctx: &Ctx, url: &str) -> Result<(), String> {
    let parsed = parse_remote(url, true).map_err(|_| "the stored address is not valid".to_owned())?;
    match ctx.webhook_sender() {
        None => Err("the address is not allowed".to_owned()),
        Some(sender) => sender
            .check_remote(&parsed.guard_url)
            .await
            .map_err(|_| "the address is not allowed (see webhooks.allowed_hosts)".to_owned()),
    }
}

/// The interval as seconds, checked against the policy.
pub(crate) fn check_interval(ctx: &Ctx, seconds: u64) -> Result<(), &'static str> {
    let policy = ctx.mirror_policy();
    if seconds < policy.min_interval.as_secs() {
        return Err(codes::OUT_OF_RANGE);
    }
    if seconds > 366 * 24 * 3600 {
        return Err(codes::OUT_OF_RANGE);
    }
    Ok(())
}

pub(crate) fn check_credentials(credentials: &RemoteCredentials) -> Result<(), &'static str> {
    if credentials.username.len() > CREDENTIAL_MAX_LEN || credentials.password.len() > CREDENTIAL_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if credentials.username.chars().any(char::is_control)
        || credentials.password.chars().any(char::is_control)
    {
        return Err(codes::INVALID);
    }
    Ok(())
}

/// The credentials to store for a new mirror: the explicit ones win over those found in the URL. Returns
/// the user name and the sealed password.
pub(crate) async fn sealed_credentials(
    ctx: &Ctx,
    parsed: &ParsedRemote,
    explicit: Option<&RemoteCredentials>,
) -> Result<(String, String), Error> {
    let (user, password) = match explicit {
        Some(c) if !c.username.is_empty() || !c.password.is_empty() => {
            (c.username.clone(), c.password.clone())
        }
        _ => (
            parsed.user.clone().unwrap_or_default(),
            parsed.password.clone().unwrap_or_default(),
        ),
    };
    let sealed = if password.is_empty() {
        String::new()
    } else {
        secrets::seal(&secrets::instance_key(ctx).await?, &password)?
    };
    Ok((user, sealed))
}

/// The remote to transfer with: the URL, the credentials unsealed, the SSH way in.
pub(crate) fn open_auth(
    key: &[u8; 32],
    username: &str,
    sealed: &str,
) -> Result<Option<cove_git::RemoteAuth>, Error> {
    if sealed.is_empty() {
        return Ok(None);
    }
    Ok(Some(cove_git::RemoteAuth {
        username: username.to_owned(),
        password: secrets::open(key, sealed)?,
    }))
}

/// The error of a failed transfer as a service error.
pub(crate) fn remote_error(repo: Option<RepoId>, what: &'static str, error: &cove_git::GitError) -> Error {
    use cove_git::{GitError, RemoteFailure};
    match error {
        GitError::Remote { kind, detail } => {
            tracing::info!(?repo, what, detail = %detail, "a transfer with a remote failed");
            Error::conflict(match kind {
                RemoteFailure::Unsupported => mirror_codes::UNSUPPORTED,
                RemoteFailure::Unreachable => mirror_codes::REMOTE_UNREACHABLE,
                RemoteFailure::LoginRefused => mirror_codes::REMOTE_LOGIN_REFUSED,
                _ => mirror_codes::REMOTE_FAILED,
            })
        }
        GitError::DeadlineExceeded | GitError::Cancelled => Error::DeadlineExceeded,
        other => {
            tracing::error!(?repo, what, error = %other, "a transfer with a remote failed");
            Error::Internal
        }
    }
}

/// The text of a failed transfer for `last_error`: short, without credentials.
pub(crate) fn failure_text(error: &cove_git::GitError) -> String {
    use cove_git::GitError;
    match error {
        GitError::Remote { detail, .. } => detail.clone(),
        GitError::DeadlineExceeded => "the transfer took too long".to_owned(),
        GitError::Cancelled => "the transfer was cancelled".to_owned(),
        other => {
            tracing::error!(error = %other, "a mirror transfer failed inside the server");
            "the server could not run the transfer".to_owned()
        }
    }
}

/// The wait before the next attempt after `failures` failures in a row: a minute, doubling, at most the
/// interval.
pub(crate) fn retry_after(failures: i64, interval_seconds: i64) -> Duration {
    let exp = u32::try_from(failures.clamp(0, 12)).unwrap_or(12);
    let wait = 60u64.saturating_mul(1u64 << exp);
    let cap = u64::try_from(interval_seconds).unwrap_or(600).max(60);
    Duration::from_secs(wait.min(cap))
}

pub(crate) fn after(now: Timestamp, wait: Duration) -> Timestamp {
    now.checked_add(wait).unwrap_or(now)
}

/// Queues the synchronisation of what is due now (the job `mirror.tick`). Returns how many jobs were
/// queued. `System` only.
///
/// Errors: `Forbidden` for any other actor; `Internal` when the database fails.
pub async fn run_tick(ctx: &Ctx) -> Result<u64, Error> {
    let now = ctx.now();
    let pulls = cove_store::mirrors::due_pull(ctx.store().reader(), now, TICK_BATCH).await?;
    let pushes = cove_store::mirrors::due_push(ctx.store().reader(), now, TICK_BATCH).await?;
    let mut queued = 0;
    for repo in pulls {
        if pull::queue(ctx, repo, false).await? {
            queued += 1;
        }
    }
    for id in pushes {
        if push::queue(ctx, id, push::Reason::Interval).await? {
            queued += 1;
        }
    }
    Ok(queued)
}
