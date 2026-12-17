//! The tables of Actions: runners and their registration tokens (migration `0140`), runs and jobs (`0141`),
//! tasks, steps and outputs (`0142`), logs (`0143`) and job tokens (`0144`).
//!
//! The rules (who may register, which runner gets which job, how states follow each other) are in
//! `cove_core::actions`; these modules store and find rows.

pub mod admin;
pub mod artifacts;
pub mod caches;
pub mod config;
pub mod logs;
pub mod runners;
pub mod runs;
pub mod schedules;

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;

/// What a runner or a registration token is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Every repository of the instance.
    Instance,
    /// Every repository of one owner (a user or an organization).
    Owner(UserId),
    /// One repository.
    Repository(RepoId),
}

impl Scope {
    /// The column values `(scope, owner_id, repository_id)`.
    pub(crate) fn columns(self) -> (&'static str, Option<UserId>, Option<RepoId>) {
        match self {
            Scope::Instance => ("instance", None, None),
            Scope::Owner(owner) => ("owner", Some(owner), None),
            Scope::Repository(repo) => ("repository", None, Some(repo)),
        }
    }

    /// The scope stored in the three columns.
    pub fn from_columns(scope: &str, owner: Option<UserId>, repository: Option<RepoId>) -> Option<Scope> {
        match (scope, owner, repository) {
            ("instance", None, None) => Some(Scope::Instance),
            ("owner", Some(owner), None) => Some(Scope::Owner(owner)),
            ("repository", _, Some(repo)) => Some(Scope::Repository(repo)),
            _ => None,
        }
    }
}

/// The current `tasks_version`: it changes whenever a job may have become available to a runner.
pub async fn tasks_version<'e>(executor: impl Executor<'e, Database = Sqlite>) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT version FROM action_versions WHERE name = 'tasks'")
            .fetch_one(executor)
            .await?,
    )
}

/// Counts up the `tasks_version`.
pub async fn bump_tasks_version(tx: &mut WriteTx) -> Result<(), StoreError> {
    sqlx::query("UPDATE action_versions SET version = version + 1 WHERE name = 'tasks'")
        .execute(tx)
        .await?;
    Ok(())
}
