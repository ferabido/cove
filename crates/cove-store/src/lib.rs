//! Database access: SQLite through sqlx, embedded migrations, typed ids. The only crate with SQL (E01.8).
//!
//! - [`Store::open`] opens `ferabido-cove.db` in WAL mode with one writer connection and a pool of read-only
//!   connections, and applies the embedded forward-only migrations after copying the database.
//! - Reads: [`Store::reader`] for single queries, [`Store::read`] for a consistent snapshot over several.
//! - Writes: [`Store::write`] returns a [`WriteTx`] that commits explicitly and rolls back on drop.
//! - Every query through these executors is counted; tests assert budgets with [`count_queries`].
//! - [`Id`] and [`Timestamp`] are the typed column values; [`StoreError`] the typed errors.
//!
//! The rules for SQL, migrations and query counting are in `docs/dev/database.md`.

// The SQL of grants, first: its macros are used by the modules below.
#[macro_use]
mod grants;

pub mod account;
pub mod actions;
pub mod activity;
pub mod attachments;
pub mod audit;
pub mod auth_sources;
pub mod badges;
pub mod blocks;
pub mod code_index;
pub mod collaborators;
pub mod commit_counts;
mod count;
pub(crate) mod db;
pub mod discovery;
mod error;
pub mod feed;
mod flag;
pub mod follows;
pub mod forge_migrate;
pub mod forks;
pub mod gitea_db;
mod id;
pub mod idempotency;
pub mod ids;
pub mod insights;
pub mod issue_deps;
pub mod issue_flags;
pub mod issue_links;
pub mod issue_time;
pub mod issues;
pub mod jobs;
pub mod labels;
pub mod last_commits;
pub mod lfs;
pub mod mail;
pub mod meta;
mod migrate;
pub mod milestones;
pub mod mirrors;
pub mod notifications;
pub mod oauth;
pub mod oidc;
pub mod org_labels;
pub mod orgs;
pub mod packages;
#[cfg(feature = "postgres")]
pub mod pg;
pub mod profiles;
pub mod projects;
pub mod protection;
pub mod pull_auto_merge;
pub mod pull_marks;
pub mod pulls;
pub mod push_rules;
pub mod reactions;
pub mod registration;
pub mod releases;
pub mod repo_surface;
pub mod repos;
pub mod reviews;
pub mod security_log;
pub mod sessions;
pub mod signing;
pub mod ssh_keys;
pub mod stars;
pub mod statuses;
mod store;
pub mod system;
pub mod teams;
mod time;
pub mod tokens;
pub mod topics;
pub mod transfers;
pub mod twofa;
pub mod users;
pub mod watching;
pub mod webhooks;

/// `true` in a build whose services run on PostgreSQL (cargo feature `pg-store`); tests of SQLite-only
/// behaviour use it to stand aside.
pub const POSTGRES: bool = cfg!(feature = "pg-store");

pub use count::{QueryCounter, background, count_queries, propagate_query_scope};
pub use error::StoreError;
pub use flag::{Flag, OptFlag, flag};
pub use id::Id;
pub use migrate::MigrationReport;
pub use store::{ReadTx, Reader, Store, StoreOptions, WriteTx};
pub use time::{ParseTimestampError, Timestamp};

#[cfg(test)]
mod tests;
