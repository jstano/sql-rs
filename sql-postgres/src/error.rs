//! Maps tokio-postgres errors onto [`sql_core::Error`].

use sql_core::{DatabaseError, DatabaseErrorKind, Error};
use tokio_postgres::error::SqlState;

/// Server errors (those with a `DbError`) become [`Error::Database`] with the SQLSTATE
/// and constraint name; everything else (I/O, protocol, configuration) stays
/// [`Error::Driver`].
pub(crate) fn db_error(e: tokio_postgres::Error) -> Error {
    let Some(db) = e.as_db_error() else {
        return Error::driver(e);
    };
    let kind = classify(db.code());
    let error = DatabaseError::new(kind, db.message())
        .with_code(db.code().code())
        .with_constraint(db.constraint().map(str::to_owned))
        .with_table(db.table().map(str::to_owned))
        .with_column(db.column().map(str::to_owned))
        .with_source(e);
    Error::Database(Box::new(error))
}

fn classify(code: &SqlState) -> DatabaseErrorKind {
    match code.code() {
        "23505" => DatabaseErrorKind::UniqueViolation,
        "23503" => DatabaseErrorKind::ForeignKeyViolation,
        "23502" => DatabaseErrorKind::NotNullViolation,
        "23514" => DatabaseErrorKind::CheckViolation,
        "40001" => DatabaseErrorKind::SerializationFailure,
        "40P01" => DatabaseErrorKind::Deadlock,
        _ => DatabaseErrorKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_sqlstates() {
        assert_eq!(
            classify(&SqlState::UNIQUE_VIOLATION),
            DatabaseErrorKind::UniqueViolation
        );
        assert_eq!(
            classify(&SqlState::FOREIGN_KEY_VIOLATION),
            DatabaseErrorKind::ForeignKeyViolation
        );
        assert_eq!(
            classify(&SqlState::NOT_NULL_VIOLATION),
            DatabaseErrorKind::NotNullViolation
        );
        assert_eq!(
            classify(&SqlState::CHECK_VIOLATION),
            DatabaseErrorKind::CheckViolation
        );
        assert_eq!(
            classify(&SqlState::T_R_SERIALIZATION_FAILURE),
            DatabaseErrorKind::SerializationFailure
        );
        assert_eq!(
            classify(&SqlState::T_R_DEADLOCK_DETECTED),
            DatabaseErrorKind::Deadlock
        );
        assert_eq!(classify(&SqlState::SYNTAX_ERROR), DatabaseErrorKind::Other);
    }
}
