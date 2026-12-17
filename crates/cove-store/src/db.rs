//! The database the services run on, named once.
//!
//! The query functions of this crate take `impl Executor<'_, Database = Db>`. `Db` is SQLite, the default;
//! with the cargo feature `pg-store` it is PostgreSQL (docs/dev/postgres.md). A build has exactly one.

/// The sqlx database type of this build.
#[cfg(not(feature = "pg-store"))]
pub type Db = sqlx::Sqlite;

/// The sqlx database type of this build.
#[cfg(feature = "pg-store")]
pub type Db = sqlx::Postgres;
