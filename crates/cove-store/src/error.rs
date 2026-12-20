//! The typed errors of the store.

use std::path::PathBuf;

use sqlx::error::ErrorKind;

/// An error of the database layer.
///
/// Constraint violations and missing rows have their own variants so services can turn them into their
/// codes (`Conflict`, `NotFound`, `Invalid`) without looking at SQLite's messages.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The database file could not be opened or configured.
    #[error("cannot open the database {}", path.display())]
    Open {
        /// The database file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: sqlx::Error,
    },

    /// PostgreSQL could not be opened or configured (feature `pg-store`).
    #[error("cannot open the PostgreSQL database")]
    OpenPostgres {
        /// What went wrong.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// The copy of the database before a migration could not be written. No migration was applied.
    #[error("cannot copy the database to {} before migrating", path.display())]
    Backup {
        /// The intended backup file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// Applying the embedded migrations failed.
    #[error("database migration failed")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    /// The database was migrated by a newer binary: it contains migrations this binary does not know.
    #[error(
        "the database has schema version {applied}, newer than this binary knows ({known}); \
         start a newer ferabido-cove"
    )]
    NewerSchema {
        /// The newest migration applied to the database.
        applied: i64,
        /// The newest migration embedded in this binary.
        known: i64,
    },

    /// A query that must return a row returned none.
    #[error("row not found")]
    NotFound,

    /// A unique or primary key constraint was violated.
    #[error("unique constraint violated: {message}")]
    Conflict {
        /// The database's description, for logs (names the table and columns).
        message: String,
    },

    /// A foreign key constraint was violated: a referenced row does not exist, or a row is still
    /// referenced.
    #[error("foreign key constraint violated: {message}")]
    ForeignKey {
        /// The database's description, for logs.
        message: String,
    },

    /// A `NOT NULL` or `CHECK` constraint was violated.
    #[error("constraint violated: {message}")]
    Constraint {
        /// The database's description, for logs (names the table and columns).
        message: String,
    },

    /// SQLite reported the database as busy or locked even after the busy timeout.
    #[error("the database is busy")]
    Busy(#[source] sqlx::Error),

    /// No connection became free within the acquire timeout.
    #[error("timed out waiting for a database connection")]
    PoolTimeout,

    /// The store was closed.
    #[error("the store is closed")]
    Closed,

    /// Any other database error.
    #[error(transparent)]
    Database(sqlx::Error),
}

impl StoreError {
    /// `true` for [`StoreError::NotFound`].
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
    }

    /// `true` for [`StoreError::Conflict`].
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict { .. })
    }
}

/// SQLite's primary result codes for a busy or locked database.
const SQLITE_BUSY: i32 = 5;
const SQLITE_LOCKED: i32 = 6;

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self {
        match error {
            sqlx::Error::RowNotFound => Self::NotFound,
            sqlx::Error::PoolTimedOut => Self::PoolTimeout,
            sqlx::Error::PoolClosed => Self::Closed,
            sqlx::Error::Database(db) => {
                let message = db.message().to_owned();
                match db.kind() {
                    ErrorKind::UniqueViolation => Self::Conflict { message },
                    ErrorKind::ForeignKeyViolation => Self::ForeignKey { message },
                    ErrorKind::NotNullViolation | ErrorKind::CheckViolation => Self::Constraint { message },
                    _ => {
                        // SQLite reports extended result codes; the low byte is the primary code.
                        // PostgreSQL: serialization failure and deadlock are the retryable "busy".
                        // A text with a NUL byte (22021) cannot be stored on PostgreSQL, so nothing with it
                        // exists: a lookup by such a name finds nothing, as on SQLite.
                        if db.code().as_deref() == Some("22021") {
                            return Self::NotFound;
                        }
                        if matches!(db.code().as_deref(), Some("40001" | "40P01")) {
                            return Self::Busy(sqlx::Error::Database(db));
                        }
                        let primary = db
                            .code()
                            .and_then(|code| code.parse::<i32>().ok())
                            .map(|code| code & 0xff);
                        let error = sqlx::Error::Database(db);
                        match primary {
                            Some(SQLITE_BUSY | SQLITE_LOCKED) => Self::Busy(error),
                            _ => Self::Database(error),
                        }
                    }
                }
            }
            other => Self::Database(other),
        }
    }
}
