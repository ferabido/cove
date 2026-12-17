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

/// The connection pool of this build.
#[cfg(not(feature = "pg-store"))]
pub type Pool = sqlx::SqlitePool;
/// The connection pool of this build.
#[cfg(feature = "pg-store")]
pub type Pool = sqlx::PgPool;

/// One connection of this build.
#[cfg(not(feature = "pg-store"))]
pub type Conn = sqlx::SqliteConnection;
/// One connection of this build.
#[cfg(feature = "pg-store")]
pub type Conn = sqlx::PgConnection;

/// Hands a query to the executor of this build. SQLite: unchanged. PostgreSQL: the SQL is translated
/// from the SQLite spelling the sources use (`pg::dialect::translate_query`, cached per statement text).
#[cfg(not(feature = "pg-store"))]
#[inline]
pub(crate) fn adapt<'q, E: sqlx::Execute<'q, Db>>(query: E) -> E {
    query
}

/// See the SQLite variant.
#[cfg(feature = "pg-store")]
#[inline]
pub(crate) fn adapt<'q, E: sqlx::Execute<'q, Db>>(query: E) -> Translated<E> {
    Translated(query)
}

/// A query whose SQL is translated for PostgreSQL when it is taken.
#[cfg(feature = "pg-store")]
pub(crate) struct Translated<E>(E);

#[cfg(feature = "pg-store")]
impl<'q, E: sqlx::Execute<'q, Db>> sqlx::Execute<'q, Db> for Translated<E> {
    fn sql(self) -> sqlx::SqlStr {
        let sql = self.0.sql();
        let out = crate::pg::dialect::translate_query_cached(sql);
        *LAST_SQL.lock().unwrap() = out.as_str().to_owned(); // TMPDEBUG
        out
    }

    fn statement(&self) -> Option<&<Db as sqlx::Database>::Statement> {
        self.0.statement()
    }

    fn take_arguments(
        &mut self,
    ) -> Result<Option<<Db as sqlx::Database>::Arguments>, sqlx::error::BoxDynError> {
        self.0.take_arguments()
    }

    fn persistent(&self) -> bool {
        self.0.persistent()
    }
}

#[cfg(feature = "pg-store")]
pub static LAST_SQL: std::sync::Mutex<String> = std::sync::Mutex::new(String::new()); // TMPDEBUG
