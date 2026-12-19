//! Actions (epic E22): the forge side of Gitea-style CI. Runners are external programs (Gitea's
//! `act_runner`) that connect to the forge; the forge itself never runs a job or starts a process.
//! Developer documentation: `docs/dev/actions.md`.
//!
//! | Part | What |
//! |---|---|
//! | [`runners`] (E22.1) | registration tokens, runner registration, runner management for the instance, an owner or a repository, labels |
//! | [`workflow`] (E22.2) | reading workflow files, trigger filters, expressions, matrix expansion and planning into jobs |
//! | [`runs`] (E22.3) | runs, jobs, the state machine, concurrency groups, approval, cancel, rerun, the reaper |
//! | [`tasks`] (E22.1, E22.3) | what a runner fetches and reports: assignment of jobs to runners, task state |
//! | [`proto`] (E22.1) | the runner protocol: protobuf messages over the Connect protocol, as `act_runner` speaks it |
//!
//! # Runner protocol (provenance)
//!
//! The messages and the five calls (`Register`, `Declare`, `FetchTask`, `UpdateTask`, `UpdateLog` of
//! `runner.v1.RunnerService`) follow `actions-proto-def` of the Gitea project (MIT,
//! <https://gitea.com/gitea/actions-proto-def>, `proto/runner/v1/messages.proto` and `services.proto`):
//! the field numbers are the contract with the runner. The codec is written here. See
//! `THIRD-PARTY-NOTICES.md`.

pub mod admin;
pub mod artifacts;
pub mod cache;
pub mod checks;
pub mod cleanup;
pub mod contexts;
pub mod discover;
pub mod events;
pub mod logs;
pub mod proto;
pub mod results;
pub mod results_v3;
pub mod runners;
pub mod runs;
pub mod secrets;
pub mod settings;
pub mod workflow;

use cove_store::actions::Scope as StoreScope;
use cove_store::ids::{RepoId, UserId};
use sha2::{Digest, Sha256};

use crate::error::Error;

/// What a runner or a registration token is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RunnerScope {
    /// Every repository of the instance.
    Instance,
    /// Every repository of one owner (a user or an organization).
    Owner {
        /// The owner.
        owner: UserId,
    },
    /// One repository.
    Repository {
        /// The repository.
        repository: RepoId,
    },
}

impl RunnerScope {
    pub(crate) fn to_store(self) -> StoreScope {
        match self {
            Self::Instance => StoreScope::Instance,
            Self::Owner { owner } => StoreScope::Owner(owner),
            Self::Repository { repository } => StoreScope::Repository(repository),
        }
    }

    pub(crate) fn from_store(scope: StoreScope) -> Self {
        match scope {
            StoreScope::Instance => Self::Instance,
            StoreScope::Owner(owner) => Self::Owner { owner },
            StoreScope::Repository(repository) => Self::Repository { repository },
        }
    }
}

/// A new secret: 40 random hexadecimal characters (160 bits).
pub(crate) fn new_secret() -> Result<String, Error> {
    use std::fmt::Write;
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no randomness for an Actions secret");
        Error::Internal
    })?;
    let mut text = String::with_capacity(40);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

/// The lowercase hexadecimal SHA-256 of a secret.
pub(crate) fn hash_secret(value: &str) -> String {
    use std::fmt::Write;
    let digest = Sha256::digest(value.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The name of a runner label: `ubuntu-latest:docker://node:20` is `ubuntu-latest`.
pub fn label_name(label: &str) -> &str {
    label.split_once(':').map_or(label, |(name, _)| name)
}

pub mod tasks;

/// A new random identifier in the shape of a version 4 UUID.
pub(crate) fn new_uuid() -> Result<String, Error> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|_| Error::Internal)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

/// The runners among `ids` that are running a task now.
pub(crate) async fn runs_busy(
    ctx: &crate::ctx::Ctx,
    ids: impl IntoIterator<Item = cove_store::ids::RunnerId>,
) -> Result<std::collections::HashSet<cove_store::ids::RunnerId>, Error> {
    let ids: Vec<_> = ids.into_iter().collect();
    Ok(
        cove_store::actions::runs::busy_runners(ctx.store().reader(), &ids)
            .await?
            .into_iter()
            .collect(),
    )
}
