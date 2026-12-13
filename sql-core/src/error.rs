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
            column: None,
            from: from.kind(),
            to,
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
