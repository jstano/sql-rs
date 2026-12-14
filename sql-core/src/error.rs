use std::error::Error as StdError;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An error reported by the underlying database driver or pool.
    #[error("database error: {0}")]
    Driver(#[source] Box<dyn StdError + Send + Sync>),

    /// The database server rejected a statement. Carries the SQLSTATE or error number,
    /// the constraint name and a backend-agnostic [`DatabaseErrorKind`]. Failures that
    /// did not come from the server (I/O, protocol, pool) stay [`Error::Driver`].
    #[error("database error: {0}")]
    Database(#[source] Box<DatabaseError>),

    /// The SQL references a `:name` that was never bound.
    #[error("no value bound for parameter :{0}")]
    MissingParameter(String),

    /// A collection parameter was empty, which would produce invalid SQL (`in ()`).
    #[error("collection parameter :{0} is empty")]
    EmptyCollection(String),

    /// The statement would bind more parameters than the database allows, so it was not
    /// sent. `count` is the number of placeholders after lists were expanded.
    #[error(
        "statement needs {count} parameters, but the database allows at most {limit}; \
         bind a large collection as an array (PostgreSQL: `= any(:ids)` with `Array`), \
         or load it into a temp table or table-valued parameter and join against it"
    )]
    TooManyParameters { count: usize, limit: usize },

    /// A column was requested that does not exist in the row.
    #[error("no such column: {0}")]
    NoSuchColumn(String),

    /// A value could not be converted to the requested Rust type.
    ///
    /// `from` is the kind of the value (for example `Text` or `Bytes(12 bytes)`), never
    /// its contents. `column` is the column name (or `#index` when read by position)
    /// when the value came from a [`Row`](crate::Row).
    #[error("cannot convert {} to {to}", conversion_source(.column, .from))]
    Conversion {
        column: Option<String>,
        from: String,
        to: &'static str,
    },

    /// A database column type this library cannot read yet.
    #[error("unsupported column type: {0}")]
    UnsupportedType(String),

    /// No pooled connection became available in time. `last_error` carries the most
    /// recent failure to open or check a connection, if that is what held things up.
    #[error(
        "timed out waiting for a pooled connection{}",
        .last_error.as_ref().map(|e| format!(" (last connection error: {e})")).unwrap_or_default()
    )]
    PoolTimeout { last_error: Option<String> },

    /// The pool has been closed.
    #[error("pool is closed")]
    PoolClosed,

    /// A pool hook ([`before_acquire`](crate::PoolBuilder::before_acquire)) turned the
    /// connection down. Seen in [`Error::PoolTimeout`]'s `last_error` when every
    /// connection is turned down until the wait times out.
    #[error("connection rejected by the {0} hook")]
    ConnectionRejected(&'static str),

    /// The pool builder was given settings that cannot work.
    #[error("invalid pool configuration: {0}")]
    InvalidPoolConfig(&'static str),

    /// A connection URL could not be used: unknown scheme, a database whose feature is
    /// not enabled, or a malformed URL. The message never contains the password.
    #[error("invalid connection URL: {0}")]
    InvalidUrl(String),

    /// A [`bulk_insert`](crate::Executor::bulk_insert) cannot be built from what it was given.
    #[error("invalid bulk insert: {0}")]
    InvalidBulkInsert(&'static str),

    /// `fetch_one` found no rows.
    #[error("expected exactly one row, found none")]
    NoRows,

    /// `fetch_one` / `fetch_optional` found more than one row.
    #[error("expected at most one row, found several")]
    TooManyRows,

    /// A migration source is malformed, the history table disagrees with it, or a
    /// migration failed. See [`Migrator`](crate::Migrator).
    #[error("migration error: {0}")]
    Migration(String),
}

impl Error {
    pub fn driver(error: impl StdError + Send + Sync + 'static) -> Self {
        Error::Driver(Box::new(error))
    }

    /// The server-side error, if this is one.
    pub fn as_database_error(&self) -> Option<&DatabaseError> {
        match self {
            Error::Database(e) => Some(e),
            _ => None,
        }
    }

    /// The SQLSTATE (PostgreSQL) or error number as text (SQL Server), if known.
    pub fn code(&self) -> Option<&str> {
        self.as_database_error().and_then(DatabaseError::code)
    }

    /// The violated constraint (or index) name, if the database reported one.
    pub fn constraint(&self) -> Option<&str> {
        self.as_database_error().and_then(DatabaseError::constraint)
    }

    fn has_kind(&self, kind: DatabaseErrorKind) -> bool {
        self.as_database_error().is_some_and(|e| e.kind() == kind)
    }

    /// A unique or primary key constraint was violated.
    pub fn is_unique_violation(&self) -> bool {
        self.has_kind(DatabaseErrorKind::UniqueViolation)
    }

    /// A foreign key constraint was violated.
    pub fn is_foreign_key_violation(&self) -> bool {
        self.has_kind(DatabaseErrorKind::ForeignKeyViolation)
    }

    /// The transaction could not be serialized (PostgreSQL 40001, SQL Server snapshot
    /// conflict 3960, SQLite `SQLITE_BUSY` / `SQLITE_LOCKED`). Retrying the whole
    /// transaction is the usual remedy.
    pub fn is_serialization_failure(&self) -> bool {
        self.has_kind(DatabaseErrorKind::SerializationFailure)
    }

    /// The server chose this transaction as a deadlock victim. Retry the transaction.
    pub fn is_deadlock(&self) -> bool {
        self.has_kind(DatabaseErrorKind::Deadlock)
    }

    /// A conversion error for a value of the kind of `from`. For the derives.
    #[doc(hidden)]
    pub fn conversion(from: &crate::Value, to: &'static str) -> Self {
        Error::Conversion {
            column: None,
            from: from.kind(),
            to,
        }
    }

    /// Renames the target type of a conversion error (a newtype reports itself, not its
    /// inner type); other errors pass through. For the derives.
    #[doc(hidden)]
    pub fn with_target(self, to: &'static str) -> Self {
        match self {
            Error::Conversion { column, from, .. } => Error::Conversion { column, from, to },
            other => other,
        }
    }

    /// Names the column in a conversion error that does not have one yet.
    pub(crate) fn in_column(self, name: impl FnOnce() -> String) -> Self {
        match self {
            Error::Conversion {
                column: None,
                from,
                to,
            } => Error::Conversion {
                column: Some(name()),
                from,
                to,
            },
            other => other,
        }
    }
}

/// Backend-agnostic classification of a server error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DatabaseErrorKind {
    UniqueViolation,
    ForeignKeyViolation,
    NotNullViolation,
    CheckViolation,
    SerializationFailure,
    Deadlock,
    Other,
}

/// An error reported by the database server.
///
/// `code` is the SQLSTATE on PostgreSQL, the error number as text on SQL Server and
/// the extended result code as text on SQLite; `number` is the numeric form where the
/// database has one (SQL Server, SQLite). The driver error is the [`source`](StdError::source).
#[derive(Debug)]
pub struct DatabaseError {
    message: String,
    kind: DatabaseErrorKind,
    code: Option<String>,
    number: Option<i32>,
    constraint: Option<String>,
    table: Option<String>,
    column: Option<String>,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl DatabaseError {
    pub fn new(kind: DatabaseErrorKind, message: impl Into<String>) -> Self {
        DatabaseError {
            message: message.into(),
            kind,
            code: None,
            number: None,
            constraint: None,
            table: None,
            column: None,
            source: None,
        }
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub fn with_number(mut self, number: i32) -> Self {
        self.number = Some(number);
        self
    }

    pub fn with_constraint(mut self, constraint: Option<String>) -> Self {
        self.constraint = constraint;
        self
    }

    pub fn with_table(mut self, table: Option<String>) -> Self {
        self.table = table;
        self
    }

    pub fn with_column(mut self, column: Option<String>) -> Self {
        self.column = column;
        self
    }

    /// Keeps the original driver error, reachable through [`Error::source`](StdError::source).
    pub fn with_source(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn kind(&self) -> DatabaseErrorKind {
        self.kind
    }

    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    pub fn number(&self) -> Option<i32> {
        self.number
    }

    pub fn constraint(&self) -> Option<&str> {
        self.constraint.as_deref()
    }

    pub fn table(&self) -> Option<&str> {
        self.table.as_deref()
    }

    pub fn column(&self) -> Option<&str> {
        self.column.as_deref()
    }
}

impl std::fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for DatabaseError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

fn conversion_source(column: &Option<String>, from: &str) -> String {
    match column {
        Some(column) if column.starts_with('#') => format!("column {column} ({from})"),
        Some(column) => format!("column \"{column}\" ({from})"),
        None => from.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use crate::{Error, Value};

    #[test]
    fn conversion_reports_kind_not_contents() {
        let err = Error::conversion(&Value::Bytes(vec![7; 1000]), "i64");
        assert_eq!(err.to_string(), "cannot convert Bytes(1000 bytes) to i64");
        let err = Error::conversion(&Value::Text("secret".into()), "i64");
        assert_eq!(err.to_string(), "cannot convert Text to i64");
    }

    #[test]
    fn conversion_names_the_column() {
        let err = Error::conversion(&Value::Text("secret".into()), "i64")
            .in_column(|| "amount".to_string());
        assert_eq!(
            err.to_string(),
            "cannot convert column \"amount\" (Text) to i64"
        );
    }
}
