//! The tools of the `mirrors` toolset (E18): `import_repository`, the pull mirror tools and the push mirror
//! tools, over `cove_core::repos` and `cove_core::mirrors`. The rules (addresses that are refused, sealed
//! credentials, the intervals) are in the services; the tools translate.
//!
//! No result shows a password or a private key. `last_error` is text of the remote's answer and is marked as
//! untrusted content.

use std::sync::Arc;

use cove_core::mirrors::{self, MirrorState, NewPushMirror, RemoteCredentials, UpdatePullMirror};
use cove_core::repos::{self, ImportRepository};
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::{RepositoryView, VisibilityArg};
use crate::tools::shared::RepositoryArg;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `import_repository`.
pub const IMPORT_REPOSITORY: ToolSpec = ToolSpec {
    name: "import_repository",
    title: "Import a repository by URL",
    description: "Create a repository from the branches and tags of a remote repository over http or https. Give credentials for a private source; they are stored, sealed, only when mirror is true. Non-public hosts are refused unless the administrator allows them. With mirror true the repository becomes a read-only pull mirror that follows the remote on an interval. Reports progress; cancelling stops the transfer and leaves nothing behind. Returns the new repository.",
    toolset: "mirrors",
    effect: Effect::Write { idempotent: false },
    open_world: true,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_pull_mirror`.
pub const GET_PULL_MIRROR: ToolSpec = ToolSpec {
    name: "get_pull_mirror",
    title: "Show a pull mirror",
    description: "Show how a pull mirror is set up and doing: the remote (without credentials), the interval, the state (ok, failing, paused), the last success and the last error. Needs read access to the repository's settings.",
    toolset: "mirrors",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_pull_mirror`.
pub const UPDATE_PULL_MIRROR: ToolSpec = ToolSpec {
    name: "update_pull_mirror",
    title: "Change a pull mirror",
    description: "Change the remote, the credentials, the interval or the schedule of a pull mirror; omitted fields stay. Empty credentials remove the stored ones. Needs write access to the repository's settings.",
    toolset: "mirrors",
    effect: Effect::Write { idempotent: true },
    open_world: true,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `sync_pull_mirror`.
pub const SYNC_PULL_MIRROR: ToolSpec = ToolSpec {
    name: "sync_pull_mirror",
    title: "Synchronise a pull mirror now",
    description: "Queue a synchronisation of a pull mirror now, also when its schedule is off. It runs in the background; get_pull_mirror shows the result. Branches and tags become equal to the remote's, forced updates included, and references the remote dropped are deleted.",
    toolset: "mirrors",
    effect: Effect::Write { idempotent: true },
    open_world: true,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `detach_pull_mirror`.
pub const DETACH_PULL_MIRROR: ToolSpec = ToolSpec {
    name: "detach_pull_mirror",
    title: "End mirroring",
    description: "End a pull mirror: the repository keeps everything it has and can be pushed to like any other. The stored credentials are deleted.",
    toolset: "mirrors",
    effect: Effect::Destructive { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `add_push_mirror`.
pub const ADD_PUSH_MIRROR: ToolSpec = ToolSpec {
    name: "add_push_mirror",
    title: "Add a push mirror",
    description: "Copy a repository to another server: all branches and tags are pushed (forced, extra references there deleted) after every change, on an interval and on request. Use an http(s) URL with credentials, or an ssh URL (ssh://git@host/path.git or git@host:path.git): for ssh a key pair is made and the result shows the public key to add to the remote as a deploy key with write access. At most 10 per repository.",
    toolset: "mirrors",
    effect: Effect::Write { idempotent: false },
    open_world: true,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_push_mirrors`.
pub const LIST_PUSH_MIRRORS: ToolSpec = ToolSpec {
    name: "list_push_mirrors",
    title: "List the push mirrors of a repository",
    description: "List the push mirrors of a repository (at most 10) with their state, last success and last error. Needs read access to the repository's settings.",
    toolset: "mirrors",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_push_mirror`.
pub const DELETE_PUSH_MIRROR: ToolSpec = ToolSpec {
    name: "delete_push_mirror",
    title: "Delete a push mirror",
    description: "Delete a push mirror and its stored credentials and key. What was pushed stays at the remote.",
    toolset: "mirrors",
    effect: Effect::Destructive { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `sync_push_mirror`.
pub const SYNC_PUSH_MIRROR: ToolSpec = ToolSpec {
    name: "sync_push_mirror",
    title: "Push a mirror now",
    description: "Queue a push to a push mirror now. It runs in the background; list_push_mirrors shows the result.",
    toolset: "mirrors",
    effect: Effect::Write { idempotent: true },
    open_world: true,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(IMPORT_REPOSITORY, import_repository)
        .add(GET_PULL_MIRROR, get_pull_mirror)
        .add(UPDATE_PULL_MIRROR, update_pull_mirror)
        .add(SYNC_PULL_MIRROR, sync_pull_mirror)
        .add(DETACH_PULL_MIRROR, detach_pull_mirror)
        .add(ADD_PUSH_MIRROR, add_push_mirror)
        .add(LIST_PUSH_MIRRORS, list_push_mirrors)
        .add(DELETE_PUSH_MIRROR, delete_push_mirror)
        .add(SYNC_PUSH_MIRROR, sync_push_mirror);
}

/// User name and password or token for a remote.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialsArg {
    /// The user name at the remote.
    pub username: String,
    /// The password or access token. Never shown again.
    pub password: String,
}

impl From<CredentialsArg> for RemoteCredentials {
    fn from(c: CredentialsArg) -> Self {
        RemoteCredentials {
            username: c.username,
            password: c.password,
        }
    }
}

/// Input of `import_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportRepositoryInput {
    /// The address of the remote repository: `http://` or `https://`.
    pub url: String,
    /// The name of the new repository.
    pub name: String,
    /// The owner: a user or organization, by name or id; default yourself.
    #[serde(default)]
    pub owner: Option<UserArg>,
    /// Credentials for a private source.
    #[serde(default)]
    pub credentials: Option<CredentialsArg>,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// `public`, `internal` or `private` (default private).
    #[serde(default)]
    pub visibility: Option<VisibilityArg>,
    /// Keep it up to date with the remote (a pull mirror); default false.
    #[serde(default)]
    pub mirror: Option<bool>,
    /// For a mirror: seconds between synchronisations; the instance default when omitted.
    #[serde(default)]
    pub mirror_interval_seconds: Option<u64>,
}

/// Input of the tools that take a repository only.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MirrorRepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `update_pull_mirror`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePullMirrorInput {
    /// The mirror repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// A new remote address (`http` or `https`).
    #[serde(default)]
    pub url: Option<String>,
    /// New credentials; an empty user name and password remove the stored ones.
    #[serde(default)]
    pub credentials: Option<CredentialsArg>,
    /// Seconds between synchronisations.
    #[serde(default)]
    pub interval_seconds: Option<u64>,
    /// Switch the schedule on or off.
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Input of `add_push_mirror`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddPushMirrorInput {
    /// The repository to copy: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The remote: `https://host/path.git`, `ssh://git@host/path.git` or `git@host:path.git`.
    pub url: String,
    /// User name and password or token for an http(s) remote.
    #[serde(default)]
    pub credentials: Option<CredentialsArg>,
    /// Push after every change; default true.
    #[serde(default)]
    pub sync_on_push: Option<bool>,
    /// Seconds between pushes; omitted or 0: only after changes and on request.
    #[serde(default)]
    pub interval_seconds: Option<u64>,
}

/// Input of the tools that take one push mirror.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PushMirrorInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The id of the push mirror, from `add_push_mirror` or `list_push_mirrors`.
    pub mirror: i64,
}

/// How a mirror is doing.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MirrorStateView {
    Ok,
    Failing,
    Paused,
}

impl From<MirrorState> for MirrorStateView {
    fn from(s: MirrorState) -> Self {
        match s {
            MirrorState::Ok => Self::Ok,
            MirrorState::Failing => Self::Failing,
            MirrorState::Paused => Self::Paused,
        }
    }
}

/// A pull mirror.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullMirrorView {
    /// The mirror repository's id.
    pub repository: i64,
    /// The remote, without credentials.
    pub remote_url: String,
    /// The user name; absent when none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    /// A password or token is stored (it is never shown).
    pub has_password: bool,
    /// Seconds between synchronisations.
    pub interval_seconds: u64,
    /// Synchronised on schedule.
    pub enabled: bool,
    /// `ok`, `failing` or `paused`.
    pub state: MirrorStateView,
    /// When the next scheduled synchronisation is due (RFC 3339, UTC).
    pub next_sync_at: String,
    /// When a synchronisation last succeeded; absent before the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    /// What went wrong last time (the remote's words): absent when it worked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<Untrusted>,
    /// Synchronisations that failed in a row.
    pub failures: u64,
}

impl ToolOutput for PullMirrorView {}

impl From<mirrors::PullMirror> for PullMirrorView {
    fn from(m: mirrors::PullMirror) -> Self {
        Self {
            repository: m.repository.get(),
            remote_url: m.remote_url,
            username: m.username,
            has_password: m.has_password,
            interval_seconds: m.interval_seconds,
            enabled: m.enabled,
            state: m.state.into(),
            next_sync_at: m.next_sync_at.to_string(),
            last_synced_at: m.last_synced_at.map(|t| t.to_string()),
            last_error: Untrusted::non_empty(&m.last_error),
            failures: m.failures,
        }
    }
}

/// A push mirror.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PushMirrorView {
    /// The id of the push mirror.
    pub id: i64,
    /// The remote, without credentials.
    pub remote_url: String,
    /// The user name; absent when none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    /// A password or token is stored (it is never shown).
    pub has_password: bool,
    /// For an ssh remote: the public key to add to the remote as a deploy key with write access.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub public_key: String,
    /// For an ssh remote: the fingerprint of the host key seen at the first connection; absent before.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host_key: String,
    /// Pushed after every change.
    pub sync_on_push: bool,
    /// Seconds between pushes; 0: only after changes and on request.
    pub interval_seconds: u64,
    /// `ok` or `failing`.
    pub state: MirrorStateView,
    /// When a push last succeeded; absent before the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    /// What went wrong last time (the remote's words): absent when it worked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<Untrusted>,
    /// Pushes that failed in a row.
    pub failures: u64,
}

impl ToolOutput for PushMirrorView {}

impl From<mirrors::PushMirror> for PushMirrorView {
    fn from(m: mirrors::PushMirror) -> Self {
        Self {
            id: m.id,
            remote_url: m.remote_url,
            username: m.username,
            has_password: m.has_password,
            public_key: m.public_key,
            host_key: m.host_key,
            sync_on_push: m.sync_on_push,
            interval_seconds: m.interval_seconds,
            state: m.state.into(),
            last_synced_at: m.last_synced_at.map(|t| t.to_string()),
            last_error: Untrusted::non_empty(&m.last_error),
            failures: m.failures,
        }
    }
}

/// The result of the tools that queue a job or end something.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MirrorAck {
    /// What happened.
    pub message: String,
    /// For a synchronisation: it was queued (false: one is queued or running already).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<bool>,
}

impl ToolOutput for MirrorAck {}

async fn import_repository(
    call: ToolCall,
    input: ImportRepositoryInput,
) -> Result<RepositoryView, ToolError> {
    let progress_call = call.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<repos::TransferProgress>();
    let sink: repos::ImportProgress = Arc::new(move |p: &repos::TransferProgress| {
        let _ = tx.send(p.clone());
    });
    let forward = tokio::spawn(async move {
        let mut step = 0.0_f64;
        while let Some(p) = rx.recv().await {
            step += 1.0;
            let message = match p.total {
                Some(total) => format!("{}: {}/{}", p.task, p.done, total),
                None => format!("{}: {}", p.task, p.done),
            };
            progress_call.progress(step, None, message).await;
        }
    });
    let wanted = ImportRepository {
        owner: input.owner.map(UserRef::from),
        name: input.name,
        url: input.url,
        credentials: input.credentials.map(Into::into),
        description: input.description,
        visibility: input.visibility.map(Into::into).unwrap_or_default(),
        mirror: input.mirror.unwrap_or(false),
        mirror_interval_seconds: input.mirror_interval_seconds,
    };
    // Dropping this future (a cancelled request) cancels the transfer.
    let result = repos::import_repository_with_progress(call.ctx(), call.actor(), wanted, Some(sink)).await;
    forward.abort();
    Ok(result?.into())
}

async fn get_pull_mirror(call: ToolCall, input: MirrorRepositoryInput) -> Result<PullMirrorView, ToolError> {
    Ok(
        mirrors::get_pull_mirror(call.ctx(), call.actor(), input.repository.into())
            .await?
            .into(),
    )
}

async fn update_pull_mirror(
    call: ToolCall,
    input: UpdatePullMirrorInput,
) -> Result<PullMirrorView, ToolError> {
    Ok(mirrors::update_pull_mirror(
        call.ctx(),
        call.actor(),
        UpdatePullMirror {
            repo: input.repository.into(),
            url: input.url,
            credentials: input.credentials.map(Into::into),
            interval_seconds: input.interval_seconds,
            enabled: input.enabled,
        },
    )
    .await?
    .into())
}

async fn sync_pull_mirror(call: ToolCall, input: MirrorRepositoryInput) -> Result<MirrorAck, ToolError> {
    let done = mirrors::sync_pull_mirror(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(MirrorAck {
        message: if done.queued {
            "A synchronisation is queued."
        } else {
            "A synchronisation is queued or running already."
        }
        .to_owned(),
        queued: Some(done.queued),
    })
}

async fn detach_pull_mirror(call: ToolCall, input: MirrorRepositoryInput) -> Result<MirrorAck, ToolError> {
    mirrors::detach_pull_mirror(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(MirrorAck {
        message: "The repository is no mirror any more; it keeps its content and takes pushes.".to_owned(),
        queued: None,
    })
}

async fn add_push_mirror(call: ToolCall, input: AddPushMirrorInput) -> Result<PushMirrorView, ToolError> {
    Ok(mirrors::add_push_mirror(
        call.ctx(),
        call.actor(),
        NewPushMirror {
            repo: input.repository.into(),
            url: input.url,
            credentials: input.credentials.map(Into::into),
            sync_on_push: input.sync_on_push,
            interval_seconds: input.interval_seconds,
        },
    )
    .await?
    .into())
}

async fn list_push_mirrors(
    call: ToolCall,
    input: MirrorRepositoryInput,
) -> Result<Listing<PushMirrorView>, ToolError> {
    let items = mirrors::list_push_mirrors(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(Listing {
        items: items.into_iter().map(PushMirrorView::from).collect(),
        next_cursor: None,
        truncated: None,
    })
}

async fn delete_push_mirror(call: ToolCall, input: PushMirrorInput) -> Result<MirrorAck, ToolError> {
    mirrors::delete_push_mirror(call.ctx(), call.actor(), input.repository.into(), input.mirror).await?;
    Ok(MirrorAck {
        message: "The push mirror is deleted; what was pushed stays at the remote.".to_owned(),
        queued: None,
    })
}

async fn sync_push_mirror(call: ToolCall, input: PushMirrorInput) -> Result<MirrorAck, ToolError> {
    let done =
        mirrors::sync_push_mirror(call.ctx(), call.actor(), input.repository.into(), input.mirror).await?;
    Ok(MirrorAck {
        message: if done.queued {
            "A push is queued."
        } else {
            "A push is queued or running already."
        }
        .to_owned(),
        queued: Some(done.queued),
    })
}
