use std::error::Error as StdError;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An error reported by the underlying database driver or pool.
    #[error("database error: {0}")]
    Driver(#[source] Box<dyn StdError + Send + Sync>),

    /// The SQL references a `:name` that was never bound.
    #[error("no value bound for parameter :{0}")]
    MissingParameter(String),

    /// A collection parameter was empty, which would produce invalid SQL (`in ()`).
    #[error("collection parameter :{0} is empty")]
    EmptyCollection(String),

    /// A column was requested that does not exist in the row.
    #[error("no such column: {0}")]
    NoSuchColumn(String),

    /// A value could not be converted to the requested Rust type.
    #[error("cannot convert {from} to {to}")]
    Conversion { from: String, to: &'static str },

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

    /// The pool builder was given settings that cannot work.
    #[error("invalid pool configuration: {0}")]
    InvalidPoolConfig(&'static str),

    /// `fetch_one` found no rows.
    #[error("expected exactly one row, found none")]
    NoRows,

    /// `fetch_one` / `fetch_optional` found more than one row.
    #[error("expected at most one row, found several")]
    TooManyRows,
}

impl Error {
    pub fn driver(error: impl StdError + Send + Sync + 'static) -> Self {
        Error::Driver(Box::new(error))
    }

    pub(crate) fn conversion(from: &crate::Value, to: &'static str) -> Self {
        Error::Conversion {
            from: format!("{from:?}"),
            to,
        }
    }
}
