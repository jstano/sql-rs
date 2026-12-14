//! A simple async SQL wrapper for PostgreSQL, SQL Server and SQLite.
//!
//! See the [README](https://github.com/jstano/sql-rs) for an overview.

mod any;

pub use any::{AnyConnection, AnyManager, AnyPool};
pub use sql_core::*;
pub use sql_macros::{FromRow, IntoParams, SqlType};

#[cfg(feature = "postgres")]
pub use sql_postgres as postgres;
#[cfg(feature = "sqlite")]
pub use sql_sqlite as sqlite;
#[cfg(feature = "sqlserver")]
pub use sql_sqlserver as sqlserver;
