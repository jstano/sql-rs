//! Maps tiberius errors onto [`sql_core::Error`].

use sql_core::{DatabaseError, DatabaseErrorKind, Error};

/// Server errors (`TokenError`) become [`Error::Database`] with the error number as
/// the code; everything else (I/O, TLS, protocol) stays [`Error::Driver`].
pub(crate) fn db_error(e: tiberius::error::Error) -> Error {
    let tiberius::error::Error::Server(token) = &e else {
        return Error::driver(e);
    };
    let message = token.message().to_owned();
    let number = token.code();
    let details = classify(number, &message);
    let mut error = DatabaseError::new(details.kind, message)
        .with_code(number.to_string())
        .with_constraint(details.constraint)
        .with_table(details.table)
        .with_column(details.column)
        .with_source(e);
    if let Ok(number) = i32::try_from(number) {
        error = error.with_number(number);
    }
    Error::Database(Box::new(error))
}

#[derive(Debug, PartialEq, Eq)]
struct Details {
    kind: DatabaseErrorKind,
    constraint: Option<String>,
    table: Option<String>,
    column: Option<String>,
}

/// Classifies an error number and picks the names out of the (English) message.
/// Parsing is best effort: on a localized server the kind still comes from the
/// number, the names may be missing.
fn classify(number: u32, message: &str) -> Details {
    let mut details = Details {
        kind: DatabaseErrorKind::Other,
        constraint: None,
        table: None,
        column: None,
    };
    match number {
        // Violation of PRIMARY KEY / UNIQUE KEY constraint 'PK_x'. Cannot insert
        // duplicate key in object 'dbo.t'. ...
        2627 => {
            details.kind = DatabaseErrorKind::UniqueViolation;
            details.constraint = quoted_after(message, "constraint ");
            details.table = quoted_after(message, "in object ");
        }
        // Cannot insert duplicate key row in object 'dbo.t' with unique index 'ix'. ...
        2601 => {
            details.kind = DatabaseErrorKind::UniqueViolation;
            details.constraint = quoted_after(message, "unique index ");
            details.table = quoted_after(message, "in object ");
        }
        // The INSERT statement conflicted with the FOREIGN KEY constraint "FK_x". The
        // conflict occurred in database "db", table "dbo.t", column 'c'.
        // The DELETE statement conflicted with the REFERENCE constraint "FK_x". ...
        // The INSERT statement conflicted with the CHECK constraint "CK_x". ...
        547 => {
            details.kind = if message.contains("CHECK constraint") {
                DatabaseErrorKind::CheckViolation
            } else {
                DatabaseErrorKind::ForeignKeyViolation
            };
            details.constraint = quoted_after(message, "constraint ");
            details.table = quoted_after(message, ", table ");
            details.column = quoted_after(message, ", column ");
        }
        // Cannot insert the value NULL into column 'c', table 'db.dbo.t'; column does
        // not allow nulls. INSERT fails.
        515 => {
            details.kind = DatabaseErrorKind::NotNullViolation;
            details.column = quoted_after(message, "into column ");
            details.table = quoted_after(message, ", table ");
        }
        1205 => details.kind = DatabaseErrorKind::Deadlock,
        // Snapshot isolation update conflict (3960), or a DDL change under a snapshot
        // transaction (3961).
        3960 | 3961 => details.kind = DatabaseErrorKind::SerializationFailure,
        _ => {}
    }
    details
}

/// The text between the quotes (`'` or `"`) that directly follow `marker`.
fn quoted_after(message: &str, marker: &str) -> Option<String> {
    let rest = &message[message.find(marker)? + marker.len()..];
    let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let rest = &rest[1..];
    Some(rest[..rest.find(quote)?].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(
        number: u32,
        message: &str,
    ) -> (DatabaseErrorKind, Option<&str>, Option<&str>, Option<&str>) {
        let details = Box::leak(Box::new(classify(number, message)));
        (
            details.kind,
            details.constraint.as_deref(),
            details.table.as_deref(),
            details.column.as_deref(),
        )
    }

    #[test]
    fn primary_key_and_unique_key() {
        assert_eq!(
            d(
                2627,
                "Violation of PRIMARY KEY constraint 'PK_users'. Cannot insert duplicate key in object 'dbo.users'. The duplicate key value is (1)."
            ),
            (
                DatabaseErrorKind::UniqueViolation,
                Some("PK_users"),
                Some("dbo.users"),
                None
            )
        );
        assert_eq!(
            d(
                2627,
                "Violation of UNIQUE KEY constraint 'UQ_email'. Cannot insert duplicate key in object 'dbo.users'."
            )
            .1,
            Some("UQ_email")
        );
    }

    #[test]
    fn unique_index() {
        assert_eq!(
            d(
                2601,
                "Cannot insert duplicate key row in object 'dbo.users' with unique index 'ix_users_name'. The duplicate key value is (a)."
            ),
            (
                DatabaseErrorKind::UniqueViolation,
                Some("ix_users_name"),
                Some("dbo.users"),
                None
            )
        );
    }

    #[test]
    fn foreign_key_reference_and_check() {
        assert_eq!(
            d(
                547,
                "The INSERT statement conflicted with the FOREIGN KEY constraint \"FK_child_parent\". The conflict occurred in database \"db\", table \"dbo.parent\", column 'id'."
            ),
            (
                DatabaseErrorKind::ForeignKeyViolation,
                Some("FK_child_parent"),
                Some("dbo.parent"),
                Some("id")
            )
        );
        assert_eq!(
            d(
                547,
                "The DELETE statement conflicted with the REFERENCE constraint \"FK_child_parent\". The conflict occurred in database \"db\", table \"dbo.child\", column 'parent_id'."
            )
            .0,
            DatabaseErrorKind::ForeignKeyViolation
        );
        assert_eq!(
            d(
                547,
                "The INSERT statement conflicted with the CHECK constraint \"CK_positive\". The conflict occurred in database \"db\", table \"dbo.t\", column 'n'."
            ),
            (
                DatabaseErrorKind::CheckViolation,
                Some("CK_positive"),
                Some("dbo.t"),
                Some("n")
            )
        );
    }

    #[test]
    fn not_null_deadlock_and_snapshot() {
        assert_eq!(
            d(
                515,
                "Cannot insert the value NULL into column 'name', table 'db.dbo.t'; column does not allow nulls. INSERT fails."
            ),
            (
                DatabaseErrorKind::NotNullViolation,
                None,
                Some("db.dbo.t"),
                Some("name")
            )
        );
        assert_eq!(
            d(1205, "Transaction was deadlocked").0,
            DatabaseErrorKind::Deadlock
        );
        assert_eq!(
            d(
                3960,
                "Snapshot isolation transaction aborted due to update conflict."
            )
            .0,
            DatabaseErrorKind::SerializationFailure
        );
        assert_eq!(
            d(102, "Incorrect syntax near 'x'.").0,
            DatabaseErrorKind::Other
        );
    }

    #[test]
    fn unparsable_messages_keep_the_kind() {
        assert_eq!(
            d(2627, "Verletzung der PRIMARY KEY-Einschränkung"),
            (DatabaseErrorKind::UniqueViolation, None, None, None)
        );
        assert_eq!(quoted_after("constraint x", "constraint "), None);
        assert_eq!(quoted_after("constraint 'x", "constraint "), None);
    }
}
