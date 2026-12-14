//! Maps rusqlite errors onto [`sql_core::Error`].

use rusqlite::ffi;
use sql_core::{DatabaseError, DatabaseErrorKind, Error};

/// Failures SQLite reports with a result code become [`Error::Database`]; everything
/// else (conversion, parameter count, ...) stays [`Error::Driver`].
///
/// `SQLITE_BUSY` and `SQLITE_LOCKED` are classified as serialization failures: another
/// connection holds a conflicting lock, and retrying the transaction is the remedy
/// (this includes the failed read-to-write lock upgrade of a deferred transaction).
/// SQLite has no deadlock error.
pub(crate) fn sqlite_error(e: rusqlite::Error) -> Error {
    let (failure, message) = match &e {
        rusqlite::Error::SqliteFailure(failure, message) => (failure, message.clone()),
        // Errors found while preparing a statement (syntax errors, unknown tables).
        rusqlite::Error::SqlInputError { error, msg, .. } => (error, Some(msg.clone())),
        _ => return Error::driver(e),
    };
    let code: i32 = failure.extended_code.into();
    let message = message.unwrap_or_else(|| failure.to_string());
    let details = parse(code, &message);
    let error = DatabaseError::new(details.kind, message)
        .with_code(code.to_string())
        .with_number(code)
        .with_constraint(details.constraint)
        .with_table(details.table)
        .with_column(details.column)
        .with_source(e);
    Error::Database(Box::new(error))
}

#[derive(Debug, PartialEq, Eq)]
struct Details {
    kind: DatabaseErrorKind,
    constraint: Option<String>,
    table: Option<String>,
    column: Option<String>,
}

fn parse(extended_code: i32, message: &str) -> Details {
    let kind = match extended_code {
        ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
            DatabaseErrorKind::UniqueViolation
        }
        ffi::SQLITE_CONSTRAINT_FOREIGNKEY => DatabaseErrorKind::ForeignKeyViolation,
        ffi::SQLITE_CONSTRAINT_NOTNULL => DatabaseErrorKind::NotNullViolation,
        ffi::SQLITE_CONSTRAINT_CHECK => DatabaseErrorKind::CheckViolation,
        // Compare the primary code (the low byte) so every extended BUSY / LOCKED
        // variant (`SQLITE_BUSY_SNAPSHOT`, ...) is included.
        code if matches!(code & 0xff, ffi::SQLITE_BUSY | ffi::SQLITE_LOCKED) => {
            DatabaseErrorKind::SerializationFailure
        }
        _ => DatabaseErrorKind::Other,
    };
    let mut details = Details {
        kind,
        constraint: None,
        table: None,
        column: None,
    };
    let after = |prefix: &str| message.strip_prefix(prefix).map(str::trim);
    match kind {
        DatabaseErrorKind::UniqueViolation | DatabaseErrorKind::NotNullViolation => {
            // "UNIQUE constraint failed: t.a, t.b", "NOT NULL constraint failed: t.a" or
            // (expression indexes) "UNIQUE constraint failed: index 'name'".
            let rest =
                after("UNIQUE constraint failed:").or_else(|| after("NOT NULL constraint failed:"));
            if let Some(rest) = rest {
                if let Some(index) = rest.strip_prefix("index ") {
                    details.constraint = Some(index.trim_matches('\'').to_owned());
                } else {
                    let mut targets = rest.split(',').map(str::trim);
                    let first = targets.next().unwrap_or_default();
                    if let Some((table, column)) = first.split_once('.') {
                        details.table = Some(table.to_owned());
                        if targets.next().is_none() {
                            details.column = Some(column.to_owned());
                        }
                    }
                }
            }
        }
        DatabaseErrorKind::CheckViolation => {
            // "CHECK constraint failed: name" (the expression when the check is unnamed).
            details.constraint = after("CHECK constraint failed:").map(str::to_owned);
        }
        _ => {}
    }
    details
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(
        code: i32,
        message: &str,
    ) -> (
        DatabaseErrorKind,
        Option<String>,
        Option<String>,
        Option<String>,
    ) {
        let d = parse(code, message);
        (d.kind, d.constraint, d.table, d.column)
    }

    #[test]
    fn unique_names_table_and_column() {
        assert_eq!(
            details(
                ffi::SQLITE_CONSTRAINT_UNIQUE,
                "UNIQUE constraint failed: users.email"
            ),
            (
                DatabaseErrorKind::UniqueViolation,
                None,
                Some("users".into()),
                Some("email".into())
            )
        );
        // A composite key names the table only.
        assert_eq!(
            details(
                ffi::SQLITE_CONSTRAINT_PRIMARYKEY,
                "UNIQUE constraint failed: t.a, t.b"
            ),
            (
                DatabaseErrorKind::UniqueViolation,
                None,
                Some("t".into()),
                None
            )
        );
        assert_eq!(
            details(
                ffi::SQLITE_CONSTRAINT_UNIQUE,
                "UNIQUE constraint failed: index 'ix_lower_name'"
            ),
            (
                DatabaseErrorKind::UniqueViolation,
                Some("ix_lower_name".into()),
                None,
                None
            )
        );
    }

    #[test]
    fn other_constraints_and_busy() {
        assert_eq!(
            details(
                ffi::SQLITE_CONSTRAINT_NOTNULL,
                "NOT NULL constraint failed: t.name"
            ),
            (
                DatabaseErrorKind::NotNullViolation,
                None,
                Some("t".into()),
                Some("name".into())
            )
        );
        assert_eq!(
            details(
                ffi::SQLITE_CONSTRAINT_CHECK,
                "CHECK constraint failed: positive"
            ),
            (
                DatabaseErrorKind::CheckViolation,
                Some("positive".into()),
                None,
                None
            )
        );
        assert_eq!(
            details(
                ffi::SQLITE_CONSTRAINT_FOREIGNKEY,
                "FOREIGN KEY constraint failed"
            )
            .0,
            DatabaseErrorKind::ForeignKeyViolation
        );
        assert_eq!(
            details(ffi::SQLITE_BUSY, "database is locked").0,
            DatabaseErrorKind::SerializationFailure
        );
        assert_eq!(
            details(ffi::SQLITE_BUSY_SNAPSHOT, "database is locked").0,
            DatabaseErrorKind::SerializationFailure
        );
        assert_eq!(
            details(ffi::SQLITE_LOCKED, "database table is locked").0,
            DatabaseErrorKind::SerializationFailure
        );
        assert_eq!(
            details(ffi::SQLITE_ERROR, "no such table: x").0,
            DatabaseErrorKind::Other
        );
    }
}
